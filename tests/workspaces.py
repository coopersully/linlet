#!/usr/bin/env python3
"""Exercise the actual stdio binary against isolated stand-in MCP servers."""

import json
import os
import subprocess
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve()
BINARY = os.environ.get(
    "TEST_MCP_BINARY", HERE.parents[1] / "target" / "release" / "linear-multi-mcp"
)


def bridge():
    profile = Path(os.environ["MCP_REMOTE_CONFIG_DIR"])
    if profile.name == "unavailable":
        return
    for line in sys.stdin:
        message = json.loads(line)
        if "id" not in message:
            continue
        params = message.get("params", {})
        method = message["method"]
        if method == "initialize":
            result = {
                "protocolVersion": params["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fixture", "version": "1"},
            }
        elif method == "tools/list":
            if not params.get("cursor"):
                result = {"tools": [], "nextCursor": "second"}
            else:
                result = {
                    "tools": [
                        {
                            "name": "get_issue",
                            "description": profile.name,
                            "inputSchema": {
                                "type": "object",
                                "properties": {"id": {"type": "string"}},
                            },
                        }
                    ]
                }
        elif method == "tools/call":
            args = params.get("arguments", {})
            if params["name"] == "get_workspace":
                value = json.dumps(
                    {"id": profile.name, "url": "https://linear.app/" + profile.name}
                )
            elif "LINLET_SERVE_TEST_CHILD" in os.environ:
                assert not any(k.startswith("LINLET_API_KEY_") for k in os.environ)
                if params["name"] == "get_issue":
                    key = args["id"]
                    value = json.dumps(
                        {
                            "id": key,
                            "uuid": "uuid-" + key,
                            "title": key,
                            "url": "https://linear.app/one/" + key,
                            "status": "Todo",
                            "statusType": "unstarted",
                            "parentId": "A" if key == "B" else None,
                            "relations": {"relatedTo": [{"id": "B"}]}
                            if key == "A"
                            else {},
                        }
                    )
                else:
                    assert params["name"] == "save_issue" and args["relatedTo"]
                    value = "{}"
            else:
                value = profile.name + "/" + args["id"]
            result = {"content": [{"type": "text", "text": value}]}
        else:
            raise AssertionError(method)
        print(
            json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}),
            flush=True,
        )


class Workspaces(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.env = dict(
            os.environ, LINEAR_MCP_AUTH_DIR=directory.name, LINEAR_MCP_BRIDGE=str(HERE)
        )
        self.proc = subprocess.Popen(
            [BINARY, "serve", "one", "two", "unavailable"],
            env=self.env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
        self.addCleanup(self.close)
        self.counter = 0
        self.rpc(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"},
            },
        )
        self.send({"method": "notifications/initialized"})

    def close(self):
        self.proc.stdin.close()
        try:
            self.proc.wait(timeout=5)
        finally:
            if self.proc.poll() is None:
                self.proc.kill()
                self.proc.wait()
            self.proc.stdout.close()

    def send(self, message):
        self.proc.stdin.write(json.dumps(dict(jsonrpc="2.0", **message)) + "\n")
        self.proc.stdin.flush()

    def rpc(self, method, params):
        self.counter += 1
        self.send({"id": self.counter, "method": method, "params": params})
        while True:
            msg = json.loads(self.proc.stdout.readline())
            if msg.get("id") == self.counter:
                return msg
            self.assertEqual(msg["method"], "notifications/tools/list_changed")

    def call(self, name, **arguments):
        return self.rpc("tools/call", {"name": name, "arguments": arguments})

    def issue(self):
        return self.call("get_issue", id="TEAM-1")["result"]["content"][0]["text"]

    def test_routing(self):
        definitions = self.rpc("tools/list", {})["result"]["tools"]
        self.assertEqual(definitions[-1]["name"], "get_issue")
        self.assertIn("switch_workspace", [t["name"] for t in definitions])
        self.assertEqual(self.issue(), "one/TEAM-1")
        self.assertIn("result", self.call("switch_workspace", workspace="two"))
        self.assertEqual(
            self.rpc("tools/list", {})["result"]["tools"][-1]["description"], "two"
        )
        self.assertEqual(self.issue(), "two/TEAM-1")
        for bad in ["../one", "unavailable"]:
            self.assertIn("error", self.call("switch_workspace", workspace=bad))
            self.assertEqual(self.issue(), "two/TEAM-1")
        self.call("switch_workspace", workspace="one")
        self.assertEqual(self.issue(), "one/TEAM-1")
        state = json.loads(self.call("list_workspaces")["result"]["content"][0]["text"])
        self.assertEqual(
            state, {"active": "one", "workspaces": ["one", "two", "unavailable"]}
        )

    def test_login_and_validation(self):
        login = subprocess.run(
            [BINARY, "login", "two"],
            env=self.env,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("Connected profile two", login.stdout)
        for aliases in [["../bad"], ["foo", "foo"], ["FOO"]]:
            result = subprocess.run(
                [BINARY, "serve", *aliases],
                env=self.env,
                capture_output=True,
                check=False,
            )
            self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    if sys.argv[1:2] == ["https://mcp.linear.app/mcp"]:
        bridge()
    else:
        unittest.main()
