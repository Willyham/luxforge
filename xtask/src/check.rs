//! `cargo xtask check`: the repository and dependency-policy checks, formatting, Clippy and the
//! workspace's tests, with every test binary at once.
//!
//! `cargo test` runs its test binaries one after another, so a workspace run takes the sum of every
//! binary's wall clock while most of the host waits behind one binary's slowest few tests. This
//! builds the test binaries through Cargo once, then runs all of them as child processes at the
//! same time, each in its package's directory as Cargo runs it, and prints one line per binary as
//! it finishes. A failing binary's whole output is printed after the rest.
//!
//! A quick run leaves out every test marked `#[slow]` ([`marked_slow_tests`]), and the doctests, and says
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

/// One of `count` machines that run the ordinary tests of one build between them: every `count`th
/// test of each binary, starting at `index`. Neighbouring tests, which tend to cost alike, spread
/// over all of them, and together the shards run every selected test exactly once.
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

    fn takes(self, position: usize) -> bool {
        position % self.count == self.index
    }
}

#[derive(Clone, Copy)]
enum Selection {
    Ordinary { quick: bool },
    NativeWatchers,
}

struct Selected {
    names: Vec<String>,
    excluded: Vec<String>,
    slow_left_out: usize,
    native_left_out: usize,
}

fn select(listed: &str, slow: &[String], selection: Selection) -> Selected {
    let mut selected = Selected {
        names: Vec::new(),
        excluded: Vec::new(),
        slow_left_out: 0,
        native_left_out: 0,
    };
    for name in listed
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
    {
        let native = name.rsplit("::").next().unwrap_or(name).starts_with(NATIVE);
        match selection {
            Selection::NativeWatchers if !native => continue,
            Selection::Ordinary { .. } if native => {
                selected.native_left_out += 1;
                selected.excluded.push(name.to_owned());
                continue;
            }
            Selection::Ordinary { quick: true } if slow.iter().any(|marked| marked == name) => {
                selected.slow_left_out += 1;
                selected.excluded.push(name.to_owned());
                continue;
            }
            _ => selected.names.push(name.to_owned()),
        }
    }
    selected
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

/// The tests of a binary's JSON listing (`--list --format json`) marked `#[slow]`, by name. The
/// listing gives each test's source file, relative to `root`, and the line of its name; the mark
/// is one of the attribute lines above that line. libtest's JSON is unstable, so the listing is
/// asked for with `RUSTC_BOOTSTRAP`; the toolchain is pinned, and a listing this cannot read
/// fails the run rather than letting it leave nothing out.
fn marked_slow_tests(root: &Path, listing: &str) -> Result<Vec<String>> {
    let mut sources: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut slow = Vec::new();
    let mut read = false;
    for line in listing.lines() {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        read = true;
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
            sources.insert(path.into(), text.lines().map(str::to_owned).collect());
        }
        let lines = &sources[path];
        let at = usize::try_from(at).unwrap_or(usize::MAX);
        if marked_slow(&lines[..at.saturating_sub(1).min(lines.len())]) {
            slow.push(name.to_owned());
        }
    }
    ensure(read, "A test listing that is not libtest's JSON")?;
    Ok(slow)
}

/// Whether the attributes that end `above`, the lines before a test's name, hold `#[slow]`. They
/// are read upwards to the end of the item before, past comments.
fn marked_slow(above: &[String]) -> bool {
    for line in above.iter().rev().map(|line| line.trim()) {
        if line.starts_with("//") {
            continue;
        }
        if line.is_empty() || line.ends_with(['}', ';', '{']) {
            return false;
        }
        if line == "#[slow]" || (line.starts_with("#[") && line.ends_with("::slow]")) {
            return true;
        }
    }
    false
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
    let (listed, slow) = if quick {
        let slow = match marked_slow_tests(root, &listed) {
            Ok(slow) => slow,
            Err(e) => {
                outcome.counts = e.to_string();
                return Some(outcome);
            }
        };
        let names = listed
            .lines()
            .filter_map(|line| {
                let event: Value = serde_json::from_str(line).ok()?;
                (event["type"] == "test" && event["event"] == "discovered")
                    .then(|| event["name"].as_str().map(|name| format!("{name}: test")))?
            })
            .collect::<Vec<_>>()
            .join("\n");
        (names, slow)
    } else {
        (listed, Vec::new())
    };
    let mut selected = select(&listed, &slow, selection);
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
            .retain(|_| position.next().is_some_and(|at| shard.takes(at)));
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

    fn above(source: &str) -> Vec<String> {
        source.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_test_is_slow_when_its_own_attributes_hold_the_mark() {
        assert!(marked_slow(&above("#[test]\n#[slow]")));
        assert!(marked_slow(&above(
            "#[test]\n#[luxforge_test_macros::slow]\n#[cfg(unix)]"
        )));
        assert!(marked_slow(&above(
            "}\n\n/// Every code { round } trips.\n#[test]\n// A note.\n#[slow]"
        )));
        assert!(!marked_slow(&above(
            "#[test]\n#[slow]\nfn other() {}\n#[test]"
        )));
        assert!(!marked_slow(&above("#[slow]\n\n#[test]")));
        assert!(!marked_slow(&above(
            "#[test]\n#[slow_tests]\n#[ignore = \"slow\"]"
        )));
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
            "{{ \"type\": \"suite\", \"event\": \"discovery\" }}\n{}\n{}",
            event("tests::sweep", 3),
            event("tests::quick", 6)
        );
        assert_eq!(
            marked_slow_tests(root.path(), &listing).unwrap(),
            ["tests::sweep"]
        );
        let bare = r#"{ "type": "test", "event": "discovered", "name": "tests::quick" }"#;
        assert!(marked_slow_tests(root.path(), bare).is_err());
        assert!(marked_slow_tests(root.path(), "tests::quick: test").is_err());
    }

    #[test]
    fn ordinary_and_native_selection_are_disjoint_and_use_the_tests_own_name() {
        let listed = "module::fast: test\nmodule::heavy: test\nmodule::native_watch_delivery: test\nnative_watch_module::ordinary: test\nmodule::native_renderer: test\n";
        let quick = select(
            listed,
            &["module::heavy".into()],
            Selection::Ordinary { quick: true },
        );
        assert_eq!(
            quick.names,
            [
                "module::fast",
                "native_watch_module::ordinary",
                "module::native_renderer"
            ]
        );
        assert_eq!((quick.slow_left_out, quick.native_left_out), (1, 1));
        let ordinary = select(
            listed,
            &["module::heavy".into()],
            Selection::Ordinary { quick: false },
        );
        assert_eq!(
            ordinary.names,
            [
                "module::fast",
                "module::heavy",
                "native_watch_module::ordinary",
                "module::native_renderer"
            ]
        );
        let native = select(listed, &["module::heavy".into()], Selection::NativeWatchers);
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
        let shards: Vec<Shard> = (1..=4)
            .map(|index| Shard::parse(&format!("{index}/4"), false).unwrap())
            .collect();
        for position in 0..50 {
            assert_eq!(shards.iter().filter(|s| s.takes(position)).count(), 1);
        }
        assert!((0..50).all(|position| Shard::WHOLE.takes(position)));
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
            '{{ "type": "test", "event": "discovered", "name": "native_watch_module::ordinary", "source_path": "fixture.rs", "start_line": 10 }}'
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
