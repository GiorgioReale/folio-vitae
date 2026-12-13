#![allow(clippy::expect_used, clippy::unwrap_used)]

use assert_cmd::Command;
use assert_fs::{TempDir, prelude::*};
use predicates::prelude::*;

#[test]
fn init_creates_scaffold_files() {
    let temp = TempDir::new().expect("temporary directory");

    Command::new(assert_cmd::cargo::cargo_bin!("folio-vitae"))
        .current_dir(&temp)
        .arg("init")
        .assert()
        .success()
        .stdout(predicate::str::contains("Initialized folio-vitae project"));

    temp.child("data/data.it.yaml").assert(predicate::path::is_file());
    temp.child("data/data.en.yaml").assert(predicate::path::is_file());
    temp.child("data/data.es.yaml").assert(predicate::path::is_file());
    temp.child(".env.example").assert(predicate::path::is_file());
}

#[test]
fn bare_binary_requires_a_subcommand() {
    Command::new(assert_cmd::cargo::cargo_bin!("folio-vitae")).assert().failure().code(2);
}

#[test]
fn root_help_mentions_init() {
    Command::new(assert_cmd::cargo::cargo_bin!("folio-vitae"))
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("init"));
}

#[cfg(feature = "serve")]
#[test]
fn root_help_mentions_runtime_commands() {
    let output = Command::new(assert_cmd::cargo::cargo_bin!("folio-vitae"))
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8_lossy(&output);

    assert!(
        stdout.lines().any(|line| line.trim_start().starts_with("dev")),
        "expected a `dev` subcommand in help:\n{stdout}"
    );
    assert!(
        stdout.lines().any(|line| line.trim_start().starts_with("prod")),
        "expected a `prod` subcommand in help:\n{stdout}"
    );
    assert!(
        stdout.lines().any(|line| line.trim_start().starts_with("init")),
        "expected an `init` subcommand in help:\n{stdout}"
    );
}

#[cfg(feature = "serve")]
#[test]
fn dev_help_lists_port_options() {
    Command::new(assert_cmd::cargo::cargo_bin!("folio-vitae"))
        .arg("dev")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("--main-port"))
        .stdout(predicate::str::contains("--cv-port"))
        .stdout(predicate::str::contains("--env-file"));
}

#[cfg(not(feature = "serve"))]
#[test]
fn root_help_hides_runtime_commands_without_serve() {
    let output = Command::new(assert_cmd::cargo::cargo_bin!("folio-vitae"))
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8_lossy(&output);

    assert!(
        stdout.lines().any(|line| line.trim_start().starts_with("init")),
        "expected an `init` subcommand in help:\n{stdout}"
    );
    assert!(
        !stdout.lines().any(|line| line.trim_start().starts_with("dev")),
        "did not expect a `dev` subcommand without the serve feature:\n{stdout}"
    );
    assert!(
        !stdout.lines().any(|line| line.trim_start().starts_with("prod")),
        "did not expect a `prod` subcommand without the serve feature:\n{stdout}"
    );
}
