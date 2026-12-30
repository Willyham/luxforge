"""Read-only decision for retry-macos.yml. The write job never runs this file."""
import json
import os
import subprocess
from pathlib import Path

MAC_JOBS = {"macos / build", "macos / release"}
NOT_ACQUIRED = "The job was not acquired by Runner of type hosted even after multiple attempts"


def should_retry(run, repository, sha, get):
    """GitHub reruns *all* unsuccessful jobs. Every one must be a confirmed runner drop."""
    if not (
        run["head_repository"]["full_name"] == repository
        and run["head_branch"] == "main"
        and run["head_sha"] == sha
        and run["path"] == ".github/workflows/check.yml"
        and run["event"] in ("push", "schedule", "workflow_dispatch")
        and run["status"] == "completed"
        and run["conclusion"] == "failure"
        and run["run_attempt"] in (1, 2)
    ):
        return False

    attempt = run["run_attempt"]
    page = get(f"actions/runs/{run['id']}/attempts/{attempt}/jobs?per_page=100")
    jobs = page["jobs"]
    # Do not decide from a partial page, a still-running job or a changed platform layout.
    mac = [j for j in jobs if j["name"] in MAC_JOBS]
    if (len(jobs) != page["total_count"] or len(mac) != len(MAC_JOBS)
            or {j["name"] for j in mac} != MAC_JOBS):
        return False
    dropped = []
    for job in jobs:
        if job["status"] != "completed":
            return False
        if job["conclusion"] == "success":
            continue
        if job["conclusion"] == "skipped" and job["name"] not in MAC_JOBS:
            continue
        if not (
            job["name"] in MAC_JOBS
            and job["run_attempt"] == attempt
            and job["labels"] == ["macos-15"]
            and job["conclusion"] == "cancelled"
            and job["runner_id"] == 0
            and job["runner_name"] == ""
            and job["steps"] == []
        ):
            return False
        dropped.append(job)

    for job in dropped:
        annotations = get(f"check-runs/{job['id']}/annotations?per_page=100")
        errors = [a["message"] for a in annotations if a["annotation_level"] == "failure"]
        if errors != [NOT_ACQUIRED]:
            return False
    return bool(dropped)


def main():
    repository = os.environ["GITHUB_REPOSITORY"]
    run = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["workflow_run"]

    def get(path):
        return json.loads(subprocess.check_output(["gh", "api", f"repos/{repository}/{path}"]))

    retry = should_retry(run, repository, os.environ["GITHUB_SHA"], get)
    print("Only unclaimed Mac jobs failed." if retry else "No automatic retry.")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
        print(f"retry={str(retry).lower()}", file=out)


if __name__ == "__main__":
    main()
