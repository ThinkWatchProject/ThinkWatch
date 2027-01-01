"""Reuse only a successful full PR run of the exact Git tree checked out here."""
import datetime as dt
import json
import os
import subprocess


def api(path):
    return json.loads(subprocess.check_output(
        ["gh", "api", f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}"], timeout=12))


def tested(repo, commit, branch, tree, now, get):
    for pr in get(f"commits/{commit}/pulls"):
        if (pr["merge_commit_sha"] != commit or not pr["merged_at"]
                or pr["base"]["ref"] != branch or pr["head"]["repo"]["full_name"] != repo):
            continue
        head = pr["head"]["sha"]
        path = f"actions/workflows/ci.yml/runs?event=pull_request&head_sha={head}&status=success"
        for run in get(path)["workflow_runs"]:
            if (run["conclusion"] != "success" or run["event"] != "pull_request"
                    or run["head_sha"] != head or run["head_repository"]["full_name"] != repo
                    or run["path"] != ".github/workflows/ci.yml"):
                continue
            started = dt.datetime.fromisoformat(run["created_at"].replace("Z", "+00:00"))
            if not dt.timedelta() <= now - started < dt.timedelta(days=1):
                continue
            # GitHub reports the PR head SHA, but checkout tested a synthetic merge.
            # Only the full run records that tree. Reuse cannot renew the 24h window.
            jobs = get(f"actions/runs/{run['id']}/jobs?per_page=100")["jobs"]
            if any(
                job["name"] == "Integration Tests (PostgreSQL 19)" and job["conclusion"] == "success"
                and any(step["name"] == f"Integration tests · {tree}" and step["conclusion"] == "success"
                        for step in job["steps"])
                for job in jobs
            ):
                return run["id"]
    return None


def lookup(repo, event, branch, sha, tree, now, get=api):
    if event not in ("pull_request", "push") or branch not in ("dev", "main"):
        return None
    if branch == "dev":
        # A release sync can start while main's images are still building.
        # Go back to the original release PR, even for the subsequent dev push.
        main = get("commits/main")
        if main["commit"]["tree"]["sha"] == tree:
            return tested(repo, main["sha"], "main", tree, now, get)
    if event == "push":
        return tested(repo, sha, branch, tree, now, get)
    return None


def main():
    tree = subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], text=True).strip()
    run = None
    try:
        run = lookup(os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_EVENT_NAME"],
                     os.environ.get("GITHUB_BASE_REF") or os.environ["GITHUB_REF_NAME"],
                     os.environ["GITHUB_SHA"], tree, dt.datetime.now(dt.timezone.utc))
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as exc:
        print(f"Could not verify earlier CI ({type(exc).__name__}). Running all checks.")
    print(f"Reusing successful PR run {run} for {tree}" if run else f"Checking {tree}")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print(f"tree={tree}", file=output)
        print(f"reuse={'true' if run else 'false'}", file=output)


if __name__ == "__main__":
    main()
