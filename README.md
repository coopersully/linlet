# Linlet

One MCP connection for all your Linear workspaces. Linlet is a Rust stdio server that passes through Linear’s hosted tools and adds workspace administration, bulk issue recovery, and cross-workspace copying. An agent can work in one workspace, switch to another, and keep both signed in.

## Quick start

You’ll need a current stable Rust toolchain and Node.js 22+ with npm. The executable is named `linear-multi-mcp` for compatibility with existing client configurations.

```sh
git clone https://github.com/coopersully/linlet.git
cd linlet
cargo install --locked --path .
linear-multi-mcp login studio
linear-multi-mcp login personal
codex mcp add linlet -- linear-multi-mcp serve studio personal
```

Select the corresponding Linear workspace in each browser consent window. The first alias after `serve` is the default. In a new Codex chat, ask “Switch Linear to personal and show my assigned issues.” Other stdio clients can use the same executable and arguments.

Linlet launches the pinned `mcp-remote` bridge through `npx` for hosted MCP OAuth, refresh, and Streamable HTTP. The first launch can download the bridge. To use an installed copy, set `LINEAR_MCP_BRIDGE` to its executable path. Each alias has a separate cache under `~/.linear-multi-mcp/`. Set `LINEAR_MCP_AUTH_DIR` to an absolute directory to relocate it for both login and serve.

## Workspace tools

| Tool | Behavior |
| --- | --- |
| `list_workspaces` | List registered aliases and the current selection. |
| `switch_workspace` | Verify the target catalog, switch this process to the alias, and notify the client to refresh its tools. |
| `add_workspace` | Supply a local alias as `workspace` and the actual `url_key`. Complete OAuth if necessary. Linlet checks the returned URL, persists the workspace UUID, and makes the alias available immediately. |
| `create_workspace` | Open Linear’s workspace creation form in the default browser. Use `open_browser: false` on a headless host to return the link. After creation, call `add_workspace` with the chosen URL key. Linear currently provides this creation step through its UI. |
| `rename_workspace` | Update the display name. |
| `update_workspace` | Update any supplied combination of `name`, `url_key`, `logo_url`, and `fiscal_year_start_month` (1–12). Changing the URL key changes the workspace address. |
| `request_workspace_deletion` | Ask Linear to send its confirmation code to the requesting user. |
| `confirm_workspace_deletion` | Submit the emailed code to schedule deletion. Linear documents a 48-hour cancellation window. |
| `cancel_workspace_deletion` | Cancel a pending deletion within Linear’s recovery window. |

Aliases use lowercase letters, digits, and hyphens. Added aliases survive a restart with the same ordered startup aliases and auth directory. Each process has its own active selection. A failed switch preserves the previous selection, and a call already in flight keeps its destination. When several agents share a single process, they share its active alias. Local administration and copy tools take explicit aliases.

## Enable the GraphQL tools

The hosted MCP login is enough for discovery, switching, adding profiles, and ordinary hosted tools. Workspace updates, deletion, invitations, trash/restore, and the destination side of copying use Linear’s public GraphQL API. Supply an API credential for each destination alias through the MCP server’s environment.

For alias `studio`, set `LINLET_API_KEY_STUDIO` to that workspace’s Linear personal API key. For `my-studio`, use `LINLET_API_KEY_MY_STUDIO`. Use your client’s environment or secret manager so the value reaches the server without entering a tool call. An externally managed GraphQL OAuth token can be supplied as the full `Bearer <token>` header value. Its refresh is handled by the credential provider. The user and credential must have the permissions Linear requires for the operation. Admin-level OAuth endpoints require a user actor with the admin scope.

Linlet checks the API credential’s organization UUID against the alias’s hosted MCP identity before acting. The three deletion tools also require `workspace_id`, available from the hosted `get_workspace` tool after switching to the target. API credentials are removed from the bridge child’s environment.

## Invitations and issue tools

| Tool | Behavior |
| --- | --- |
| `invite_workspace_member` | Preview the email, requested role, and team IDs. Set `apply: true` to send. Guest invitations require teams. Linear’s free plan makes members admins. |
| `trash_issues` | Resolve explicit issue IDs, preview the selection, and report children outside it. Applying requires a complete selection of visible children. Moves children before parents using Linear’s recoverable deletion. |
| `restore_issues` | Restore explicitly selected archived or recently deleted issues. Processes parents before children. |
| `copy_issues_between_workspaces` | Preview selected source issues and their destination IDs. Set `apply: true` to create copies and reconnect selected parents, blocking relationships, related issues, and duplicates. |

For example, call `copy_issues_between_workspaces` with the following arguments. Get the destination team UUID from `list_teams` in the destination workspace.

```json
{
  "source": "studio",
  "destination": "personal",
  "destination_team": "<destination-team-uuid>",
  "issue_ids": ["APP-12", "APP-13"],
  "apply": false
}
```

Copying carries the title, description, source link, priority, due date, estimate, and workflow state. Linlet matches states by name and type, then falls back to a state of the same type. The preview shows the result. Projects, milestones, assignees, labels, attachments, comments, and activity history stay with the originals. The copy is an issue-level operation, not a full-fidelity workspace import. Each source issue and destination team has a stable destination UUID. If copying stops partway through, retry the same selection to reuse existing issues and finish relationships. Source issues stay in place. Trash, restore, and copy accept up to 250 explicitly selected issues per call.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

The Unix integration tests require Python 3. They exercise the stdio executable against isolated mock workspaces and a local GraphQL server, including target mismatches, deletion challenges, nested issues, and copy retries.

[Linear MCP documentation](https://linear.app/docs/mcp) · [Workspace administration](https://linear.app/docs/workspaces) · [GraphQL schema](https://github.com/linear/linear/blob/master/packages/sdk/src/schema.graphql) · [OAuth permissions](https://linear.app/developers/oauth-2-0-authentication)
