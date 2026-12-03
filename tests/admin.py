"""End-to-end local tools through stdio, a fake hosted MCP and a loopback GraphQL service."""

import json
import os
import subprocess
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import ClassVar


class GraphQL(BaseHTTPRequestHandler):
    copies: ClassVar[dict] = {}
    writes: ClassVar[list] = []
    wrong_workspace = False
    fail_child_once = True

    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        q, v = body["query"], body["variables"]
        alias = self.headers["Authorization"]
        assert alias in ("one", "two")
        org = {
            "id": "other" if self.wrong_workspace else alias,
            "name": alias,
            "urlKey": alias,
        }
        if "mutation" in q:
            self.writes.append((q, v))
            if "issueCreate(" in q:
                issue = v["input"]
                assert issue["id"] not in self.copies
                if issue["title"] == "B" and GraphQL.fail_child_once:
                    GraphQL.fail_child_once = False
                    self.send_error(503)
                    return
                self.copies[issue["id"]] = issue
            data = {"result": {"success": True}}
        elif "subscription{" in q:
            data = {"organization": dict(org, subscription=None)}
        elif "organization{id name" in q:
            data = {"organization": org}
        elif "team(id:" in q:
            data = {
                "team": {
                    "id": "T",
                    "name": "Team",
                    "organization": org,
                    "states": {
                        "nodes": [{"id": "todo", "name": "Todo", "type": "unstarted"}]
                    },
                }
            }
        elif "issues(first:" in q:
            data = {
                "issues": {
                    "nodes": [
                        {
                            "id": i,
                            "team": {"id": "T"},
                            "parent": {"id": v["parentId"]}
                            if "parentId" in v
                            else None,
                        }
                        for i, v in self.copies.items()
                    ]
                }
            }
        elif "issue(id:" in q:
            key = v["id"]
            children = [{"id": "B", "identifier": "B"}] if key == "A" else []
            data = {
                "issue": {
                    "id": key,
                    "title": key,
                    "identifier": key,
                    "archivedAt": "yesterday" if key == "old" else None,
                    "parent": {"id": "A"} if key == "B" else None,
                    "children": {"nodes": children},
                }
            }
        else:
            raise AssertionError(q)
        response = json.dumps({"data": data}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)


class Admin(unittest.TestCase):
    def rpc(self, method, params):
        self.counter += 1
        self.send({"id": self.counter, "method": method, "params": params})
        while line := self.proc.stdout.readline():
            if "{" not in line:
                continue
            msg = json.loads(line[line.index("{") :])
            if msg.get("id") == self.counter:
                return msg
        self.fail("stdio closed")

    def send(self, data):
        self.proc.stdin.write(json.dumps(dict(jsonrpc="2.0", **data)) + "\n")
        self.proc.stdin.flush()

    def start(self):
        self.proc = subprocess.Popen(
            [
                os.environ["LINLET_TEST_HARNESS"],
                "--exact",
                "admin_tests::admin_workflows",
                "--nocapture",
            ],
            env=self.env,
            stdin=-1,
            stdout=-1,
            text=True,
        )
        self.addCleanup(self.stop, self.proc)
        self.rpc(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "fixture", "version": "1"},
            },
        )
        self.send({"method": "notifications/initialized"})

    def stop(self, proc):
        if proc.poll() is None:
            proc.stdin.close()
            try:
                proc.wait(timeout=5)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
        proc.stdout.close()

    def call(self, tool_name, fail=False, **args):
        msg = self.rpc("tools/call", {"name": tool_name, "arguments": args})
        if fail:
            self.assertIn("error", msg)
            return
        self.assertNotIn("error", msg)
        return json.loads(msg["result"]["content"][0]["text"])

    def test_admin(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), GraphQL)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.env = dict(
            os.environ,
            LINLET_SERVE_TEST_CHILD="1",
            LINLET_API_KEY_ONE="one",
            LINLET_API_KEY_TWO="two",
            LINEAR_MCP_AUTH_DIR=directory.name,
            LINEAR_MCP_BRIDGE=str(Path(__file__).with_name("workspaces.py").resolve()),
            LINLET_MOCK_URL=f"http://127.0.0.1:{server.server_port}/graphql",
        )
        self.counter = 0
        self.start()
        tools = {t["name"] for t in self.rpc("tools/list", {})["result"]["tools"]}
        self.assertTrue(
            {
                "create_workspace",
                "rename_workspace",
                "add_workspace",
                "update_workspace",
                "confirm_workspace_deletion",
                "request_workspace_deletion",
                "cancel_workspace_deletion",
                "invite_workspace_member",
                "trash_issues",
                "restore_issues",
                "copy_issues_between_workspaces",
            }
            <= tools
        )
        self.assertEqual(
            self.call("create_workspace", open_browser=False)["url"],
            "https://linear.app/join",
        )
        self.call("add_workspace", fail=True, workspace="three", url_key="incorrect")
        self.call("add_workspace", workspace="three", url_key="three")
        self.stop(self.proc)
        self.start()
        self.assertIn("three", self.call("list_workspaces")["workspaces"])
        w = {"workspace": "one"}
        GraphQL.wrong_workspace = True
        self.call("rename_workspace", fail=True, name="Test", **w)
        GraphQL.wrong_workspace = False
        self.assertFalse(GraphQL.writes)
        self.call("rename_workspace", name="Test", **w)
        self.assertEqual(GraphQL.writes[-1][1]["input"], {"name": "Test"})
        self.call("update_workspace", url_key="changed", fiscal_year_start_month=1, **w)
        self.assertEqual(
            GraphQL.writes[-1][1]["input"],
            {"urlKey": "changed", "fiscalYearStartMonth": 0},
        )
        self.call("update_workspace", fail=True, **w)
        for tool, field, extra in [
            ("request_workspace_deletion", "organizationDeleteChallenge", {}),
            (
                "confirm_workspace_deletion",
                "organizationDelete(",
                {"code": "test-code"},
            ),
            ("cancel_workspace_deletion", "organizationCancelDelete", {}),
        ]:
            before = len(GraphQL.writes)
            self.call(tool, workspace_id="two", fail=True, **extra, **w)
            self.assertEqual(len(GraphQL.writes), before)
            self.call(tool, workspace_id="one", **extra, **w)
            self.assertIn(field, GraphQL.writes[-1][0])
        invite = {"email": "person@example.com", "workspace": "one"}
        self.assertEqual(
            self.call("invite_workspace_member", role="user", **invite)[
                "effective_role"
            ],
            "admin",
        )
        self.call(
            "invite_workspace_member", apply=True, role="user", fail=True, **invite
        )
        self.call("invite_workspace_member", apply=True, role="admin", **invite)
        self.assertIn("organizationInviteCreate", GraphQL.writes[-1][0])
        self.assertEqual(
            self.call("trash_issues", issue_ids=["A"], **w)[
                "children_outside_selection"
            ],
            ["B"],
        )
        self.call("trash_issues", issue_ids=["A"], apply=True, fail=True, **w)
        self.assertEqual(
            self.call("trash_issues", issue_ids=["A", "B"], apply=True, **w)["changed"],
            ["B", "A"],
        )
        self.assertEqual(
            self.call("restore_issues", issue_ids=["old"], apply=True, **w)["changed"],
            ["old"],
        )
        args = {
            "source": "one",
            "destination": "two",
            "destination_team": "T",
            "issue_ids": ["B", "A"],
        }
        report = self.call("copy_issues_between_workspaces", **args)
        self.assertFalse(report["applied"])
        self.assertFalse(GraphQL.copies)
        self.call("copy_issues_between_workspaces", apply=True, fail=True, **args)
        self.assertEqual(len(GraphQL.copies), 1)
        self.call("copy_issues_between_workspaces", apply=True, **args)
        parent, child = GraphQL.copies.values()
        self.assertEqual(child["parentId"], parent["id"])
        again = self.call("copy_issues_between_workspaces", apply=True, **args)
        self.assertTrue(all(i["existing"] for i in again["issues"]))
        self.assertEqual(len(GraphQL.copies), 2)


if __name__ == "__main__":
    unittest.main()
