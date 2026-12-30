# Build and test costs

The aim is a short path from an edit to a reliable answer, locally and on a push to
`main`. Keep the editor's runtime, release profile, dependency pins, source revision and
all verification gates intact. No change here authorizes a different distribution build
or running pull requests on a private machine.

## Developer loop

Keep headless commands independent of the editor wherever possible. Quick verification
must still run the repository gate, lint and the fast tests, fail on a component error,
and write the usual console log and machine-readable and human-readable summaries.
Keep incremental compilation on for local use. Compare tools on the same checkout and
profile, separating startup, compilation and test execution. A no-op rebuild measures
startup, not the cost of an edit.

## Hosted checks

Use the jobs and steps of completed runs to separate queue time, transfer, compilation
and test execution. Reuse build products only when Cargo can validate their inputs.
Untrusted builds must never populate the cache used by main. Keep runner, toolchain
and native compiler boundaries. Retain clean builds on a cache miss and limit the space
used by snapshots to keep the active jobs warm.

Keep every platform and test category, including the native watcher gate, doctests,
the nightly additions and the packaged editor checks. Every ordinary test must belong
to exactly one shard. A missing runner, failed test or absent package must stay visible.
Only unclaimed jobs are candidates for automatic retry. An editor acceptance run and
the package must retain their source identity, optimized code and rendering contracts.

### Unclaimed Mac runners

Keep the original workflow run, revision, event and nightly test selection. Request
at most two retries on the current tip of `main`. Reuse all successful jobs. The
read-only check must confirm every unsuccessful job was a required Mac job with
no runner, no steps and GitHub's explicit hosted-runner acquisition error. Ignore
pull requests, other repositories, cancelled runs, changed tips, incomplete metadata
and genuine job failures.

Only the isolated retry job may use `actions: write`. It runs no checked-out code,
downloads no artifacts, and checks the run attempt and current branch tip again
before asking GitHub to rerun failed jobs. No token is passed to the editor or its
tests. Exercise both the decision and the request with recorded and synthetic
inputs, including an intervening push and an already retried run.

## Verification

Exercise changed cache and command behavior with focused tests, including stale input
and failure paths. Check workflow syntax and repository policy. Use the normal local
handoff checks, then follow the published commit through CI. Report timings for
comparable steps with their cache state and distinguish completed checks from gaps.
The implementer chooses the scheduling, cache layout and tooling split on this evidence.
