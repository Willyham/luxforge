# Fast development-tool startup

## Behavior and scope

`cargo xtask` uses a small `xtask-cli` package for repository validation, formatting,
Clippy, tests, builds, dependency audits and quick verification. Its only workspace
library is the update feed leaf. The full `xtask` package depends on that shared tooling
library, so the validators, parallel test runner, launch helpers and verification
executor have one implementation and their tests run once.

`cargo xtask verify --output NEW` and an explicit `--tier quick` start `check --quick`
as a child of the CLI. The check still builds every workspace test binary, including
the photo harness tests. This avoids first building a standalone copy of the harness
and its transitive dependencies. Both entry points use the same argument parser,
deadline, console log, summary files and exit status rules.

Photo, evidence, packaging and other verification tiers delegate to the full `xtask`
package through Cargo. Passing `--manifest` also takes this path for validation by the
RAW reader, including on quick. Arguments remain OS strings, the debug/release profile is
preserved and the child's exit status reaches the caller. Explicit
`cargo run --release --locked --package xtask -- ...` commands remain available.
The whole workspace's Clippy and test commands include both packages and all
acceptance tests; no feature flag removes tests from ordinary verification.

## Constraints and acceptance

- Keep source validation, exact advisory versions, UTC expiry and task checks intact.
- Keep compiler-wrapper and package-environment handling for nested Cargo commands.
- Reject unknown commands before building photo tooling. Forward heavy-command
  arguments without shell interpolation and preserve incomplete-verification exit codes.
- Enforce the lightweight package's dependency boundary through the repository rules.
- Prove the resolved dependency graph excludes photo/native libraries, compare fresh
  builds with incremental compilation and sccache disabled, and distinguish local
  build measurements from hosted CI savings.
- Run focused tests and a delegated command without an app launch, then the final
  quick tier. Update the development guide, architecture, feature status and user guide.

The [build and test contract](../engineering/build-and-test.md) covers hosted scheduling
and caching. Release profiles, editor behavior and renderer settings are unchanged.

## Measured startup scope

On the owner's M4, Rust 1.94.0, one fresh dev build per variant with registry sources
already present, separate empty target directories, incremental compilation disabled
and sccache bypassed:

| Tool entry point | Fresh compilation |
| --- | --- |
| Full photo/evidence `xtask` | 72.44 s |
| Lightweight `xtask-cli` | 4.06 s |

This comparison informed the split between the two entry points. Its scope is fresh
tool compilation on the stated toolchain. Whole-workspace checks still compile and
test the photo and evidence tools. Evaluate cache reuse separately on hosted jobs.
