//! Cheap Cargo entry point; photo/evidence commands build the full tooling only when requested.
use std::{
    ffi::OsString,
    path::Path,
    process::{Command, ExitCode, ExitStatus},
};
use xtask_cli::{Args, Result, cargo, cargo_command, check, policy, repository, root, verify};

const FULL_COMMANDS: &[&str] = &[
    "auto-tone-fit",
    "develop",
    "doctor",
    "fixtures",
    "generate-fixtures",
    "gazetteer",
    "generate-catalog",
    "raw-camera-metadata",
    "inspect-dng",
    "device-probe",
    "module-package",
    "module-check",
    "raw-authentic",
    "lens-qualification",
    "lensfun-import",
    "icon",
    "inventory",
    "package",
    "release-build",
    "release-source",
    "release-sign",
    "update-journey",
    "editor-acceptance",
    "editor-performance",
    "detail-performance",
    "detail-grid-performance",
    "editor-latency",
    "smoke",
    "check-capture",
    "catalog-measure",
    "usage-measure",
    "hdr-merge-measure",
    "module-measure",
    "hardening",
    "measure",
    "preview-error",
    "preview-corpus",
    "gpu-qualification",
    "grade-align",
    "lr-align",
    "grade-performance",
    "__hang",
];

fn full_command(root: &Path, args: Vec<OsString>, release: bool) -> Command {
    let mut command = cargo_command();
    command
        .current_dir(root)
        .args(["run", "--locked", "--package", "xtask"]);
    if release {
        command.arg("--release");
    }
    command.arg("--").args(args);
    command
}

fn exit_code(status: ExitStatus) -> ExitCode {
    // A signal or a Windows status outside the portable byte range must still fail.
    ExitCode::from(
        status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(1),
    )
}

fn delegate(root: &Path, args: Vec<OsString>) -> Result<ExitCode> {
    let status = full_command(root, args, env!("LUXFORGE_XTASK_PROFILE") == "release").status()?;
    Ok(exit_code(status))
}

fn main_result() -> Result<ExitCode> {
    let root = root()?;
    let original: Vec<_> = std::env::args_os().skip(1).collect();
    let op = original.first().cloned().unwrap_or_else(|| "help".into());
    let mut a = Args(original.iter().skip(1).cloned().collect());
    match op.to_str().ok_or("Invalid command")? {
        "release" => xtask_cli::release::run(&root, &mut a)?,
        "release-tag" => xtask_cli::release_tag::run(&mut a)?,
        "release-assemble" => {
            let tag = a.value("--tag")?.ok_or("Required: --tag")?;
            let input = a.path("--input")?;
            let out = a.path("--output")?;
            a.done()?;
            xtask_cli::release_artifacts::assemble(
                &root,
                &input,
                &out,
                tag.to_str().ok_or("Tag encoding")?,
            )?;
        }
        "release-gate" => xtask_cli::release_verify::run_gate(&mut a)?,
        "release-verify" => xtask_cli::release_verify::run_verify(&mut a)?,
        "update-record" => xtask_cli::update::run_record(&root, &mut a)?,
        "update-feed" => xtask_cli::update::run_feed(&root, &mut a)?,
        "check" => {
            let quick = a.flag("--quick");
            let lint = !a.flag("--no-lint");
            a.done()?;
            check::check(&root, quick, lint)?;
            println!("Headless checks passed. GUI and platform acceptance remain separate.");
        }
        "check-repository" => {
            a.done()?;
            repository::check(&root)?;
        }
        "test" => {
            let quick = a.flag("--quick");
            let native = a.flag("--native-watchers");
            let build_only = a.flag("--build-only");
            let doc = a.flag("--doc");
            let shard = a.value("--shard")?;
            let nightly = a.flag("--nightly");
            a.done()?;
            xtask_cli::ensure(
                !(quick && native),
                "--quick and --native-watchers are separate gates",
            )?;
            xtask_cli::ensure(
                [quick || native, build_only, doc, shard.is_some()]
                    .iter()
                    .filter(|&&chosen| chosen)
                    .count()
                    <= 1,
                "Choose one of --build-only, --doc, --shard and a gate",
            )?;
            xtask_cli::ensure(
                !nightly || shard.is_some(),
                "--nightly adds a shard's nightly tests",
            )?;
            if build_only {
                check::build_for_shards(&root)?;
            } else if doc {
                check::doctests(&root)?;
            } else if let Some(shard) = shard {
                check::prebuilt(
                    &root,
                    check::Shard::parse(shard.to_str().ok_or("Shard encoding")?, nightly)?,
                )?;
            } else if native {
                check::native_watchers(&root)?;
            } else {
                check::tests(&root, quick)?;
            }
        }
        "build" | "fmt" | "lint" => {
            let release = a.flag("--release");
            a.done()?;
            cargo(&root, op.to_str().unwrap(), release)?;
        }
        "audit" => {
            a.done()?;
            policy::audit(&root)?;
        }
        "onnxruntime-attestation" => {
            let out = a.path("--output")?;
            a.done()?;
            xtask_cli::onnxruntime::attest(&out)?;
        }
        "help" => {
            a.done()?;
            println!("{}", xtask_cli::HELP);
        }
        "verify" => {
            let request = verify::Request::parse(&root, &mut a)?;
            if request.headless() {
                verify::run(&root, request, |_, _| Ok(verify::quick_plan()))?;
            } else {
                return delegate(&root, original);
            }
        }
        op if FULL_COMMANDS.contains(&op) => return delegate(&root, original),
        _ => return Err("Unknown command; use cargo xtask help".into()),
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match main_result() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("FAIL: {error}");
            verify::failure_code(error.as_ref())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegation_preserves_arguments_and_release_profile() {
        let arguments: Vec<OsString> = ["smoke", "--output", "a directory/$literal;name"]
            .into_iter()
            .map(Into::into)
            .collect();
        for release in [false, true] {
            let command = full_command(Path::new("."), arguments.clone(), release);
            let actual: Vec<_> = command.get_args().collect();
            let mut expected: Vec<OsString> = ["run", "--locked", "--package", "xtask"]
                .into_iter()
                .map(Into::into)
                .collect();
            if release {
                expected.push("--release".into());
            }
            expected.push("--".into());
            expected.extend(arguments.clone());
            assert_eq!(actual, expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn delegation_preserves_incomplete_and_failure_exit_codes() {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(exit_code(ExitStatus::from_raw(2 << 8)), ExitCode::from(2));
        assert_eq!(exit_code(ExitStatus::from_raw(1 << 8)), ExitCode::FAILURE);
        assert_eq!(exit_code(ExitStatus::from_raw(15)), ExitCode::FAILURE);
    }

    #[test]
    fn every_full_tool_command_has_a_cli_route() {
        let source =
            std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/main.rs"))
                .unwrap();
        let arms = regex::Regex::new(r#"(?m)^        ("[^"]+"(?: \| "[^"]+")*) =>"#).unwrap();
        let quotes = regex::Regex::new(r#""([^"]+)""#).unwrap();
        let mut commands = std::collections::BTreeSet::new();
        for arm in arms.captures_iter(&source) {
            for command in quotes.captures_iter(&arm[1]) {
                commands.insert(command[1].to_owned());
            }
        }
        let mut routes: std::collections::BTreeSet<_> = FULL_COMMANDS
            .iter()
            .map(|command| command.to_string())
            .collect();
        routes.extend(
            [
                "verify",
                "check",
                "release",
                "release-tag",
                "release-assemble",
                "release-gate",
                "release-verify",
                "update-record",
                "update-feed",
                "check-repository",
                "test",
                "build",
                "fmt",
                "lint",
                "audit",
                "onnxruntime-attestation",
                "help",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        assert_eq!(commands, routes);
    }
}
