//! The commands that require a photo build, the smoke scenario catalogue or RAW manifests.
//! The executor and reports are shared with the lightweight quick path.
use crate::*;
use std::{process::Stdio, time::Duration};
use xtask_cli::verify::{Request, Spec, Tier, quick_plan, spec};

pub fn run(root: &Path, request: Request) -> Result {
    verify::run(root, request, |tier, manifest| {
        let sources = manifest.map(raw::sources).transpose()?;
        Ok(plan(
            tier,
            sources.as_deref(),
            fixtures::present(&root.join("fixtures/generated")),
        ))
    })
}

/// The release gate's bound: `gpu-qualification` renders every stack of the corpus on the reference
/// renderer and on the GPU at four views, which takes far longer than any other component, so it
/// alone is killed only after three hours.
const GATE_DEADLINE: Duration = Duration::from_secs(3 * 60 * 60);

/// The 24 MP generated workload's path, relative to the repository root, that the timing
/// components read as their `--source`. `fixtures::TABLE` is the one table of what `generate`
/// writes and what a directory needs to hold; this just names its first entry's location so the
/// path is built from the same table rather than repeated as a second literal.
fn twenty_four_mp() -> String {
    format!("fixtures/generated/{}", fixtures::TABLE[0].file)
}

/// The 60 MP generated workload's path, `fixtures::TABLE`'s second entry, as [`twenty_four_mp`]
/// names the first.
fn sixty_mp() -> String {
    format!("fixtures/generated/{}", fixtures::TABLE[1].file)
}

/// One `cargo test` invocation `raw-authentic` runs: the package and integration-test binary that
/// hold the `#[ignore]`d authentic-file tests, and the filters that select the ones it can answer:
/// the module that holds them in a binary of several, or, where more than one test in a binary is
/// `#[ignore]`d for a reason `raw-authentic` cannot answer (a separate CC0 public-fixture directory
/// no manifest here names), the exact names of the ones it can.
struct Authentic {
    package: &'static str,
    test: &'static str,
    filters: &'static [&'static str],
}

/// The authentic RAW tests `raw-authentic` can run from a manifest alone: every ignored test in
/// `luxforge-raw`'s `real_files` and in the `raw` module of `luxforge-cli`'s `json_cli` that needs
/// nothing beyond one `LUXFORGE_RAW_OWNER_DIR` directory of exactly-named files
/// (`docs/engineering/development.md`). `real_files` also holds `authentic_public_modes_preserve_sources_and_develop_float`
/// and `nikon_high_efficiency_is_refused_and_lossless_controls_decode`, which need their own
/// separate `LUXFORGE_RAW_PUBLIC_DIR` and `LUXFORGE_RAW_POPULAR_DIR` of CC0 fixtures no manifest here
/// names, so they are filtered out rather than left to fail on a missing environment variable.
const AUTHENTIC: [Authentic; 2] = [
    Authentic {
        package: "luxforge-raw",
        test: "real_files",
        filters: &[
            "authentic_owner_modes_preserve_sources_and_develop_float",
            "required_dji_opcodes_are_applied_to_fc3411",
            "malformed_or_unknown_dji_opcode_fails_explicitly",
        ],
    },
    Authentic {
        package: "luxforge-cli",
        test: "json_cli",
        filters: &["raw::"],
    },
];

fn authentic_args(invocation: &Authentic) -> Vec<String> {
    let mut args: Vec<String> = ["test", "--release", "--locked", "--package"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    args.push(invocation.package.into());
    args.extend(["--test".into(), invocation.test.into()]);
    args.extend(["--".into(), "--ignored".into(), "--nocapture".into()]);
    args.extend(invocation.filters.iter().map(|f| (*f).to_owned()));
    args
}

/// The manifest's own RAW directory: the parent of its sources, which is where every filename the
/// authentic tests read (`nikon_z6.NEF`, `fujifilm_x100vi.RAF`, `mavic_air_2s.DNG`, …) lives, since
/// the manifest's sources are exactly the owner's qualified files in that one directory.
fn owner_dir(sources: &[(String, PathBuf)]) -> Result<PathBuf> {
    sources
        .first()
        .and_then(|(_, path)| path.parent())
        .map(Path::to_path_buf)
        .ok_or_else(|| "RAW manifest has no source to read an owner directory from".into())
}

/// Run the authentic RAW tests a manifest makes possible: the owner-supplied native and JSON tests
/// that are otherwise `#[ignore]`d and sit in no tier at all. Every invocation is logged to its own
/// file inside `out`, and `result.json` records what was run, against which directory, and whether
/// it all passed.
pub fn authentic(root: &Path, manifest_path: &Path, out: &Path) -> Result {
    ensure(!out.exists(), "RAW authentic output must be new")?;
    fs::create_dir_all(out)?;
    let sources = raw::sources(manifest_path)?;
    let dir = owner_dir(&sources)?;
    let mut result = json!({
        "status":"failed",
        "manifest":manifest_path,
        "owner_dir":dir,
        "invocations":AUTHENTIC.iter().map(|i| json!({"package":i.package,"test":i.test,"filters":i.filters})).collect::<Vec<_>>(),
    });
    let checked = (|| -> Result {
        for (index, invocation) in AUTHENTIC.iter().enumerate() {
            let log = out.join(format!("{}-{}.log", invocation.package, invocation.test));
            let file = fs::File::create(&log)?;
            let args = authentic_args(invocation);
            let status = cargo_command()
                .current_dir(root)
                .env("LUXFORGE_RAW_OWNER_DIR", &dir)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(file.try_clone()?)
                .stderr(file)
                .status()?;
            ensure(
                status.success(),
                format!(
                    "Authentic RAW test {} of {} ({} --test {}) failed; see {}",
                    index + 1,
                    AUTHENTIC.len(),
                    invocation.package,
                    invocation.test,
                    log.display()
                ),
            )?;
        }
        Ok(())
    })();
    match &checked {
        Ok(()) => result["status"] = json!("passed"),
        Err(e) => result["error"] = json!(e.to_string()),
    }
    write_json(&out.join("result.json"), &result)?;
    checked
}

/// What each tier runs, in order. Every tier includes the ones below it. The rendered scenarios are
/// the one block that runs through a pool; the timing components run strictly serially, in this
/// order, after everything else in the tier and behind the host-wide timing lock, so nothing else
/// on the machine is competing with them from this command.
///
/// `manifest` is the manifest's own sources, `(id, absolute path)`, read once by the caller through
/// the one RAW manifest reader; `None` when `--manifest` was not given. Building one `raw-editor`
/// one `raw-panel` and one `look` component per source and one RAW `performance` component needs the source
/// list itself, not just whether a manifest was given.
fn plan(tier: Tier, manifest: Option<&[(String, PathBuf)]>, fixtures: bool) -> Vec<Spec> {
    let mut specs = Vec::new();
    if !fixtures && tier != Tier::Quick {
        specs.push(Spec {
            output: false,
            ..spec("generate-fixtures", "setup", &["generate-fixtures"])
        });
    }
    // Quick is the fast headless subset: `check --quick` leaves out the slow tests and the
    // doctests. Every other tier runs the whole `check` and the release acceptance journey.
    if tier == Tier::Quick {
        return quick_plan();
    } else {
        specs.push(Spec {
            output: false,
            ..spec("check", "headless", &["check"])
        });
        specs.push(Spec {
            output: false,
            ..spec("native-watchers", "native", &["test", "--native-watchers"])
        });
        specs.push(Spec {
            result: Some("result.json"),
            ..spec("editor-acceptance", "headless", &["editor-acceptance"])
        });
    }
    if tier.rendered() {
        for scenario in smoke::SCENARIOS.iter().filter(|scenario| {
            if tier == Tier::Full {
                scenario.full()
            } else {
                scenario.rendered()
            }
        }) {
            specs.push(Spec {
                result: Some("result.json"),
                binary: true,
                ..spec(
                    &format!("smoke-{}", scenario.name),
                    "rendered",
                    &["smoke", "--scenario", scenario.name],
                )
            });
        }
    }
    if tier == Tier::Full {
        // The release gate: every stack of the corpus on the reference renderer and on the GPU,
        // each output kind the GPU renders held to its recorded limit. It runs alone, after the
        // pool, since it fills the host's cores and the device; given the RAW manifest when the run
        // has one, and incomplete without it. It can take hours, so only `full` runs it.
        specs.push(Spec {
            result: Some("report.json"),
            manifest: true,
            deadline: GATE_DEADLINE,
            ..spec("gpu-qualification", "gate", &["gpu-qualification"])
        });
        let sources = manifest.unwrap_or(&[]);
        // The RAW editor journey once per manifest source, each run given the manifest that lists
        // it. Without a manifest there is nothing to run it over, and the skip says so.
        if manifest.is_none() {
            specs.push(Spec {
                skip: Some("no --manifest"),
                ..spec("raw-editor", "full", &[])
            });
        }
        for (id, path) in sources {
            let path = path.to_string_lossy().into_owned();
            specs.push(Spec {
                result: Some("result.json"),
                binary: true,
                manifest: true,
                ..spec(
                    &format!("raw-editor-{id}"),
                    "full",
                    &["smoke", "--scenario", "raw-editor", "--source", &path],
                )
            });
        }
        for (id, path) in sources {
            let path = path.to_string_lossy().into_owned();
            specs.push(Spec {
                result: Some("result.json"),
                binary: true,
                manifest: true,
                ..spec(
                    &format!("raw-detail-{id}"),
                    "full",
                    &["smoke", "--scenario", "raw-detail", "--source", &path],
                )
            });
        }
        // The Corrections journeys once per manifest source: history, reopen, Select, Locate, the
        // overlay through the lens profile and the GPU, reference and batch exports on a RAW.
        for (id, path) in sources {
            let path = path.to_string_lossy().into_owned();
            specs.push(Spec {
                result: Some("result.json"),
                binary: true,
                ..spec(
                    &format!("raw-corrections-{id}"),
                    "full",
                    &["smoke", "--scenario", "raw-corrections", "--source", &path],
                )
            });
        }
        specs.push(Spec {
            result: Some("result.json"),
            manifest: true,
            skip: manifest.is_none().then_some("no --manifest"),
            ..spec("raw-authentic", "full", &["raw-authentic"])
        });
        for (id, path) in sources {
            let path = path.to_string_lossy().into_owned();
            specs.push(Spec {
                result: Some("result.json"),
                binary: true,
                ..spec(
                    &format!("raw-panel-{id}"),
                    "full",
                    &["smoke", "--scenario", "raw-panel", "--source", &path],
                )
            });
        }
        for (id, path) in sources {
            let path = path.to_string_lossy().into_owned();
            specs.push(Spec {
                result: Some("result.json"),
                binary: true,
                ..spec(
                    &format!("look-{id}"),
                    "full",
                    &["smoke", "--scenario", "look", "--source", &path],
                )
            });
        }
        if let Some((_, path)) = sources.first() {
            let path = path.to_string_lossy().into_owned();
            specs.push(Spec {
                result: Some("result.json"),
                binary: true,
                ..spec(
                    "raw-performance",
                    "full",
                    &["smoke", "--scenario", "performance", "--source", &path],
                )
            });
        }
        specs.push(Spec {
            result: Some("result.json"),
            binary: true,
            ..spec("hardening", "full", &["hardening"])
        });
    }
    if tier.timing() {
        specs.push(Spec {
            args: vec![
                "editor-performance".into(),
                "--source".into(),
                twenty_four_mp(),
            ],
            result: Some("result.json"),
            ..spec("editor-performance", "timing", &[])
        });
        specs.push(Spec {
            args: vec!["editor-latency".into(), "--source".into(), twenty_four_mp()],
            result: Some("latency.json"),
            binary: true,
            ..spec("editor-latency", "timing", &[])
        });
        specs.push(Spec {
            args: vec![
                "editor-latency".into(),
                "--source".into(),
                twenty_four_mp(),
                "--mode".into(),
                "burst".into(),
            ],
            result: Some("latency.json"),
            binary: true,
            ..spec("editor-latency-burst", "timing", &[])
        });
        // The Corrections workspace's brush stroke, its commit and a source-handle drag, at both
        // generated photo sizes: a repair's cost grows with the frame it is drafted over.
        for (name, source) in [
            ("editor-latency-corrections", twenty_four_mp()),
            ("editor-latency-corrections-60mp", sixty_mp()),
        ] {
            specs.push(Spec {
                args: vec![
                    "editor-latency".into(),
                    "--source".into(),
                    source,
                    "--mode".into(),
                    "corrections".into(),
                ],
                result: Some("latency.json"),
                binary: true,
                ..spec(name, "timing", &[])
            });
        }
        // The same gestures on each supplied RAW, when the run has a manifest (`full`).
        for (id, path) in manifest.unwrap_or(&[]) {
            specs.push(Spec {
                args: vec![
                    "editor-latency".into(),
                    "--source".into(),
                    path.to_string_lossy().into_owned(),
                    "--mode".into(),
                    "corrections".into(),
                ],
                result: Some("latency.json"),
                binary: true,
                ..spec(&format!("editor-latency-corrections-{id}"), "timing", &[])
            });
        }
        specs.push(Spec {
            result: Some("measurements.json"),
            binary: true,
            ..spec("measure", "timing", &["measure"])
        });
    }
    specs
}

#[cfg(test)]
mod tests {
    use super::*;
    use xtask_cli::verify::{LATENCY, TARGETS, arguments, directories, summary_row};

    fn names(tier: Tier, manifest: Option<&[(String, PathBuf)]>, fixtures: bool) -> Vec<String> {
        plan(tier, manifest, fixtures)
            .into_iter()
            .map(|s| s.name)
            .collect()
    }
    #[test]
    fn tiers_compose_in_order() {
        assert_eq!(names(Tier::Quick, None, true), ["check"]);
        assert_eq!(plan(Tier::Quick, None, true)[0].args, ["check", "--quick"]);
        assert_eq!(plan(Tier::Rendered, None, true)[0].args, ["check"]);
        let rendered = names(Tier::Rendered, None, true);
        assert_eq!(
            &rendered[..3],
            ["check", "native-watchers", "editor-acceptance"]
        );
        assert_eq!(
            plan(Tier::Rendered, None, true)[1].args,
            ["test", "--native-watchers"]
        );
        assert_eq!(
            rendered.len(),
            3 + smoke::SCENARIOS.iter().filter(|s| s.rendered()).count()
        );
        assert_eq!(
            &rendered[3..7],
            [
                "smoke-detail",
                "smoke-detail-fit",
                "smoke-detail-zoom",
                "smoke-empty",
            ]
        );
        // The slow scenarios and the release gate are `full`'s alone; rendered ends with the pool.
        assert_eq!(rendered.last().unwrap(), "smoke-unavailable");
        assert!(!rendered.iter().any(|n| n == "smoke-visibility-monitoring"));
        assert!(!rendered.iter().any(|n| n == "gpu-qualification"));
        assert_eq!(
            names(Tier::Timing, None, true),
            [
                "check",
                "native-watchers",
                "editor-acceptance",
                "editor-performance",
                "editor-latency",
                "editor-latency-burst",
                "editor-latency-corrections",
                "editor-latency-corrections-60mp",
                "measure"
            ]
        );
        // Without a manifest, `full` lists `raw-editor` and `raw-authentic`, skipped, and has no
        // source to build a `raw-panel` or RAW `performance` component from.
        let full = names(Tier::Full, None, true);
        assert_eq!(
            &full[..3],
            ["check", "native-watchers", "editor-acceptance"]
        );
        assert_eq!(
            full[3] == "smoke-visibility-monitoring",
            cfg!(target_os = "macos")
        );
        // The release gate alone after the pool, given the manifest when there is one and the
        // longest bound.
        let gate = full.iter().position(|n| n == "gpu-qualification").unwrap();
        assert_eq!(full[gate - 1], "smoke-unavailable");
        let gate = &plan(Tier::Full, None, true)[gate];
        assert_eq!(gate.args, ["gpu-qualification"]);
        assert_eq!(gate.tier, "gate");
        assert!(gate.output && gate.manifest && !gate.binary);
        assert_eq!(gate.deadline, GATE_DEADLINE);
        assert_eq!(gate.result, Some("report.json"));
        // Every scenario a checkout can open, the gate, then the RAW components and hardening,
        // then the timing components last.
        assert_eq!(
            &full[full.len() - 9..],
            [
                "raw-editor",
                "raw-authentic",
                "hardening",
                "editor-performance",
                "editor-latency",
                "editor-latency-burst",
                "editor-latency-corrections",
                "editor-latency-corrections-60mp",
                "measure"
            ]
        );
        assert_eq!(
            full.len(),
            3 + smoke::SCENARIOS.iter().filter(|s| s.full()).count() + 1 + 9
        );
        // Missing generated fixtures are produced first, and only where a tier needs them.
        assert_eq!(names(Tier::Quick, None, false)[0], "check");
        assert_eq!(names(Tier::Rendered, None, false)[0], "generate-fixtures");
        assert_eq!(names(Tier::Timing, None, false)[0], "generate-fixtures");
    }
    /// The Corrections latency runs once per generated photo size, on the release binary, and its
    /// report is read for rows like every other `editor-latency` run's.
    #[test]
    fn timing_measures_corrections_at_24_and_60_megapixels() {
        let timing = plan(Tier::Timing, None, true);
        for (name, source) in [
            ("editor-latency-corrections", "fixtures/generated/24mp.jpg"),
            (
                "editor-latency-corrections-60mp",
                "fixtures/generated/60mp.jpg",
            ),
        ] {
            let spec = timing.iter().find(|spec| spec.name == name).unwrap();
            assert_eq!(
                spec.args,
                [
                    "editor-latency",
                    "--source",
                    source,
                    "--mode",
                    "corrections"
                ]
            );
            assert_eq!((spec.tier, spec.result), ("timing", Some("latency.json")));
            assert!(spec.binary && spec.output);
        }
    }
    #[test]
    fn full_adds_raw_editor_detail_and_panel_per_source_and_one_raw_performance_run() {
        let sources = [
            ("z6".to_owned(), PathBuf::from("/tmp/z6.nef")),
            ("x100vi".to_owned(), PathBuf::from("/tmp/x100vi.raf")),
        ];
        let full = plan(Tier::Full, Some(&sources), true);
        let names: Vec<&str> = full.iter().map(|s| s.name.as_str()).collect();
        // One `raw-editor`, `raw-detail`, `raw-panel` and `look` component per manifest source, named by source id,
        // around `raw-authentic`, and one RAW `performance` run over the first source, all before
        // the timing tier, with `hardening` last in `full`'s own part of the plan.
        assert_eq!(
            &names[names.len() - 21..],
            [
                "raw-editor-z6",
                "raw-editor-x100vi",
                "raw-detail-z6",
                "raw-detail-x100vi",
                "raw-corrections-z6",
                "raw-corrections-x100vi",
                "raw-authentic",
                "raw-panel-z6",
                "raw-panel-x100vi",
                "look-z6",
                "look-x100vi",
                "raw-performance",
                "hardening",
                "editor-performance",
                "editor-latency",
                "editor-latency-burst",
                "editor-latency-corrections",
                "editor-latency-corrections-60mp",
                "editor-latency-corrections-z6",
                "editor-latency-corrections-x100vi",
                "measure",
            ]
        );
        let detail_z6 = full.iter().find(|s| s.name == "raw-detail-z6").unwrap();
        assert_eq!(
            detail_z6.args,
            [
                "smoke",
                "--scenario",
                "raw-detail",
                "--source",
                "/tmp/z6.nef"
            ]
        );
        assert!(detail_z6.binary && detail_z6.output && detail_z6.manifest);
        assert_eq!(detail_z6.skip, None);
        let panel_z6 = full.iter().find(|s| s.name == "raw-panel-z6").unwrap();
        assert_eq!(
            panel_z6.args,
            [
                "smoke",
                "--scenario",
                "raw-panel",
                "--source",
                "/tmp/z6.nef"
            ]
        );
        assert!(panel_z6.binary && panel_z6.output && !panel_z6.manifest);
        assert_eq!(panel_z6.skip, None);
        // The journey is the `raw-editor` smoke row, given the manifest that lists its source.
        let editor_z6 = full.iter().find(|s| s.name == "raw-editor-z6").unwrap();
        assert_eq!(
            arguments(
                editor_z6,
                Path::new("/v/raw-editor-z6"),
                Path::new("/bin/luxforge"),
                Some(Path::new("/m.json"))
            ),
            [
                "smoke",
                "--scenario",
                "raw-editor",
                "--source",
                "/tmp/z6.nef",
                "--output",
                "/v/raw-editor-z6/run",
                "--binary",
                "/bin/luxforge",
                "--manifest",
                "/m.json"
            ]
        );
        assert_eq!(editor_z6.result, Some("result.json"));
        assert!(smoke::find("raw-editor").is_ok_and(|row| row.listed()));
        let performance = full.iter().find(|s| s.name == "raw-performance").unwrap();
        assert_eq!(
            performance.args,
            [
                "smoke",
                "--scenario",
                "performance",
                "--source",
                "/tmp/z6.nef"
            ]
        );
        // Without a manifest there is no source to run any of them over.
        let without = plan(Tier::Full, None, true);
        assert!(without.iter().all(|s| !s.name.starts_with("raw-panel")
            && !s.name.starts_with("look-")
            && !s.name.starts_with("raw-editor-")
            && s.name != "raw-performance"));
    }
    #[test]
    fn a_missing_manifest_skips_raw_editor_instead_of_passing_it() {
        let without = plan(Tier::Full, None, true);
        for name in ["raw-editor", "raw-authentic"] {
            let s = without.iter().find(|s| s.name == name).unwrap();
            assert_eq!(s.skip, Some("no --manifest"), "{name}");
        }
        let with = plan(
            Tier::Full,
            Some(&[("z6".to_owned(), PathBuf::from("/raw/z6.nef"))]),
            true,
        );
        assert!(with.iter().all(|s| s.name != "raw-editor"));
        for name in ["raw-editor-z6", "raw-authentic"] {
            assert!(
                with.iter().find(|s| s.name == name).unwrap().skip.is_none(),
                "{name}"
            );
        }
    }
    #[test]
    fn hardening_is_scheduled_only_in_full() {
        for tier in [Tier::Quick, Tier::Rendered, Tier::Timing] {
            assert!(!names(tier, None, true).contains(&"hardening".to_owned()));
        }
        let full = plan(Tier::Full, None, true);
        let hardening = full.iter().find(|s| s.name == "hardening").unwrap();
        assert_eq!(hardening.args, ["hardening"]);
        assert!(hardening.binary && hardening.output && !hardening.manifest);
        assert_eq!(hardening.skip, None, "hardening needs no --manifest");
    }
    #[test]
    fn raw_authentic_runs_both_ignored_test_binaries_with_the_owner_directory() {
        let sources = [
            ("z6".to_owned(), PathBuf::from("/tmp/raw/nikon_z6.NEF")),
            (
                "x100vi".to_owned(),
                PathBuf::from("/tmp/raw/fujifilm_x100vi.RAF"),
            ),
        ];
        assert_eq!(
            owner_dir(&sources).unwrap(),
            PathBuf::from("/tmp/raw"),
            "the manifest's own sources' shared directory"
        );
        assert!(owner_dir(&[]).is_err(), "no source, no directory to read");
        let full = plan(Tier::Full, Some(&sources), true);
        let authentic = full.iter().find(|s| s.name == "raw-authentic").unwrap();
        assert_eq!(authentic.args, ["raw-authentic"]);
        assert!(authentic.manifest && authentic.output && !authentic.binary);
        assert_eq!(AUTHENTIC.len(), 2);
        assert_eq!(
            authentic_args(&AUTHENTIC[0]),
            [
                "test",
                "--release",
                "--locked",
                "--package",
                "luxforge-raw",
                "--test",
                "real_files",
                "--",
                "--ignored",
                "--nocapture",
                "authentic_owner_modes_preserve_sources_and_develop_float",
                "required_dji_opcodes_are_applied_to_fc3411",
                "malformed_or_unknown_dji_opcode_fails_explicitly",
            ]
        );
        assert_eq!(
            authentic_args(&AUTHENTIC[1]),
            [
                "test",
                "--release",
                "--locked",
                "--package",
                "luxforge-cli",
                "--test",
                "json_cli",
                "--",
                "--ignored",
                "--nocapture",
                "raw::",
            ]
        );
    }
    #[test]
    fn target_verdicts_follow_the_measured_figure() {
        let latency = json!({"rows":[
            stats::row("input_to_presented_frame", "ms", [74.8, 83.4].repeat(15)),
            stats::row("final_input_to_settled_histogram", "ms", [99.7, 250.0].repeat(15)),
            stats::scalar("scratch_peak_bytes", "bytes", Some(14_116_000.0)),
        ]});
        let verdicts: Vec<Value> = TARGETS
            .iter()
            .map(|t| t.verdict((t.source == LATENCY).then_some(&latency), true, None))
            .collect();
        assert_eq!(
            verdicts[0]["verdict"], "miss",
            "83.4 ms is past the 32 ms acceptable bound"
        );
        assert_eq!(verdicts[0]["acceptable_limit"], 32.0);
        assert_eq!(verdicts[0]["measured"], 83.4);
        assert_eq!(
            verdicts[0]["source"],
            "editor-latency/run/latency.json input_to_presented_frame p95"
        );
        for (p95, expected) in [(12.0, "pass"), (20.0, "acceptable"), (32.0, "miss")] {
            let banded =
                json!({"rows":[stats::row("input_to_presented_frame", "ms", [p95 - 1.0, p95])]});
            assert_eq!(
                TARGETS[0].verdict(Some(&banded), true, None)["verdict"],
                expected,
                "{p95} ms"
            );
        }
        assert_eq!(verdicts[0]["samples"], 30);
        assert_eq!(verdicts[1]["verdict"], "miss");
        assert_eq!(verdicts[2]["verdict"], "pass");
        assert!(verdicts[2]["measured"].as_f64().unwrap() < 64.0);
        assert_eq!(verdicts[2]["samples"], 1);
        // The measure file was never written, so its targets are unmeasured, never passes.
        assert_eq!(verdicts[3]["verdict"], "not_measured");
        assert_eq!(
            verdicts[3]["reason"],
            "measure/run/measurements.json was not written"
        );
        // The burst targets read a different file, never written in this test, so they too are
        // unmeasured rather than failed.
        assert_eq!(verdicts[8]["verdict"], "not_measured");
        assert_eq!(
            verdicts[8]["reason"],
            "editor-latency-burst/run/latency.json was not written"
        );
        assert_eq!(verdicts[9]["verdict"], "not_measured");
        // A report that exists but holds no such row, or a row with no samples, is also
        // unmeasured, with the row named.
        for empty in [
            json!({"rows":[]}),
            json!({"rows":[stats::row("input_to_presented_frame", "ms", Vec::new())]}),
        ] {
            let missing = TARGETS[0].verdict(Some(&empty), true, None);
            assert_eq!(missing["verdict"], "not_measured");
            assert_eq!(
                missing["reason"],
                "editor-latency/run/latency.json holds no input_to_presented_frame row"
            );
        }
        // Outside the timing tier the reason is the tier, not a missing file.
        assert_eq!(
            TARGETS[0].verdict(None, false, None)["reason"],
            "timing tier did not run"
        );
    }
    #[test]
    fn measure_targets_read_their_own_rows_and_sample_counts() {
        let mut rows = vec![
            stats::row("24mp.sampled_peak_rss_mib", "MiB", [500.0, 520.0]),
            stats::row("24mp.open_to_raster_ms", "ms", [100.0, 110.0, 120.0]),
            stats::row("60mp.sampled_peak_rss_mib", "MiB", [1100.0]),
            stats::row("empty.launch_to_observed_frame_ms", "ms", [900.0, 1200.0]),
        ];
        rows.extend(
            stats::IdleWindow {
                duration_s: 30.1,
                cpu_percent_one_core: 0.93,
                rss_mib_start: 300.0,
                rss_mib_end: 301.0,
                rss_mib_peak: 302.0,
            }
            .rows(),
        );
        let measure = json!({ "rows": rows });
        let verdict = |index: usize| TARGETS[index].verdict(Some(&measure), true, Some(2.5));
        // Nearest-rank p50 of two samples is the smaller one.
        assert_eq!(verdict(3)["measured"], 500.0);
        assert_eq!(verdict(3)["verdict"], "pass");
        assert_eq!(verdict(3)["samples"], 2);
        assert_eq!(verdict(3)["load_average_1m"], 2.5);
        assert_eq!(verdict(3)["reliability"], "reliable");
        assert_eq!(verdict(4)["verdict"], "miss");
        assert_eq!(verdict(5)["verdict"], "pass");
        assert_eq!(verdict(5)["samples"], 1);
        assert_eq!(verdict(6)["verdict"], "miss");
        assert_eq!(verdict(7)["verdict"], "pass");
        assert_eq!(verdict(7)["samples"], 3);
    }
    #[test]
    fn burst_targets_read_their_own_report_and_the_fps_row_is_a_lower_bound() {
        let report = |fps: f64, staleness: f64| {
            json!({"rows":[
                stats::scalar("presented_fps", "fps", Some(fps)),
                stats::row("staleness_ms", "ms", std::iter::repeat_n(staleness, 300)),
            ]})
        };
        let passing = report(42.0, 41.0);
        let verdict =
            |index: usize, result: &Value| TARGETS[index].verdict(Some(result), true, Some(2.5));
        // 42 fps clears the >= 30 lower bound; a figure below it misses instead of passing, which
        // proves the direction is not silently inverted into an upper bound.
        assert_eq!(verdict(8, &passing)["verdict"], "pass");
        assert_eq!(verdict(8, &passing)["measured"], 42.0);
        assert_eq!(verdict(9, &passing)["verdict"], "pass");
        assert_eq!(verdict(9, &passing)["samples"], 300);
        let failing = report(18.0, 61.0);
        assert_eq!(verdict(8, &failing)["verdict"], "miss");
        assert_eq!(verdict(9, &failing)["verdict"], "miss");
    }
    #[test]
    fn no_two_components_share_an_output_directory() {
        let out = Path::new("/tmp/verify");
        let bin = Path::new("/tmp/luxforge");
        let manifest = PathBuf::from("/tmp/raw.json");
        let sources = [
            ("z6".to_owned(), PathBuf::from("/tmp/z6.nef")),
            ("x100vi".to_owned(), PathBuf::from("/tmp/x100vi.raf")),
        ];
        let specs = plan(Tier::Full, Some(&sources), true);

        let dirs = directories(&specs, out);
        let mut distinct = dirs.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), specs.len(), "{dirs:?}");

        // The same holds of what each component is actually told on its command line: the argument
        // arrays, not just the directory names.
        let mut outputs = Vec::new();
        for (s, dir) in specs.iter().zip(&dirs) {
            let args = arguments(s, dir, bin, Some(&manifest));
            if let Some(index) = args.iter().position(|a| a == "--output") {
                outputs.push(args[index + 1].clone());
            } else {
                assert!(!s.output, "{} takes --output", s.name);
            }
            assert_eq!(
                args.iter().filter(|a| *a == "--binary").count(),
                usize::from(s.binary)
            );
            assert_eq!(
                args.iter().filter(|a| *a == "--manifest").count(),
                usize::from(s.manifest)
            );
        }
        let mut distinct_outputs = outputs.clone();
        distinct_outputs.sort();
        distinct_outputs.dedup();
        assert_eq!(distinct_outputs.len(), outputs.len(), "{outputs:?}");
        // Every rendered scenario is one of them, each under its own directory.
        assert_eq!(
            outputs
                .iter()
                .filter(|o| o.to_string_lossy().contains("/smoke-"))
                .count(),
            smoke::SCENARIOS.iter().filter(|s| s.full()).count()
        );
    }

    #[test]
    fn load_over_the_threshold_marks_rows_and_verdicts_unreliable() {
        let row = stats::row("24mp.open_to_raster_ms", "ms", [120.0, 140.0]);
        let quiet = summary_row("measure/run/measurements.json", &row, Some(5.7));
        assert_eq!(quiet["reliability"], "reliable");
        assert_eq!(quiet["load_threshold"], 8.0);
        let busy = summary_row("measure/run/measurements.json", &row, Some(19.4));
        assert_eq!(busy["reliability"], "unreliable");
        assert_eq!(busy["load_average_1m"], 19.4);
        assert_eq!(busy["load_threshold"], 8.0);

        // The same figure is a pass below the threshold and neither a pass nor a miss above it.
        let latency = json!({"rows":[stats::row(
            "input_to_presented_frame",
            "ms",
            [9.5, 12.4].repeat(15),
        )]});
        let below = TARGETS[0].verdict(Some(&latency), true, Some(5.7));
        assert_eq!(below["verdict"], "pass");
        assert_eq!(below["reason"], Value::Null);
        assert_eq!(below["reliability"], "reliable");
        let above = TARGETS[0].verdict(Some(&latency), true, Some(19.4));
        assert_eq!(above["verdict"], "unreliable");
        assert_eq!(above["reliability"], "unreliable");
        assert_eq!(above["measured"], 12.4);
        assert_eq!(above["samples"], 30);
        assert!(
            above["reason"].as_str().unwrap().contains("19.40")
                && above["reason"].as_str().unwrap().contains("8.00"),
            "{}",
            above["reason"]
        );
        // A miss is withheld the same way.
        let missing = json!({"rows":[stats::row(
            "input_to_presented_frame",
            "ms",
            [180.0, 220.0].repeat(15),
        )]});
        assert_eq!(
            TARGETS[0].verdict(Some(&missing), true, Some(5.7))["verdict"],
            "miss"
        );
        assert_eq!(
            TARGETS[0].verdict(Some(&missing), true, Some(8.01))["verdict"],
            "unreliable"
        );
        // Exactly at the threshold is still a verdict.
        assert_eq!(
            TARGETS[0].verdict(Some(&missing), true, Some(8.0))["verdict"],
            "miss"
        );
        // And the threshold is recorded even where nothing was measured.
        assert_eq!(TARGETS[0].verdict(None, true, None)["load_threshold"], 8.0);
    }
}
