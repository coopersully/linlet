mod extra;
mod graphql;
mod issues;
use std::{
    collections::BTreeMap,
    env,
    fs::DirBuilder,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use rmcp::{
    ErrorData, RoleClient, RoleServer, ServerHandler, ServiceExt,
    model::*,
    service::{RequestContext, RunningService, ServiceError},
    transport::{TokioChildProcess, stdio},
};
use serde_json::{Value, json};
use tokio::{process::Command, sync::Mutex};

const LIST: &str = "list_workspaces";
const SWITCH: &str = "switch_workspace";
const USAGE: &str =
    "linear-multi-mcp login <alias>\nlinear-multi-mcp serve <default-alias> [other-alias ...]";
type Session = Arc<RunningService<RoleClient, ()>>;

fn validate(alias: &str) -> Result<()> {
    ensure!(
        !alias.is_empty()
            && alias.len() <= 64
            && alias
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "workspace aliases must be 1–64 lowercase ASCII letters, digits, or hyphens"
    );
    Ok(())
}

fn auth_root() -> Result<PathBuf> {
    if let Some(path) = env::var_os("LINEAR_MCP_AUTH_DIR") {
        ensure!(
            Path::new(&path).is_absolute(),
            "LINEAR_MCP_AUTH_DIR must be absolute"
        );
        return Ok(path.into());
    }
    Ok(
        PathBuf::from(env::var_os("HOME").context("set HOME or LINEAR_MCP_AUTH_DIR")?)
            .join(".linear-multi-mcp"),
    )
}

async fn connect(root: &Path, alias: &str) -> Result<Session> {
    let directory = root.join(alias);
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&directory)?;
    let mut cmd = if let Some(exe) = env::var_os("LINEAR_MCP_BRIDGE") {
        Command::new(exe)
    } else {
        let mut cmd = Command::new("npx");
        cmd.args(["--yes", "mcp-remote@0.17.2"]);
        cmd
    };
    cmd.args(["https://mcp.linear.app/mcp", "--transport", "http-only"])
        .env("MCP_REMOTE_CONFIG_DIR", directory);
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with("LINLET_API_KEY_") {
            cmd.env_remove(key);
        }
    }
    let transport = TokioChildProcess::new(cmd).context("could not launch the OAuth bridge")?;
    Ok(Arc::new(
        ().serve(transport)
            .await
            .context("Linear MCP initialization failed")?,
    ))
}

struct Proxy {
    root: PathBuf,
    active: Mutex<String>,
    sessions: std::sync::RwLock<BTreeMap<String, Arc<Mutex<Option<Session>>>>>,
    registry: PathBuf,
    #[cfg(test)]
    test_api: Option<String>,
}

fn upstream_error(e: ServiceError) -> ErrorData {
    match e {
        ServiceError::McpError(error) => error,
        other => ErrorData::internal_error(other.to_string(), None),
    }
}

async fn identity(session: &Session) -> Result<Value> {
    let result = session
        .call_tool(CallToolRequestParams::new("get_workspace"))
        .await?;
    ensure!(
        result.is_error != Some(true),
        "Linear workspace lookup failed"
    );
    let data = result
        .content
        .first()
        .and_then(|c| c.as_text())
        .context("Missing workspace identity")?;
    let id: Value = serde_json::from_str(&data.text)?;
    ensure!(
        id["id"].as_str().is_some_and(|s| !s.is_empty()),
        "Invalid workspace identity"
    );
    Ok(id)
}
impl Proxy {
    fn aliases(&self) -> Vec<String> {
        self.sessions.read().unwrap().keys().cloned().collect()
    }
    async fn identity(&self, alias: &str) -> Result<Value> {
        identity(&self.session(alias).await?).await
    }
    async fn add(&self, alias: &str, key: &str) -> Result<Value> {
        validate(alias)?;
        let expected = format!("https://linear.app/{key}");
        let slot = self.sessions.read().unwrap().get(alias).cloned();
        let live = match slot {
            Some(_) => self.session(alias).await?,
            None => connect(&self.root, alias).await?,
        };
        let workspace = identity(&live).await?;
        ensure!(
            workspace["url"] == expected,
            "Authenticated workspace does not match requested URL key"
        );
        std::fs::create_dir_all(&self.registry)?;
        let marker = self.registry.join(alias);
        let id = workspace["id"].as_str().unwrap();
        let mut tmp = tempfile::NamedTempFile::new_in(&self.registry)?;
        use std::io::Write;
        tmp.write_all(id.as_bytes())?;
        if let Err(e) = tmp.persist_noclobber(&marker) {
            ensure!(
                e.error.kind() == std::io::ErrorKind::AlreadyExists
                    && std::fs::read_to_string(&marker)? == id,
                "Alias is already bound to another workspace or could not be saved"
            );
        }
        self.sessions
            .write()
            .unwrap()
            .entry(alias.into())
            .or_insert_with(|| Arc::new(Mutex::new(Some(live))));
        Ok(json!({"alias":alias,"workspace":workspace}))
    }

    async fn session(&self, alias: &str) -> Result<Session, ErrorData> {
        let slot = self
            .sessions
            .read()
            .unwrap()
            .get(alias)
            .cloned()
            .ok_or_else(|| ErrorData::invalid_params("Unknown workspace alias", None))?;
        let mut session = slot.lock().await;
        if let Some(live) = session.as_ref().filter(|s| !s.is_closed()) {
            return Ok(live.clone());
        }
        let live = connect(&self.root, alias)
            .await
            .map_err(|e| ErrorData::internal_error(format!("Workspace {alias}: {e:#}"), None))?;
        let marker = self.registry.join(alias);
        match std::fs::read_to_string(marker) {
            Ok(expected) => {
                if identity(&live)
                    .await
                    .map_err(|e| ErrorData::internal_error(e.to_string(), None))?["id"]
                    != expected
                {
                    return Err(ErrorData::internal_error(
                        "Registered alias identity changed",
                        None,
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(ErrorData::internal_error(e.to_string(), None)),
        }
        *session = Some(live.clone());
        Ok(live)
    }

    async fn catalog(&self, alias: &str) -> Result<Vec<Tool>, ErrorData> {
        let tools = self
            .session(alias)
            .await?
            .list_all_tools()
            .await
            .map_err(upstream_error)?;
        let controls = self.controls();
        if tools
            .iter()
            .any(|tool| controls.iter().any(|t| t.name == tool.name))
        {
            return Err(ErrorData::internal_error(
                "Linear tool name conflicts with a workspace control",
                None,
            ));
        }
        Ok(tools)
    }

    fn controls(&self) -> Vec<Tool> {
        let aliases = self.aliases();
        [
            (LIST, "List configured Linear workspace aliases and the active alias for this session.", json!({"type":"object","properties":{},"additionalProperties":false})),
            (SWITCH, "Select the Linear workspace for subsequent tool calls in this session. Wait for success before continuing.", json!({"type":"object","properties":{"workspace":{"type":"string","enum":aliases}},"required":["workspace"],"additionalProperties":false})),
        ].into_iter().map(|(name, description, schema)| Tool::new(name, description, schema.as_object().unwrap().clone())).chain(extra::catalog()).collect()
    }
}

impl ServerHandler for Proxy {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().enable_tool_list_changed().build())
            .with_server_info(Implementation::new("linear-multi-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions("Use list_workspaces to check the active Linear workspace. Await switch_workspace before issuing calls for a different workspace. All Linear tools operate on the active workspace.")
    }

    async fn list_tools(
        &self,
        params: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if params.and_then(|p| p.cursor).is_some() {
            return Err(ErrorData::invalid_params(
                "This catalog has a single page",
                None,
            ));
        }
        let alias = self.active.lock().await.clone();
        let mut tools = self.controls();
        match self.catalog(&alias).await {
            Ok(upstream) => tools.extend(upstream),
            Err(error) => {
                // Keep the workspace switch reachable when the initial account is unavailable.
                eprintln!("Could not list tools for {alias}: {error}");
                tools[0].description = Some(format!("List workspace aliases. Linear tool discovery failed for {alias}; use switch_workspace to reconnect.").into());
            }
        }
        Ok(ListToolsResult {
            tools,
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let value = match request.name.as_ref() {
            LIST => {
                json!({"active":self.active.lock().await.clone(),"workspaces":self.aliases()})
            }
            SWITCH => {
                let alias = request
                    .arguments
                    .as_ref()
                    .and_then(|a| a.get("workspace"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| ErrorData::invalid_params("Expected a workspace alias", None))?;
                self.catalog(alias).await?;
                *self.active.lock().await = alias.into();
                let _ = context.peer.notify_tool_list_changed().await;
                json!({"active":alias})
            }
            name if extra::catalog().iter().any(|t| t.name == name) => {
                let value = extra::run(self, name, &json!(request.arguments.unwrap_or_default()))
                    .await
                    .map_err(|e| ErrorData::invalid_params(format!("{e:#}"), None))?;
                if name == "add_workspace" {
                    let _ = context.peer.notify_tool_list_changed().await;
                }
                value
            }
            _ => {
                let alias = self.active.lock().await.clone();
                return self
                    .session(&alias)
                    .await?
                    .call_tool(request)
                    .await
                    .map_err(upstream_error);
            }
        };
        Ok(CallToolResult::success(vec![Content::text(
            value.to_string(),
        )]))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    run(env::args().skip(1).collect()).await
}
async fn run(args: Vec<String>) -> Result<()> {
    if matches!(args.as_slice(), [s] if s == "--help" || s == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let Some((action, aliases)) = args.split_first() else {
        bail!("{USAGE}")
    };
    let default = aliases.first().context(USAGE)?;
    let mut sessions = BTreeMap::new();
    for alias in aliases {
        validate(alias)?;
        ensure!(
            sessions
                .insert(alias.clone(), Arc::new(Mutex::new(None)))
                .is_none(),
            "Duplicate workspace alias {alias}"
        );
    }
    let root = auth_root()?;
    match action.as_str() {
        "login" if aliases.len() == 1 => {
            let session = connect(&root, default).await?;
            let tools = session.list_all_tools().await?;
            println!(
                "Connected profile {default} to Linear ({} tools).",
                tools.len()
            );
        }
        "serve" => {
            let scope =
                uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, aliases.join("/").as_bytes());
            let registry = root.join(".registries").join(scope.to_string());
            if registry.exists() {
                for entry in std::fs::read_dir(&registry)? {
                    let entry = entry?;
                    let alias = entry.file_name().to_string_lossy().into_owned();
                    if validate(&alias).is_ok() && entry.file_type()?.is_file() {
                        sessions.entry(alias).or_default();
                    }
                }
            }
            Proxy {
                registry,
                #[cfg(test)]
                test_api: env::var("LINLET_MOCK_URL").ok(),
                root,
                sessions: std::sync::RwLock::new(sessions),
                active: Mutex::new(default.clone()),
            }
            .serve(stdio())
            .await?
            .waiting()
            .await?;
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

#[cfg(all(unix, test))]
mod admin_tests {
    #[test]
    fn admin_workflows() {
        if std::env::var_os("LINLET_SERVE_TEST_CHILD").is_some() {
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(super::run(vec!["serve".into(), "one".into(), "two".into()]))
                .unwrap();
            return;
        }
        assert!(
            std::process::Command::new("python3")
                .arg("tests/admin.py")
                .env("LINLET_TEST_HARNESS", std::env::current_exe().unwrap())
                .status()
                .unwrap()
                .success()
        );
    }
}
