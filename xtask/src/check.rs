//! `cargo xtask check`: the repository and dependency-policy checks, formatting, Clippy and the
//! workspace's tests, with every test binary at once.
//!
//! `cargo test` runs its test binaries one after another, so a workspace run takes the sum of every
//! binary's wall clock while most of the host waits behind one binary's slowest few tests. This
//! builds the test binaries through Cargo once, then runs all of them as child processes at the
//! same time, each in its package's directory as Cargo runs it, and prints one line per binary as
//! it finishes. A failing binary's whole output is printed after the rest.
//!
//! A quick run leaves out every test marked `#[slow]` ([`lines_marked_slow`]), and the doctests, and says
//! how many tests it left out. Ordinary runs exclude native watcher delivery, selected by a separate gate.
use crate::*;
use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom},
    process::Stdio,
    sync::{OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

/// Tests that require real OS watcher delivery, selected by the dedicated native gate.
pub const NATIVE: &str = "native_watch_";

/// Tests whose photo-sized work holds every core of a hosted machine for minutes, one of them for
/// five: the shards leave them to the nightly run, and say so. `check`, and `test` without
/// `--quick`, always run them.
const NIGHTLY: &[&str] = &[
    "api::owner::paged_export_tests::reference_bands_export_and_analyse_a_paged_source_above_128_megapixels",
    "artifacts::derived_source::paged_source::tests::paged_source_512_megapixels_65000_wide_round_trips_in_bounded_memory",
];

/// Outliers from the shards' `LONG` lines. Give them their own round-robin across
/// binaries so an unrelated insertion cannot put several minute-long tests on one runner.
/// These are placement hints only. A renamed or new test follows its ordinary position.
const EXPENSIVE: &[&str] = &[
    "field_patch::every_field_patch_module_passes_the_conformance_suite",
    "lr_align::measure::tests::a_grain_round_of_its_own_renders_measures_as_the_identity",
    "render::bands_output::tests::reference_bands_export_outputs_of_spatial_and_geometry_stacks_are_the_whole_frame_reference_s",
    "auto_tone_fit::tests::auto_tone_fit_accepts_repository_photos_with_standin_exports_and_records_holdout",
    "auto_tone_fit::tests::auto_tone_fit_recovers_perturbed_picture_targets_from_synthetic_exports",
    "app::panorama_merge_tests::panorama_merge_paged_result_opens_in_develop_and_select_returns",
    "preview_error::corpus::tests::preview_error_corpus_command_is_incomplete_not_a_pass_when_a_source_is_unresolved",
    "grain::the_reduced_stage_matches_the_reduced_full_resolution_grain_at_eight",
    "api::owner::paged_export_tests::reference_bands_export_a_paged_photograph_with_every_setting_through_the_owner",
    "merge::panorama::panorama_stitch::panorama_stitch_layouts_mappings_and_crops_match_the_reference",
    "panorama_merge_smoke::tests::the_generated_rows_preview_as_panoramas",
    "lr_align::measure::tests::a_photograph_round_of_its_own_renders_measures_without_residual",
];

/// One of `count` machines sharing the build. Every name has one position and therefore
/// exactly one owner, including on the single machine that runs the macOS suite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shard {
    index: usize,
    count: usize,
    /// Whether the [`NIGHTLY`] tests run too.
    nightly: bool,
}

impl Shard {
    const WHOLE: Self = Self {
        index: 0,
        count: 1,
        nightly: true,
    };

    /// `I/N`, with I from 1 to N.
    pub fn parse(text: &str, nightly: bool) -> Result<Self> {
        let parsed = text
            .split_once('/')
            .and_then(|(index, count)| Some((index.parse().ok()?, count.parse().ok()?)))
            .filter(|(index, count): &(usize, usize)| (1..=*count).contains(index))
            .ok_or_else(|| format!("A shard is I/N with I from 1 to N, not {text}"))?;
        Ok(Self {
            index: parsed.0 - 1,
            count: parsed.1,
            nightly,
        })
    }

    fn takes(self, name: &str, position: usize) -> bool {
        let slot = EXPENSIVE
            .iter()
            .position(|&test| test == name)
            .or_else(|| NIGHTLY.iter().position(|&test| test == name))
            .unwrap_or(position);
        slot % self.count == self.index
    }
}

#[derive(Clone, Copy)]
enum Selection {
    Ordinary { quick: bool },
    NativeWatchers,
}

#[derive(Default)]
struct Selected {
    names: Vec<String>,
    excluded: Vec<String>,
    slow_left_out: usize,
    native_left_out: usize,
}

impl Selected {
    fn add(&mut self, name: &str, slow: bool, selection: Selection) {
        let native = name.rsplit("::").next().unwrap_or(name).starts_with(NATIVE);
        match selection {
            Selection::NativeWatchers if !native => {}
            Selection::Ordinary { .. } if native => {
                self.native_left_out += 1;
                self.excluded.push(name.to_owned());
            }
            Selection::Ordinary { quick: true } if slow => {
                self.slow_left_out += 1;
                self.excluded.push(name.to_owned());
            }
            _ => self.names.push(name.to_owned()),
        }
    }
}

struct Binary {
    /// `package kind target`, as the line for this binary reads.
    label: String,
    executable: PathBuf,
    /// The package directory, which Cargo runs a test binary in.
    dir: PathBuf,
}

struct Outcome {
    label: String,
    elapsed: Duration,
    passed: bool,
    /// The `test result:` line's counts, or the reason there is none.
    counts: String,
    slow_left_out: usize,
    native_left_out: usize,
    nightly_left_out: usize,
    selected: usize,
    output: String,
}

/// Where a build for other machines lists its test binaries, and the files those machines need,
/// under the workspace root.
const PREBUILT: &str = "target/test-binaries.json";
const PREBUILT_FILES: &str = "target/test-files.txt";

/// Builds every test binary and lists them for [`prebuilt`] on another machine with the same
/// checkout at the same path: the binaries for it to run, and every file it needs, one path a line.
pub fn build_for_shards(root: &Path) -> Result {
    let within = |path: &Path| -> Result<String> {
        Ok(path
            .strip_prefix(root)
            .map_err(|_| format!("{} is outside the workspace", path.display()))?
            .to_str()
            .ok_or("A test binary's path is not UTF-8")?
            .to_owned())
    };
    let mut listed = Vec::new();
    let mut files = vec![PREBUILT.to_owned()];
    for binary in build(root)? {
        let executable = within(&binary.executable)?;
        listed.push(json!({
            "label": binary.label,
            "executable": executable,
            "dir": within(&binary.dir)?,
        }));
        files.push(executable);
    }
    // The packages' own executables, which integration tests start.
    for entry in fs::read_dir(root.join("target/debug"))? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file()
            && (path.extension().is_none() || path.extension().is_some_and(|e| e == "exe"))
            && !entry.file_name().to_string_lossy().starts_with('.')
        {
            files.push(within(&path)?);
        }
    }
    fs::write(root.join(PREBUILT), serde_json::to_vec_pretty(&listed)?)?;
    fs::write(root.join(PREBUILT_FILES), files.join("\n") + "\n")?;
    println!("{} test binaries listed in {PREBUILT}", listed.len());
    Ok(())
}

/// The ordinary tests that fall to `shard`, from the binaries [`build_for_shards`] listed. The
/// doctests need the build itself, so the machine that built runs them.
pub fn prebuilt(root: &Path, shard: Shard) -> Result {
    let listed: Vec<Value> = serde_json::from_slice(&fs::read(root.join(PREBUILT))?)?;
    let binaries = listed
        .iter()
        .map(|binary| {
            let text = |key: &str| {
                binary[key]
                    .as_str()
                    .ok_or_else(|| format!("{PREBUILT} lists a binary without its {key}"))
            };
            Ok(Binary {
                label: text("label")?.to_owned(),
                executable: root.join(text("executable")?),
                dir: root.join(text("dir")?),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    ensure(!binaries.is_empty(), "No test binary is listed")?;
    // `CARGO_TARGET_TMPDIR`, which Cargo makes when it builds integration tests.
    fs::create_dir_all(root.join("target/tmp"))?;
    run_selected(root, &binaries, Selection::Ordinary { quick: false }, shard)
}

/// Every test binary of the workspace, built once. Compiler diagnostics go to the terminal.
fn build(root: &Path) -> Result<Vec<Binary>> {
    let out = cargo_command()
        .current_dir(root)
        .args([
            "test",
            "--locked",
            "--workspace",
            "--no-run",
            "--message-format=json-render-diagnostics",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()?;
    ensure(out.status.success(), "Building the tests failed")?;
    let mut binaries = Vec::new();
    for line in String::from_utf8(out.stdout)?.lines() {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let (Some(executable), Some(manifest)) = (
            message["executable"].as_str(),
            message["manifest_path"].as_str(),
        ) else {
            continue;
        };
        if message["reason"] != "compiler-artifact" || message["profile"]["test"] != true {
            continue;
        }
        let dir = Path::new(manifest)
            .parent()
            .ok_or("A manifest path without a directory")?
            .to_path_buf();
        let package = dir.file_name().unwrap_or_default().to_string_lossy();
        let kind = message["target"]["kind"][0].as_str().unwrap_or("test");
        let target = message["target"]["name"].as_str().unwrap_or_default();
        binaries.push(Binary {
            label: format!("{package} {kind} {target}"),
            executable: executable.into(),
            dir,
        });
    }
    binaries.sort_by(|a, b| a.label.cmp(&b.label));
    binaries.dedup_by(|a, b| a.executable == b.executable);
    ensure(!binaries.is_empty(), "Cargo built no test binary")?;
    Ok(binaries)
}

/// Read each listing once. Quick requests libtest's JSON for source locations, so check the
/// pinned format's final count before trusting the selection. The other runs use terse names.
fn select(root: &Path, listing: &str, selection: Selection) -> Result<Selected> {
    let mut selected = Selected::default();
    if !matches!(selection, Selection::Ordinary { quick: true }) {
        for name in listing
            .lines()
            .filter_map(|line| line.strip_suffix(": test"))
        {
            selected.add(name, false, selection);
        }
        return Ok(selected);
    }
    let mut sources = BTreeMap::new();
    let mut expected = None;
    for line in listing.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            // Shared stderr can include loader warnings.
            continue;
        };
        if event["type"] == "suite" && event["event"] == "completed" {
            expected = event["tests"].as_u64();
        }
        if event["type"] != "test" || event["event"] != "discovered" {
            continue;
        }
        let (Some(name), Some(path), Some(at)) = (
            event["name"].as_str(),
            event["source_path"].as_str(),
            event["start_line"].as_u64(),
        ) else {
            return Err(format!("A listed test without its name, source or line: {line}").into());
        };
        if !sources.contains_key(path) {
            let text = fs::read_to_string(root.join(path))
                .map_err(|e| format!("Reading {path} for its tests' marks: {e}"))?;
            sources.insert(path.to_owned(), lines_marked_slow(&text));
        }
        let slow = usize::try_from(at)
            .ok()
            .and_then(|line| line.checked_sub(1))
            .and_then(|index| sources[path].get(index))
            .ok_or_else(|| format!("No source line {path}:{at} for {name}"))?;
        selected.add(name, *slow, selection);
    }
    let found = selected.names.len() + selected.excluded.len();
    ensure(
        expected == Some(found as u64),
        format!("Incomplete test listing: found {found}, expected {expected:?}"),
    )?;
    Ok(selected)
}

/// For each source line, was `#[slow]` among its preceding attributes? A compact flag per
/// line avoids copying every line and rescanning the same files for individual test names.
fn lines_marked_slow(source: &str) -> Vec<bool> {
    let mut slow = false;
    source
        .lines()
        .map(str::trim)
        .map(|line| {
            let marked = slow;
            if !line.starts_with("//") {
                if line.is_empty() || line.ends_with(['}', ';', '{']) {
                    slow = false;
                } else if line == "#[slow]" || (line.starts_with("#[") && line.ends_with("::slow]"))
                {
                    slow = true;
                }
            }
            marked
        })
        .collect()
}

fn command(binary: &Binary) -> Command {
    let mut command = Command::new(&binary.executable);
    command
        .current_dir(&binary.dir)
        .env("CARGO_MANIFEST_DIR", &binary.dir)
        .stdin(Stdio::null());
    command
}

/// How many tests each binary runs at once, unless `RUST_TEST_THREADS` says: half the host's
/// cores, rounded up. Every binary runs at the same time, and libtest's default of one thread per
/// core gives the largest two alone more threads than the host has cores; contended, they spent as
/// long in the kernel as in their own code. With half, the whole run took about a quarter less
/// time. Rounded down, a three-core host such as the hosted macOS runner ran each binary's tests
/// one at a time, and the whole run took a third longer than with two.
fn test_threads() -> Option<usize> {
    std::env::var_os("RUST_TEST_THREADS")
        .is_none()
        .then(|| thread::available_parallelism().map_or(1, |cores| cores.get().div_ceil(2)))
}

/// Runs `command` to its end with its stdout and stderr in one anonymous file, and reads it back.
/// A file rather than a pipe: macOS has no `pipe2`, so a pipe made for one child is inheritable
/// until it is marked close-on-exec, and a child another thread spawns in that moment holds its
/// write end open, so this child's output would not end until that one's did.
fn captured(mut command: Command) -> std::io::Result<(std::process::ExitStatus, String)> {
    let mut file = tempfile::tempfile()?;
    let status = command
        .stdout(file.try_clone()?)
        .stderr(file.try_clone()?)
        .status()?;
    let mut text = String::new();
    file.seek(SeekFrom::Start(0))?;
    file.read_to_string(&mut text)?;
    Ok((status, text))
}

/// List and select one binary's tests, then run only that exact selection.
fn run_one(root: &Path, binary: &Binary, selection: Selection, shard: Shard) -> Option<Outcome> {
    let started = Instant::now();
    let mut outcome = Outcome {
        label: binary.label.clone(),
        elapsed: Duration::ZERO,
        passed: false,
        counts: String::new(),
        slow_left_out: 0,
        native_left_out: 0,
        nightly_left_out: 0,
        selected: 0,
        output: String::new(),
    };
    let mut list = command(binary);
    let quick = matches!(selection, Selection::Ordinary { quick: true });
    if quick {
        list.args(["--list", "--format", "json", "-Z", "unstable-options"])
            .env("RUSTC_BOOTSTRAP", "1");
    } else {
        list.args(["--list", "--format", "terse"]);
    }
    let listed = match captured(list) {
        Ok((status, listed)) if status.success() => listed,
        Ok((_, listed)) => {
            outcome.counts = "could not list its tests".into();
            outcome.output = listed;
            return Some(outcome);
        }
        Err(e) => {
            outcome.counts = format!("could not start: {e}");
            return Some(outcome);
        }
    };
    let mut selected = match select(root, &listed, selection) {
        Ok(selected) => selected,
        Err(error) => {
            outcome.counts = error.to_string();
            return Some(outcome);
        }
    };
    if shard != Shard::WHOLE {
        if !shard.nightly {
            let before = selected.names.len();
            selected
                .names
                .retain(|name| !NIGHTLY.contains(&name.as_str()));
            outcome.nightly_left_out = before - selected.names.len();
        }
        let mut position = 0..;
        selected
            .names
            .retain(|name| position.next().is_some_and(|at| shard.takes(name, at)));
    }
    outcome.slow_left_out = selected.slow_left_out;
    outcome.native_left_out = selected.native_left_out;
    outcome.selected = selected.names.len();
    // Keep exclusion counts visible even for a binary with no ordinary tests left.
    if selected.names.is_empty() {
        if matches!(selection, Selection::NativeWatchers) {
            return None;
        }
        outcome.passed = true;
        outcome.counts = "no ordinary tests selected".into();
        return Some(outcome);
    }
    let mut args = vec!["--exact".to_owned()];
    match selection {
        Selection::NativeWatchers => args.extend(selected.names),
        Selection::Ordinary { .. } if shard != Shard::WHOLE => args.extend(selected.names),
        Selection::Ordinary { .. } => {
            for name in selected.excluded {
                args.push("--skip".into());
                args.push(name);
            }
        }
    }
    if let Some(threads) = test_threads() {
        args.push(format!("--test-threads={threads}"));
    }
    let mut run = command(binary);
    run.args(&args);
    if shard != Shard::WHOLE {
        // Each test's own time, unstable in libtest, so the longest can be named.
        run.args(["-Z", "unstable-options", "--report-time"])
            .env("RUSTC_BOOTSTRAP", "1");
    }
    match captured(run) {
        Ok((status, output)) => {
            outcome.passed = status.success();
            outcome.counts = output
                .lines()
                .find_map(|line| line.strip_prefix("test result: "))
                .map(|result| {
                    result
                        .split(';')
                        .map(str::trim)
                        .filter(|part| {
                            !part.starts_with("0 ")
                                && !part.starts_with("finished")
                                && !part.ends_with("filtered out")
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_else(|| format!("no test result, {status}"));
            if outcome.passed && matches!(selection, Selection::NativeWatchers) {
                let passed = output.lines().find_map(|line| {
                    line.strip_prefix("test result: ok. ")?
                        .split_once(" passed;")?
                        .0
                        .parse::<usize>()
                        .ok()
                });
                if passed != Some(outcome.selected) {
                    outcome.passed = false;
                    outcome
                        .counts
                        .push_str("; native gate did not execute every selected test");
                }
            }
            outcome.output = output;
        }
        Err(e) => outcome.counts = format!("could not start: {e}"),
    }
    outcome.elapsed = started.elapsed();
    Some(outcome)
}

/// A test's name and seconds, from the line `--report-time` prints for it:
/// `test NAME ... ok <1.234s>`.
fn test_time(line: &str) -> Option<(&str, f64)> {
    let (name, result) = line.strip_prefix("test ")?.split_once(" ... ")?;
    let seconds = result.rsplit_once('<')?.1.strip_suffix("s>")?;
    Some((name, seconds.parse().ok()?))
}

/// Ordinary tests run concurrently; the native gate runs its selected binaries one at a time.
fn run_selected(root: &Path, binaries: &[Binary], selection: Selection, shard: Shard) -> Result {
    let started = Instant::now();
    let print = |o: &Outcome| {
        println!(
            "{} {:>5.1} s  {} ({}{}{})",
            if o.passed && o.selected == 0 {
                "SKIP"
            } else if o.passed {
                "PASS"
            } else {
                "FAIL"
            },
            o.elapsed.as_secs_f64(),
            o.label,
            o.counts,
            if o.slow_left_out > 0 {
                format!(", {} slow left out", o.slow_left_out)
            } else {
                String::new()
            },
            if o.native_left_out > 0 {
                format!(", {} native left out", o.native_left_out)
            } else {
                String::new()
            }
        );
    };
    let outcomes = if matches!(selection, Selection::NativeWatchers) {
        binaries
            .iter()
            .filter_map(|binary| run_one(root, binary, selection, shard))
            .inspect(&print)
            .collect::<Vec<_>>()
    } else {
        let (sender, receiver) = mpsc::channel();
        thread::scope(|scope| {
            for binary in binaries {
                let sender = sender.clone();
                scope.spawn(move || {
                    // The receiver outlives every binary's thread.
                    let _ = sender.send(run_one(root, binary, selection, shard));
                });
            }
            drop(sender);
            receiver
                .into_iter()
                .flatten()
                .inspect(&print)
                .collect::<Vec<_>>()
        })
    };
    let failed: Vec<&Outcome> = outcomes.iter().filter(|o| !o.passed).collect();
    for o in &failed {
        println!("\n==== {} ====\n{}", o.label, o.output);
    }
    // What bounds a shard: its longest tests, which one machine cannot split.
    let mut longest: Vec<(f64, &str, &str)> = outcomes
        .iter()
        .flat_map(|o| {
            o.output
                .lines()
                .filter_map(test_time)
                .map(|(name, seconds)| (seconds, o.label.as_str(), name))
        })
        .filter(|(seconds, ..)| *seconds >= 5.0)
        .collect();
    longest.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (seconds, label, name) in longest.iter().take(25) {
        println!("LONG {seconds:>5.1} s  {label} {name}");
    }
    let slow: usize = outcomes.iter().map(|o| o.slow_left_out).sum();
    let native: usize = outcomes.iter().map(|o| o.native_left_out).sum();
    let nightly: usize = outcomes.iter().map(|o| o.nightly_left_out).sum();
    let selected: usize = outcomes.iter().map(|o| o.selected).sum();
    println!(
        "{} test binaries in {:.1} s; {selected} selected, {slow} slow and {native} native left out{}{}",
        outcomes.len(),
        started.elapsed().as_secs_f64(),
        if nightly > 0 {
            format!("; {nightly} left to the nightly run")
        } else {
            String::new()
        },
        if matches!(selection, Selection::Ordinary { quick: true }) {
            "; doctests left out"
        } else {
            ""
        }
    );
    ensure(
        failed.is_empty(),
        format!(
            "Tests failed in {}",
            failed
                .iter()
                .map(|o| o.label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )?;
    if matches!(selection, Selection::NativeWatchers) {
        ensure(
            selected > 0,
            "No native watcher tests available on this platform; native qualification did not run",
        )?;
    }
    Ok(())
}

/// Ordinary correctness tests, excluding native delivery; the non-quick run includes doctests.
pub fn tests(root: &Path, quick: bool) -> Result {
    ordinary(root, &build(root)?, quick)
}

/// The ordinary tests of `binaries` and, outside a quick run, the doctests beside them. Rustdoc
/// reads every library to find its doctests, minutes of work on a small host, which the cores the
/// test binaries leave idle while the largest of them finish can do meanwhile.
fn ordinary(root: &Path, binaries: &[Binary], quick: bool) -> Result {
    let text = |result: Result| result.map_err(|e| e.to_string());
    let (tests, doc) = thread::scope(|scope| {
        let doc = (!quick).then(|| scope.spawn(|| text(doctests(root))));
        let tests = text(run_selected(
            root,
            binaries,
            Selection::Ordinary { quick },
            Shard::WHOLE,
        ));
        (
            tests,
            doc.map(|handle| handle.join().unwrap_or(Err("panicked".into()))),
        )
    });
    let failures: Vec<String> = [Some(tests), doc]
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::err)
        .collect();
    ensure(failures.is_empty(), failures.join("\n"))
}

/// The workspace's doctests through Cargo, as one line like a test binary's, and their whole
/// output when they fail.
pub fn doctests(root: &Path) -> Result {
    let started = Instant::now();
    let mut command = cargo_command();
    command
        .current_dir(root)
        .args(["test", "--locked", "--workspace", "--doc"])
        .stdin(Stdio::null());
    let (status, output) = captured(command)?;
    println!(
        "{} {:>5.1} s  doctests",
        if status.success() { "PASS" } else { "FAIL" },
        started.elapsed().as_secs_f64()
    );
    ensure(status.success(), format!("Doctests failed:\n{output}"))
}

/// The required real-platform watcher gate. A successful ordinary run never implies this passed.
pub fn native_watchers(root: &Path) -> Result {
    run_selected(root, &build(root)?, Selection::NativeWatchers, Shard::WHOLE)
}

/// Whether every workspace package is formatted, each package's `cargo fmt --check` at once:
/// one `cargo fmt --all` formats every target in one single-threaded `rustfmt`, several times
/// slower than its largest package alone. The packages and files are the same.
fn formatted(root: &Path) -> Result {
    let metadata: Value = serde_json::from_slice(
        &cargo_command()
            .current_dir(root)
            .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
            .stderr(Stdio::inherit())
            .output()?
            .stdout,
    )?;
    let packages: Vec<String> = metadata["packages"]
        .as_array()
        .ok_or("Cargo metadata lists no packages")?
        .iter()
        .filter_map(|package| package["name"].as_str().map(str::to_owned))
        .collect();
    let outputs = thread::scope(|scope| {
        let handles: Vec<_> = packages
            .iter()
            .map(|package| {
                scope.spawn(move || {
                    cargo_command()
                        .current_dir(root)
                        .args(["fmt", "--package", package, "--", "--check"])
                        .stdin(Stdio::null())
                        .output()
                        .map_err(|error| format!("cargo fmt for {package}: {error}"))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or_else(|_| Err("panicked".into())))
            .collect::<Vec<_>>()
    });
    let mut differs = String::new();
    for output in outputs {
        let output = output?;
        if !output.status.success() {
            differs.push_str(&String::from_utf8_lossy(&output.stdout));
            differs.push_str(&String::from_utf8_lossy(&output.stderr));
        }
    }
    ensure(
        differs.is_empty(),
        format!("Formatting differs:\n{differs}"),
    )
}

/// The repository and dependency-policy checks, formatting, Clippy and the tests. The first two
/// build nothing and take a second or two, so they run beside Clippy and the test build. A
/// failure among them that has already come when the tests are built ends the check before they
/// run; otherwise they are waited for after the tests. `quick` leaves the slow tests and the
/// doctests out ([`tests`]); without `lint`, Clippy is left out, for a caller that runs it
/// elsewhere.
pub fn check(root: &Path, quick: bool, lint: bool) -> Result {
    let text = |result: Result| result.map_err(|e| e.to_string());
    let repository = OnceLock::new();
    let formatting = OnceLock::new();
    let failures = thread::scope(|scope| {
        scope.spawn(|| {
            repository.set(text(
                repository::check(root).and_then(|()| policy::checked(root).map(drop)),
            ))
        });
        scope.spawn(|| formatting.set(text(formatted(root))));
        let mut failures = Vec::new();
        let linted = if lint {
            cargo(root, "lint", false)
        } else {
            Ok(())
        };
        match linted.and_then(|()| build(root)).map_err(|e| e.to_string()) {
            Err(error) => failures.push(error),
            Ok(_)
                if [&repository, &formatting]
                    .iter()
                    .any(|gate| gate.get().is_some_and(std::result::Result::is_err)) =>
            {
                failures.push("The tests did not run.".into());
            }
            Ok(binaries) => failures.extend(text(ordinary(root, &binaries, quick)).err()),
        }
        failures
    });
    let gates = [repository, formatting]
        .into_iter()
        .filter_map(|gate| gate.into_inner().unwrap_or(Err("panicked".into())).err());
    let failures: Vec<String> = gates.chain(failures).collect();
    ensure(failures.is_empty(), failures.join("\n"))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_is_slow_when_its_own_attributes_hold_the_mark() {
        let marked = |source: &str| {
            *lines_marked_slow(&format!("{source}\nfn test() {{}}"))
                .last()
                .unwrap()
        };
        assert!(marked("#[test]\n#[slow]"));
        assert!(marked(
            "#[test]\n#[luxforge_test_macros::slow]\n#[cfg(unix)]"
        ));
        assert!(marked(
            "}\n\n/// Every code { round } trips.\n#[test]\n// A note.\n#[slow]"
        ));
        assert!(!marked("#[test]\n#[slow]\nfn other() {}\n#[test]"));
        assert!(!marked("#[slow]\n\n#[test]"));
        assert!(!marked("#[test]\n#[slow_tests]\n#[ignore = \"slow\"]"));
    }

    #[test]
    fn the_listing_names_each_marked_test_and_refuses_one_without_its_source() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("src")).unwrap();
        fs::write(
            root.path().join("src/lib.rs"),
            "#[test]\n#[slow]\nfn sweep() {}\n\n#[test]\nfn quick() {}\n",
        )
        .unwrap();
        let event = |name: &str, line: u32| {
            format!(
                "{{ \"type\": \"test\", \"event\": \"discovered\", \"name\": \"{name}\", \
                 \"source_path\": \"src/lib.rs\", \"start_line\": {line} }}"
            )
        };
        let listing = format!(
            "{}\n{}\n{{\"type\":\"suite\",\"event\":\"completed\",\"tests\":2}}",
            event("tests::sweep", 3),
            event("tests::quick", 6)
        );
        let read =
            |listing: &str| select(root.path(), listing, Selection::Ordinary { quick: true });
        let selected = read(&listing).unwrap();
        assert_eq!(selected.excluded, ["tests::sweep"]);
        assert_eq!(selected.names, ["tests::quick"]);
        let bare = r#"{ "type": "test", "event": "discovered", "name": "tests::quick" }"#;
        assert!(read(bare).is_err());
        assert!(read("tests::quick: test").is_err());
        assert!(
            read(&listing.replace(&event("tests::sweep", 3), &event("tests::sweep", 999))).is_err()
        );
        assert!(read(&listing.replace(&event("tests::sweep", 3), "broken")).is_err());
        assert!(read(&event("tests::quick", 6)).is_err());
    }

    #[test]
    fn ordinary_and_native_selection_are_disjoint_and_use_the_tests_own_name() {
        let listed = |selection| {
            let mut selected = Selected::default();
            for name in [
                "module::fast",
                "module::heavy",
                "module::native_watch_delivery",
                "native_watch_module::ordinary",
                "module::native_renderer",
            ] {
                selected.add(name, name == "module::heavy", selection);
            }
            selected
        };
        let quick = listed(Selection::Ordinary { quick: true });
        assert_eq!(
            quick.names,
            [
                "module::fast",
                "native_watch_module::ordinary",
                "module::native_renderer"
            ]
        );
        assert_eq!((quick.slow_left_out, quick.native_left_out), (1, 1));
        let ordinary = listed(Selection::Ordinary { quick: false });
        assert_eq!(
            ordinary.names,
            [
                "module::fast",
                "module::heavy",
                "native_watch_module::ordinary",
                "module::native_renderer"
            ]
        );
        let native = listed(Selection::NativeWatchers);
        assert_eq!(native.names, ["module::native_watch_delivery"]);
        assert!(
            ordinary
                .names
                .iter()
                .all(|name| !native.names.contains(name))
        );
    }

    #[test]
    fn shards_run_every_test_between_them_exactly_once() {
        for count in [1, 2, 3, 4, 7] {
            let shards: Vec<_> = (1..=count)
                .map(|index| Shard::parse(&format!("{index}/{count}"), true).unwrap())
                .collect();
            for (position, &name) in EXPENSIVE
                .iter()
                .chain(NIGHTLY)
                .chain(&["first", "new"])
                .enumerate()
            {
                assert_eq!(shards.iter().filter(|s| s.takes(name, position)).count(), 1);
                assert!(Shard::WHOLE.takes(name, position));
            }
        }
        for (index, &name) in EXPENSIVE.iter().enumerate() {
            let shard = Shard::parse(&format!("{}/4", index % 4 + 1), false).unwrap();
            assert!(shard.takes(name, 0) && shard.takes(name, 17));
        }
        let first = Shard::parse("1/4", false).unwrap();
        assert!(first.takes("new", 4) && !first.takes("new", 3));
        for refused in ["0/4", "5/4", "1", "a/b", "1/0", ""] {
            assert!(Shard::parse(refused, false).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_reported_time_is_read_with_its_test() {
        assert_eq!(
            test_time("test a::b ... ok <12.345s>"),
            Some(("a::b", 12.345))
        );
        for other in ["test a::b ... ok", "test result: ok. 1 passed", "a <1s>"] {
            assert_eq!(test_time(other), None, "{other}");
        }
    }

    #[test]
    fn an_empty_native_gate_fails_instead_of_claiming_qualification() {
        assert!(
            run_selected(Path::new("."), &[], Selection::NativeWatchers, Shard::WHOLE)
                .unwrap_err()
                .to_string()
                .contains("No native watcher tests")
        );
    }

    #[cfg(unix)]
    #[test]
    #[luxforge_test_macros::slow]
    fn the_runner_routes_exact_tests_and_rejects_ignored_native_tests() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("test-fixture");
        let write = |result: &str| {
            fs::write(&executable, format!(r#"#!/bin/sh
if [ "$1" = --list ]; then
    if [ "$3" = json ]; then
        printf '%s\n' '{{ "type": "test", "event": "discovered", "name": "module::fast", "source_path": "fixture.rs", "start_line": 2 }}' \
            '{{ "type": "test", "event": "discovered", "name": "module::heavy", "source_path": "fixture.rs", "start_line": 5 }}' \
            '{{ "type": "test", "event": "discovered", "name": "module::native_watch_delivery", "source_path": "fixture.rs", "start_line": 8 }}' \
            '{{ "type": "test", "event": "discovered", "name": "native_watch_module::ordinary", "source_path": "fixture.rs", "start_line": 10 }}' \
            '{{ "type": "suite", "event": "completed", "tests": 4 }}'
    else
        printf '%s\n' 'module::fast: test' 'module::heavy: test' 'module::native_watch_delivery: test' 'native_watch_module::ordinary: test'
    fi
    exit 0
fi
printf '%s\n' "$@" > "$0.trace"
printf '%s\n' '{result}'
"#)).unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        };
        fs::write(dir.path().join("fixture.rs"), "#[test]\nfn fast() {}\n#[test]\n#[slow]\nfn heavy() {}\n#[test]\n#[slow]\nfn delivery() {}\n#[test]\nfn ordinary() {}\n").unwrap();
        let threads = test_threads()
            .map(|n| format!("--test-threads={n}\n"))
            .unwrap_or_default();
        let binary = Binary {
            label: "fixture".into(),
            executable: executable.clone(),
            dir: dir.path().to_path_buf(),
        };
        write("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
        assert!(
            run_one(dir.path(), &binary, Selection::NativeWatchers, Shard::WHOLE)
                .unwrap()
                .passed
        );
        assert_eq!(
            fs::read_to_string(executable.with_extension("trace")).unwrap(),
            format!("--exact\nmodule::native_watch_delivery\n{threads}")
        );
        assert!(
            run_one(
                dir.path(),
                &binary,
                Selection::Ordinary { quick: true },
                Shard::WHOLE
            )
            .unwrap()
            .passed
        );
        assert_eq!(
            fs::read_to_string(executable.with_extension("trace")).unwrap(),
            format!(
                "--exact\n--skip\nmodule::heavy\n--skip\nmodule::native_watch_delivery\n{threads}"
            )
        );
        write("test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out");
        assert!(
            !run_one(dir.path(), &binary, Selection::NativeWatchers, Shard::WHOLE)
                .unwrap()
                .passed
        );
    }
}
