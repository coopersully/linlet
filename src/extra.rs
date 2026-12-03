//! The local tool catalog. The same types define MCP schemas and decode calls.
use anyhow::{Context, Result, ensure};
use rmcp::model::Tool;
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{Proxy, graphql::Api};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Add {
    pub workspace: String,
    pub url_key: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Create {
    pub open_browser: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rename {
    pub workspace: String,
    pub name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub workspace: String,
    pub name: Option<String>,
    pub url_key: Option<String>,
    pub logo_url: Option<String>,
    pub fiscal_year_start_month: Option<u8>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Deletion {
    pub workspace: String,
    pub workspace_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Confirm {
    pub workspace: String,
    pub workspace_id: String,
    pub code: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Invite {
    pub workspace: String,
    pub email: String,
    pub role: Role,
    pub team_ids: Option<Vec<String>>,
    pub apply: Option<bool>,
}

#[derive(Deserialize, JsonSchema, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Admin,
    Guest,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub workspace: String,
    pub issue_ids: Vec<String>,
    pub apply: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CopyIssues {
    pub source: String,
    pub destination: String,
    pub destination_team: String,
    pub issue_ids: Vec<String>,
    pub apply: Option<bool>,
}

fn tool<T: JsonSchema>(name: &'static str, description: &'static str) -> Tool {
    let mut schema = serde_json::to_value(schema_for!(T)).expect("schema is JSON");
    let obj = schema.as_object_mut().expect("tool schema is an object");
    obj.remove("$schema");
    Tool::new(name, description, obj.clone())
}
pub fn catalog() -> Vec<Tool> {
    vec![
        tool::<Add>(
            "add_workspace",
            "Sign in to an existing Linear workspace and register its local alias. Supply its exact Linear URL key. This does not change the current selection.",
        ),
        tool::<Create>(
            "create_workspace",
            "Open Linear’s signed-in workspace creation form. Once created, call add_workspace with the chosen alias and URL key. Set open_browser=false to return only the link.",
        ),
        tool::<Rename>(
            "rename_workspace",
            "Change a workspace’s display name. Its URL and local alias are independent.",
        ),
        tool::<Update>(
            "update_workspace",
            "Change only the supplied workspace settings. Changing url_key changes its Linear address.",
        ),
        tool::<Deletion>(
            "request_workspace_deletion",
            "Ask Linear to email the requesting user a deletion confirmation code. Pass the workspace UUID from get_workspace.",
        ),
        tool::<Confirm>(
            "confirm_workspace_deletion",
            "Schedule deletion of the entire workspace using Linear’s emailed code and its exact UUID.",
        ),
        tool::<Deletion>(
            "cancel_workspace_deletion",
            "Cancel a scheduled workspace deletion during the recovery window.",
        ),
        tool::<Invite>(
            "invite_workspace_member",
            "Preview the destination, role and team IDs for an invitation. Set apply=true to send. Free workspaces require explicit admin role.",
        ),
        tool::<Batch>(
            "trash_issues",
            "Preview issues and check for children outside the selection. Set apply=true to move them to Recently deleted.",
        ),
        tool::<Batch>(
            "restore_issues",
            "Preview archived or trashed issues. Set apply=true to restore them.",
        ),
        tool::<CopyIssues>(
            "copy_issues_between_workspaces",
            "Preview copying selected issues into one destination team. Set apply=true to copy, reconnect selected parents and issue relationships, and return an ID map. Retries reuse existing copies.",
        ),
    ]
}
fn parse<T: DeserializeOwned>(v: &Value) -> Result<T> {
    serde_json::from_value(v.clone()).context("Invalid tool arguments")
}
pub async fn run(proxy: &Proxy, name: &str, v: &Value) -> Result<Value> {
    match name {
        "add_workspace" => {
            let a: Add = parse(v)?;
            proxy.add(&a.workspace, &a.url_key).await
        }
        "create_workspace" => {
            let a: Create = parse(v)?;
            let url = "https://linear.app/join";
            if a.open_browser.unwrap_or(true) {
                open::that(url).context(
                    "Could not open browser. Use open_browser=false for the creation URL",
                )?;
            }
            Ok(
                json!({"status":"awaiting_workspace_creation","url":url,"next_tool":"add_workspace","instructions":"Create the workspace in Linear, then call add_workspace with its alias and actual URL key."}),
            )
        }
        "copy_issues_between_workspaces" => crate::issues::copy(proxy, parse(v)?).await,
        "rename_workspace" => {
            let a: Rename = parse(v)?;
            let api = Api::verified(proxy, &a.workspace).await?;
            ensure!(!a.name.trim().is_empty(), "Display name required");
            api.update(json!({"name":a.name})).await
        }
        "update_workspace" => {
            let a: Update = parse(v)?;
            let api = Api::verified(proxy, &a.workspace).await?;
            let mut input = json!({});
            for (key, value) in [
                ("name", a.name),
                ("urlKey", a.url_key),
                ("logoUrl", a.logo_url),
            ] {
                if let Some(s) = value {
                    ensure!(!s.trim().is_empty(), "{key} cannot be empty");
                    input[key] = json!(s)
                }
            }
            if let Some(m) = a.fiscal_year_start_month {
                ensure!((1..=12).contains(&m), "Month must be 1–12");
                input["fiscalYearStartMonth"] = json!(m - 1)
            }
            ensure!(input != json!({}), "Specify a setting");
            api.update(input).await
        }
        "request_workspace_deletion" | "cancel_workspace_deletion" => {
            let a: Deletion = parse(v)?;
            let api = Api::verified(proxy, &a.workspace).await?;
            api.check_id(&a.workspace_id)?;
            let op = if name == "request_workspace_deletion" {
                "organizationDeleteChallenge"
            } else {
                "organizationCancelDelete"
            };
            api.mutate(
                &format!("mutation {{ result:{op} {{ success }} }}"),
                json!({}),
            )
            .await
        }
        "confirm_workspace_deletion" => {
            let a: Confirm = parse(v)?;
            let api = Api::verified(proxy, &a.workspace).await?;
            api.check_id(&a.workspace_id)?;
            ensure!(!a.code.trim().is_empty(), "Code required");
            api.mutate("mutation($input:DeleteOrganizationInput!){result:organizationDelete(input:$input){success}}",json!({"input":{"deletionCode":a.code}})).await
        }
        "invite_workspace_member" => {
            let a: Invite = parse(v)?;
            Api::verified(proxy, &a.workspace).await?.invite(a).await
        }
        "trash_issues" | "restore_issues" => {
            let a: Batch = parse(v)?;
            let api = Api::verified(proxy, &a.workspace).await?;
            crate::issues::batch(&api, a, name == "trash_issues").await
        }
        _ => anyhow::bail!("Unknown local tool"),
    }
}
