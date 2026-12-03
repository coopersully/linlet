#[cfg(unix)]
#[test]
fn workspace_routing_over_stdio() {
    let status = std::process::Command::new("python3")
        .args(["tests/workspaces.py", "-v"])
        .env("TEST_MCP_BINARY", env!("CARGO_BIN_EXE_linear-multi-mcp"))
        .status()
        .expect("Python 3 is required for the stdio integration tests");
    assert!(status.success());
}
