//! [`ensure_postgres`] against the Docker it finds, or does not find.
//!
//! The finder reads the process environment, so each case runs this test binary
//! again as a child with its own environment: no `FLAKERADAR_TEST_DATABASE_URL`,
//! a `PATH` that holds only a stand-in `docker`, and its own temporary
//! directory, so the real container lock is left alone.

// Rust guideline compliant 2026-07-21

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when its stand-in or child process does not behave"
)]

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use flakeradar_test_support::ensure_postgres;

/// Set in a child process, which then reports what the finder answered.
const CHILD: &str = "FLAKERADAR_POSTGRES_TEST_CHILD";

/// What the child prints before the finder's answer.
const ANSWER: &str = "answer: ";

/// The child's side: prints the finder's answer and says this is a child.
fn answered_as_child() -> bool {
    if std::env::var_os(CHILD).is_none() {
        return false;
    }
    let answer = ensure_postgres().map_err(|error| error.to_string());
    writeln!(std::io::stdout(), "{ANSWER}{answer:?}").expect("stdout takes the answer");
    true
}

/// A new empty directory for one case.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory is made");
    dir
}

/// Writes a `docker` into `dir` that runs `script`.
fn stand_in_docker(dir: &Path, script: &str) {
    let path = dir.join("docker");
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("the stand-in is written");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("the stand-in is executable");
}

/// Runs the test `name` again with `dir` as its `PATH`, and answers its output.
fn child(name: &str, dir: &Path, temp: &Path) -> String {
    let output = Command::new(std::env::current_exe().expect("this test binary"))
        .args([name, "--exact", "--nocapture"])
        .env(CHILD, "1")
        .env_remove("FLAKERADAR_TEST_DATABASE_URL")
        .env("PATH", dir)
        .env("TMPDIR", temp)
        .output()
        .expect("the child runs");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(output.status.success(), "{text}");
    text
}

/// A loopback port that answers one `SSLRequest` as a server without TLS does.
fn server_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback port binds");
    let port = listener.local_addr().expect("a bound address").port();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("the probe connects");
        let mut request = [0_u8; 8];
        stream.read_exact(&mut request).expect("the probe asks");
        stream.write_all(b"N").expect("the probe is answered");
    });
    port
}

#[test]
fn without_a_configured_url_the_running_container_is_the_server() {
    if answered_as_child() {
        return;
    }
    let dir = scratch("running-container");
    let port = server_port();
    stand_in_docker(
        &dir,
        &format!(
            "case \"$*\" in\n\
             *State.Status*) echo running ;;\n\
             *Config.Image*) ;;\n\
             port*) echo 127.0.0.1:{port} ;;\n\
             *) exit 1 ;;\n\
             esac"
        ),
    );
    let output = child(
        "without_a_configured_url_the_running_container_is_the_server",
        &dir,
        &dir,
    );
    let expected =
        format!("{ANSWER}Ok(\"postgresql://flakeradar:flakeradar@127.0.0.1:{port}/flakeradar\")");
    assert!(output.contains(&expected), "{output}");
}

#[test]
fn a_docker_that_fails_is_reported_with_its_own_words() {
    if answered_as_child() {
        return;
    }
    let dir = scratch("failing-docker");
    stand_in_docker(&dir, "echo 'daemon is down' >&2\nexit 1");
    let output = child(
        "a_docker_that_fails_is_reported_with_its_own_words",
        &dir,
        &dir,
    );
    assert!(output.contains("docker run --detach"), "{output}");
    assert!(output.contains("failed: daemon is down"), "{output}");
}

#[test]
fn a_missing_docker_is_named_as_one_that_cannot_run() {
    if answered_as_child() {
        return;
    }
    let dir = scratch("missing-docker");
    let output = child(
        "a_missing_docker_is_named_as_one_that_cannot_run",
        &dir,
        &dir,
    );
    assert!(output.contains("cannot run docker run"), "{output}");
}

#[test]
fn a_lock_file_that_cannot_be_opened_stops_before_docker_is_asked() {
    if answered_as_child() {
        return;
    }
    let dir = scratch("no-lock");
    let output = child(
        "a_lock_file_that_cannot_be_opened_stops_before_docker_is_asked",
        &dir,
        &dir.join("absent"),
    );
    assert!(output.contains("cannot open"), "{output}");
    assert!(output.contains("flakeradar-test-postgres.lock"), "{output}");
}
