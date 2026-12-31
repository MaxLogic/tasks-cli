"""Git worktree identity with a synthetic client and an isolated PostgreSQL schema."""
import json
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import uuid

REPO = Path(__file__).resolve().parents[2]
FIXTURE_BINARY = "tasks.exe" if os.name == "nt" else "tasks"


def default_executable():
    target_root = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target"))
    if not target_root.is_absolute():
        target_root = REPO / target_root
    return target_root / "debug" / FIXTURE_BINARY


EXE = Path(os.environ.get("TASKS_TEST_EXE", default_executable())).resolve()
HOST = EXE.with_name("tasks-test-fixture" + EXE.suffix)


class IdentityTest(unittest.TestCase):
    def setUp(self):
        if not HOST.is_file() or not os.environ.get("TASKS_TEST_PG_CONFIG"):
            self.fail("Build --bins --features server,test-hooks and set TASKS_TEST_PG_CONFIG for a dedicated test database")
        self.tmp = tempfile.TemporaryDirectory(prefix="tasks-identity-")
        self.addCleanup(self.remove_fixture)
        self.base = Path(self.tmp.name)
        self.root = self.base / "main"
        self.root.mkdir()
        self.store = self.base / "store"
        server = subprocess.Popen(
            [str(HOST), "--data-root", str(self.store)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8",
        )
        self.addCleanup(self.close_server, server)
        self.assertIn("server_id", json.loads(server.stdout.readline()))
        self.run_cmd(["git", "init", str(self.root)])
        result = self.run_cmd([str(EXE), "--data-root", str(self.store), "--format", "json", "init", "--root", str(self.root), "--key", "IDT"])
        self.project = json.loads(result.stdout)["project_id"]
        (self.root / ".tasks.json").write_text(json.dumps({"project_id": self.project}), encoding="utf-8")
        self.run_cmd(["git", "-C", str(self.root), "add", ".tasks.json"])
        self.run_cmd(["git", "-C", str(self.root), "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-m", "identity fixture"])

    def close_server(self, server):
        try:
            server.communicate(input="\n", timeout=30)
        except subprocess.TimeoutExpired:
            server.kill()
            server.communicate()
            self.fail("fixture shutdown timed out")
        self.assertEqual(server.returncode, 0)

    def remove_fixture(self):
        # All paths belong to the unique TemporaryDirectory created above.
        for child in self.base.rglob("*"):
            if child.is_file():
                child.chmod(0o600)
        self.tmp.cleanup()

    def run_cmd(self, args, expected=0):
        result = subprocess.run(args, text=True, encoding="utf-8", capture_output=True)
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        return result

    def invoke(self, cwd, *args, expected=0):
        result = subprocess.run(
            [str(EXE), "--data-root", str(self.store), "--format", "json", *args],
            cwd=cwd,
            text=True,
            encoding="utf-8",
            capture_output=True,
        )
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        return result

    def test_main_and_unbound_worktree_use_identical_project(self):
        worktree = self.base / "worktree"
        self.run_cmd(["git", "-C", str(self.root), "worktree", "add", "--detach", str(worktree)])
        for root in [self.root, worktree]:
            nested = root / "src/deep"
            nested.mkdir(parents=True)
            result = self.invoke(nested, "rules", "show")
            self.assertEqual(json.loads(result.stdout)["project_id"], self.project)
        self.run_cmd(["git", "-C", str(self.root), "worktree", "remove", str(worktree)])

    def test_malformed_identity_fails_closed(self):
        identity = self.root / ".tasks.json"
        for text in ['{}', '{"project_id":"oops"}', '{"project_id":4}', '{', '{"project_id":"' + self.project + '","extra":1}']:
            identity.write_text(text, encoding="utf-8")
            self.assertIn(".tasks.json", self.invoke(self.root, "list", expected=2).stderr)

    def test_unknown_project_fails_without_mutating_store(self):
        before = {str(p.relative_to(self.store)): hashlib.sha256(p.read_bytes()).hexdigest() for p in self.store.rglob("*") if p.is_file()}
        (self.root / ".tasks.json").write_text(json.dumps({"project_id": str(uuid.uuid4())}), encoding="utf-8")
        result = self.invoke(self.root, "list", expected=3)
        self.assertIn("not found", result.stderr)
        after = {str(p.relative_to(self.store)): hashlib.sha256(p.read_bytes()).hexdigest() for p in self.store.rglob("*") if p.is_file()}
        self.assertEqual(before, after)

    def test_relative_body_file_and_explicit_override(self):
        nested = self.root / "nested"
        nested.mkdir()
        (nested / "body.md").write_text("Outcome: preserve caller-relative paths", encoding="utf-8")
        result = self.invoke(nested, "create", "--title", "relative path fixture", "--body-file", "body.md")
        self.assertEqual(json.loads(result.stdout)["project_id"], self.project)
        (self.root / ".tasks.json").write_text('{"project_id":"invalid"}', encoding="utf-8")
        result = self.invoke(nested, "--project", self.project, "list")
        self.assertEqual(json.loads(result.stdout)["project_id"], self.project)

    def test_non_git_uses_nearest_identity_and_does_not_skip_invalid_one(self):
        project = self.base / "svn-project"
        nested = project / "src/deep"
        nested.mkdir(parents=True)
        (project / ".tasks.json").write_text(json.dumps({"project_id": self.project}), encoding="utf-8")
        self.assertEqual(json.loads(self.invoke(nested, "rules", "show").stdout)["project_id"], self.project)
        (nested.parent / ".tasks.json").write_text('{"project_id":"invalid"}', encoding="utf-8")
        self.assertIn("is not a UUID", self.invoke(nested, "list", expected=2).stderr)

    def test_unicode_rules_and_literal_routing_words_are_not_overrides(self):
        body = self.root / "body.md"
        body.write_text("rules Ω 日本語", encoding="utf-8")
        self.run_cmd([str(EXE), "--data-root", str(self.store), "--project", self.project, "rules", "set", "--body-file", str(body), "--expect-version", "1"])
        result = self.invoke(self.root, "create", "--title=--project", "--body-file", str(body))
        task_id = json.loads(result.stdout)["data"]["id"]
        self.assertEqual(json.loads(self.invoke(self.root, "show", f"IDT-{task_id}", "--rules").stdout)["data"]["rules"], "rules Ω 日本語")
        result = self.invoke(self.root, "search", "--", "--project")
        self.assertEqual(json.loads(result.stdout)["data"]["items"][0]["id"], task_id)


if __name__ == "__main__":
    unittest.main()
