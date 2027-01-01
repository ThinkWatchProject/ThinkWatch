"""Find both architectures from the concurrent Release, or leave CI to build them."""
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time


def api(path):
    return json.loads(subprocess.check_output(
        ["gh", "api", f"repos/{os.environ['GITHUB_REPOSITORY']}/actions/{path}"], timeout=15))


def release(sha, get=api, sleep=time.sleep):
    # The annotated tag usually follows the main push by a few seconds.
    for attempt in range(4):
        if attempt:
            sleep(10)
        runs = get(f"workflows/release.yml/runs?event=push&head_sha={sha}")["workflow_runs"]
        for run in runs:
            if (run["head_sha"] != sha or run["event"] != "push"
                    or run["path"] != ".github/workflows/release.yml"
                    or not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+(?:-[-.\w]+)?", run["head_branch"])):
                continue
            print(f"Checking Release run {run['id']}", flush=True)
            deadline = time.monotonic() + 30 * 60
            while run["status"] != "completed" and time.monotonic() < deadline:
                sleep(30)
                run = get(f"runs/{run['id']}")
            if run["conclusion"] == "success" and run["head_sha"] == sha:
                return run["id"]
            return None
    return None


def digests(root):
    result = {}
    for component in ("server", "web"):
        for arch in ("amd64", "arm64"):
            directory = root / f"digests-{component}-linux-{arch}"
            (file,) = directory.iterdir()
            if not re.fullmatch("[a-f0-9]{64}", file.name) or not file.is_file():
                raise ValueError("Malformed digest artifact")
            result[f"{component}_{arch}"] = file.name
    if len(set(result.values())) != len(result):
        raise ValueError("Duplicate image digests")
    return result


def main():
    try:
        run = release(os.environ["GITHUB_SHA"])
        if not run:
            return
        with tempfile.TemporaryDirectory() as temp:
            subprocess.run(["gh", "run", "download", str(run), "-R", os.environ["GITHUB_REPOSITORY"],
                            "-p", "digests-*", "-D", temp], check=True, timeout=60)
            values = digests(Path(temp))
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            for key, value in values.items():
                print(f"{key}={value}", file=output)
            print("ready=true", file=output)
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as exc:
        print(f"Cannot reuse release images ({type(exc).__name__}). Building from source.")


if __name__ == "__main__":
    main()
