"""Exercise the read-only decision and the write job's final race checks offline."""
import subprocess
import textwrap
import unittest
from pathlib import Path

from ci_macos_retry import NOT_ACQUIRED, should_retry


class Decision(unittest.TestCase):
    def setUp(self):
        self.run_info = dict(
            id=42, head_repository={"full_name": "owner/project"}, head_branch="main",
            head_sha="tip", path=".github/workflows/check.yml", event="push",
            status="completed", conclusion="failure", run_attempt=1,
        )
        self.build = dict(
            name="macos / build", id=7, status="completed", conclusion="cancelled",
            labels=["macos-15"], runner_id=0, runner_name="", steps=[], run_attempt=1,
        )
        self.release = dict(self.build, name="macos / release", id=8, conclusion="success")
        self.jobs = [
            self.build, self.release, dict(name="linux-arm", status="completed", conclusion="skipped"),
        ]
        self.errors = [NOT_ACQUIRED]

    def decision(self, total=None):
        attempt = self.run_info["run_attempt"]

        def get(path):
            if path == f"actions/runs/42/attempts/{attempt}/jobs?per_page=100":
                return dict(jobs=self.jobs, total_count=total or len(self.jobs))
            self.assertIn(path, ("check-runs/7/annotations?per_page=100",
                                 "check-runs/8/annotations?per_page=100"))
            return [dict(annotation_level="failure", message=m) for m in self.errors]

        return should_retry(self.run_info, "owner/project", "tip", get)

    def test_one_or_both_drops_in_the_original_workflow(self):
        for event in ("push", "schedule", "workflow_dispatch"):
            self.run_info["event"] = event
            for conclusion in ("success", "cancelled"):
                self.release["conclusion"] = conclusion
                self.assertTrue(self.decision())

    def test_two_retries_only_and_only_for_this_attempt(self):
        self.run_info["run_attempt"] = 2
        self.assertFalse(self.decision())
        self.build["run_attempt"] = 2
        self.assertTrue(self.decision())
        self.run_info["run_attempt"] = self.build["run_attempt"] = 3
        self.assertFalse(self.decision())

    def test_reject_another_source_or_an_ineligible_run(self):
        for key, other in dict(
            head_repository={"full_name": "fork/project"}, head_branch="feature",
            head_sha="old", path=".github/workflows/release.yml", event="pull_request",
            status="in_progress", conclusion="cancelled",
        ).items():
            with self.subTest(key=key):
                original = self.run_info[key]
                self.run_info[key] = other
                self.assertFalse(self.decision())
                self.run_info[key] = original

    def test_never_repeat_a_job_that_started_or_failed(self):
        for key, value in dict(
            runner_name="host", runner_id=10, steps=[{"name": "Set up job"}],
            labels=["ubuntu-24.04"], conclusion="failure",
        ).items():
            with self.subTest(key=key):
                self.jobs[0] = dict(self.build, **{key: value})
                self.assertFalse(self.decision())

    def test_never_retry_a_mixed_failure_or_an_incomplete_page(self):
        self.assertFalse(self.decision(total=101))
        self.jobs.append(dict(name="linux / tests (1/4)", status="completed", conclusion="failure"))
        self.assertFalse(self.decision())
        self.jobs.pop()
        self.jobs.remove(self.release)
        self.assertFalse(self.decision())

    def test_a_cancellation_without_an_acquisition_error_is_not_a_drop(self):
        for errors in ([], ["Other error"], [NOT_ACQUIRED, "Other error"]):
            self.errors = errors
            self.assertFalse(self.decision())
        self.build["conclusion"] = "success"
        self.errors = [NOT_ACQUIRED]
        self.assertFalse(self.decision())


class Request(unittest.TestCase):
    def request(self, state="tip\t1\tcompleted\tfailure", tip="tip"):
        # Run the actual final step with a stubbed CLI and no credentials.
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows/retry-macos.yml"
        write_job = workflow.read_text().split("\n  retry:\n", 1)[1]
        self.assertNotIn("uses:", write_job)
        script = textwrap.dedent(write_job.split("        run: |\n", 1)[1])
        stub = '''
        gh() {
          case "$*" in
            "api repos/owner/project/actions/runs/42 --jq "*) echo "$STATE" ;;
            "api repos/owner/project/git/ref/heads/main --jq "*) echo "$TIP" ;;
            "api --method POST repos/owner/project/actions/runs/42/rerun-failed-jobs") echo POST ;;
            *) exit 9 ;;
          esac
        }
        '''
        result = subprocess.run(
            ["bash", "-c", stub + script], check=True, text=True, capture_output=True,
            env=dict(GITHUB_REPOSITORY="owner/project", GITHUB_SHA="tip", RUN_ID="42",
                     ATTEMPT="1", STATE=state, TIP=tip),
        )
        return result.stdout.splitlines().count("POST")

    def test_only_retry_unchanged_attempt_on_the_current_tip(self):
        self.assertEqual(self.request(), 1)
        self.assertEqual(self.request(tip="newer"), 0)
        self.assertEqual(self.request(state="tip\t2\tcompleted\tfailure"), 0)
        self.assertEqual(self.request(state="tip\t1\tin_progress\t"), 0)
        self.assertEqual(self.request(state="tip\t1\tcompleted\tsuccess"), 0)


if __name__ == "__main__":
    unittest.main()
