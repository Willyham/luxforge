use luxforge_test_macros::slow;

#[test]
#[slow]
fn malformed_commands_fail_before_delegation() {
    for args in [
        vec!["unknown-command"],
        vec!["check-repository", "--unknown"],
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_xtask-cli"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("Unknown"));
    }
}

#[test]
fn quick_and_native_are_distinct_gates() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_xtask-cli"))
        .args(["test", "--quick", "--native-watchers"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("separate gates"));
}

#[test]
#[slow]
fn quick_reports_a_failed_check_without_building_the_photo_harness() {
    use std::{fs, process::Command};

    // An empty checkout with no Cargo in PATH cannot delegate or pass the child check.
    // The verifier should still run that check and leave both reports and its console log.
    let root = tempfile::tempdir().unwrap();
    for file in [
        "tools/task-plan.schema.json",
        "xtask/Cargo.toml",
        "Cargo.lock",
    ] {
        let path = root.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_xtask-cli"))
        .current_dir(root.path())
        .env("PATH", root.path())
        .args(["verify", "--output", "quick report"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let report = root.path().join("quick report");
    let summary = xtask_cli::read_json(&report.join("summary.json")).unwrap();
    assert_eq!(summary["tier"], "quick");
    assert_eq!(summary["build"]["status"], "not_needed");
    assert_eq!(summary["status"], "failed");
    assert_eq!(summary["failed"], serde_json::json!(["check"]));
    assert_eq!(summary["components"][0]["exit_code"], 1);
    assert!(report.join("summary.md").is_file());
    assert!(
        fs::metadata(report.join("check/console.log"))
            .unwrap()
            .len()
            > 0
    );
}

#[cfg(unix)]
#[test]
#[slow]
fn delegated_command_keeps_arguments_status_and_a_clean_cargo_environment() {
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};
    let temp = tempfile::tempdir().unwrap();
    let cargo = temp.path().join("cargo");
    let trace = temp.path().join("arguments");
    fs::write(
        &cargo,
        r#"#!/bin/sh
if [ "${CARGO_PKG_NAME+x}" = x ] || [ "${CARGO_MANIFEST_DIR+x}" = x ]; then exit 99; fi
printf '%s\n' "$@" > "$XTASK_TEST_TRACE"
exit 2
"#,
    )
    .unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    let mut paths = vec![temp.path().to_path_buf()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let output = Command::new(env!("CARGO_BIN_EXE_xtask-cli"))
        .args(["smoke", "--output", "a directory/$literal;name"])
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("XTASK_TEST_TRACE", &trace)
        .env("CARGO_PKG_NAME", "caller")
        .env("CARGO_MANIFEST_DIR", "caller-directory")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut expected = "run\n--locked\n--package\nxtask\n".to_owned();
    if env!("LUXFORGE_XTASK_PROFILE") == "release" {
        expected.push_str("--release\n");
    }
    expected.push_str("--\nsmoke\n--output\na directory/$literal;name\n");
    assert_eq!(fs::read_to_string(trace).unwrap(), expected);
}
