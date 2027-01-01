import datetime as dt
from pathlib import Path
import tempfile
import unittest

from release_images import digests, release

from ci_reuse import lookup


class Reuse(unittest.TestCase):
    def setUp(self):
        self.pr = dict(merge_commit_sha="merged", merged_at="today", base=dict(ref="main"),
                       head=dict(sha="tip", repo=dict(full_name="org/repo")))
        self.run = dict(id=7, event="pull_request", path=".github/workflows/ci.yml",
                        head_sha="tip", head_repository=dict(full_name="org/repo"),
                        created_at="2026-01-01T01:00:00Z", conclusion="success")
        self.step = dict(name="Integration tests · tree", conclusion="success")
        self.job = dict(name="Integration Tests (PostgreSQL 19)", conclusion="success", steps=[self.step])

    def check(self, event="push", branch="main", tree="tree"):
        def get(path):
            if path == "commits/main":
                return dict(sha="merged", commit=dict(tree=dict(sha="tree")))
            if path == "commits/merged/pulls":
                return [self.pr]
            if path.startswith("actions/workflows/ci.yml/runs?"):
                return dict(workflow_runs=[self.run])
            if path.startswith("actions/runs/7/jobs?"):
                return dict(jobs=[self.job])
            self.fail(path)
        now = dt.datetime(2026, 1, 1, 2, tzinfo=dt.timezone.utc)
        return lookup("org/repo", event, branch, "merged", tree, now, get)

    def test_merge_and_sync_use_only_the_original_run(self):
        self.assertIsNone(self.check("pull_request"))
        self.assertIsNone(self.check("workflow_dispatch"))
        self.assertEqual(self.check(), 7)
        self.assertEqual(self.check("pull_request", "dev"), 7)
        self.assertEqual(self.check("push", "dev"), 7)
        self.assertIsNone(self.check("pull_request", "dev", "conflict-resolution"))
        self.pr["base"]["ref"] = "dev"
        self.step["name"] = "Integration tests · feature"
        self.assertEqual(self.check("push", "dev", "feature"), 7)

    def test_incomplete_or_mismatched_evidence(self):
        for obj, key, bad in [
            (self.job, "steps", []), (self.job, "conclusion", "skipped"),
            (self.step, "name", "Integration tests · other"), (self.step, "conclusion", "skipped"),
            (self.run, "conclusion", "failure"), (self.run, "event", "push"),
            (self.run, "created_at", "2025-12-31T02:00:00Z"), (self.run, "head_sha", "old"),
            (self.pr, "merge_commit_sha", "other"), (self.pr, "merged_at", None),
            (self.pr["head"]["repo"], "full_name", "fork"), (self.pr["base"], "ref", "dev"),
        ]:
            with self.subTest(key=key, bad=bad):
                old, obj[key] = obj[key], bad
                self.assertIsNone(self.check())
                obj[key] = old


class ReleaseImages(unittest.TestCase):
    def test_only_successful_tag_build_for_this_commit(self):
        run = dict(id=1, head_sha="sha", head_branch="v1.2.3", event="push", status="completed",
                   path=".github/workflows/release.yml", conclusion="success")
        for change in [{}, {"head_sha": "old"}, {"conclusion": "failure"}, {"head_branch": "main"}]:
            self.assertEqual(release("sha", lambda _: dict(workflow_runs=[{**run, **change}]),
                                     lambda _: None), None if change else 1)

    def test_require_four_distinct_architecture_digests(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for index, pair in enumerate(("server-linux-amd64", "server-linux-arm64",
                                          "web-linux-amd64", "web-linux-arm64")):
                folder = root / f"digests-{pair}"
                folder.mkdir()
                file = folder / (str(index) * 64)
                file.touch()
            self.assertEqual(digests(root)["web_arm64"], "3" * 64)
            for invalid in ["0" * 64, "not-a-digest"]:
                file = file.rename(folder / invalid)
                with self.assertRaises(ValueError):
                    digests(root)
            file.unlink()
            with self.assertRaises(ValueError):
                digests(root)


if __name__ == "__main__":
    unittest.main()
