//! The report action names the Forge from the runner that runs it.
//!
//! GitHub Actions sets `GITHUB_ACTIONS` and may run on GitHub Enterprise Server.
//! Forgejo Runner 7 and later sets `FORGEJO_ACTIONS`, and Forgejo Runner 6 and
//! Gitea set `GITEA_ACTIONS`. A runner that names no Forge kind must send
//! neither Forge parameter, so the server keeps the Repo's other Forge sources.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test that cannot write its stand-in or run the report action has failed"
)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `curl` as far as `report.sh` uses it: records the upload URL and answers 202.
const CURL: &str = r#"#!/usr/bin/env bash
out=""
previous=""
for argument in "$@"; do
  case "$argument" in
    http://*|https://*) printf '%s' "$argument" > "$RECORD/url" ;;
  esac
  if [ "$previous" = "-o" ]; then out="$argument"; fi
  previous="$argument"
done
if [ -n "$out" ]; then
  printf '{"report_id":7,"status":"pending","duplicate":false}' > "$out"
fi
printf '202'
"#;

/// A file or directory of this repository.
fn repository(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// The directory one case works in, removed when it ends.
struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(case: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "flakeradar-report-action-{case}-{}",
            std::process::id()
        ));
        for directory in ["bin", "record"] {
            fs::create_dir_all(root.join(directory)).expect("the sandbox is created");
        }
        let curl = root.join("bin").join("curl");
        fs::write(&curl, CURL).expect("the stand-in is written");
        fs::set_permissions(&curl, fs::Permissions::from_mode(0o755))
            .expect("the stand-in is executable");
        Self { root }
    }

    /// Runs `report.sh` with the base variables and `variables`, then returns its
    /// upload URL's query parameters.
    fn run(&self, variables: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut path = self.root.join("bin").into_os_string();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let fixtures = repository("actions/report/test");
        let output = Command::new("bash")
            .arg(repository("actions/report/report.sh"))
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", path)
            .env("RECORD", self.root.join("record"))
            .env("FR_URL", "http://flakeradar.example")
            .env("FR_TOKEN", "flkr_stand-in-api-token")
            .env("FR_FILES", "fixture-alpha.xml")
            .env("GITHUB_WORKSPACE", &fixtures)
            .env("GITHUB_REPOSITORY", "acme/app")
            .env("GITHUB_SHA", "abc123")
            .envs(variables.iter().copied())
            .output()
            .expect("bash runs");
        assert!(
            output.status.success(),
            "report.sh failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let url = fs::read_to_string(self.root.join("record").join("url"))
            .expect("curl recorded the upload URL");
        let query = url.split_once('?').map_or_default(|(_, query)| query);
        form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // What a failed removal leaves is in the temporary directory, and the
        // case already has its verdict.
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Asserts the Forge pair the upload query carries.
fn assert_forge(query: &BTreeMap<String, String>, kind: Option<&str>, address: Option<&str>) {
    assert_eq!(
        query.get("forge_kind").map(String::as_str),
        kind,
        "{query:?}"
    );
    assert_eq!(
        query.get("forge_address").map(String::as_str),
        address,
        "{query:?}"
    );
}

#[test]
fn the_report_action_names_the_forge_from_the_runner() {
    let sandbox = Sandbox::new("forge");

    let github = sandbox.run(&[
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_SERVER_URL", "https://github.com"),
    ]);
    assert_forge(&github, Some("github"), Some("https://github.com"));

    let enterprise = sandbox.run(&[
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_SERVER_URL", "https://github.enterprise.example"),
    ]);
    assert_forge(
        &enterprise,
        Some("github"),
        Some("https://github.enterprise.example"),
    );

    let forgejo = sandbox.run(&[
        ("GITHUB_ACTIONS", "true"),
        ("FORGEJO_ACTIONS", "true"),
        ("GITHUB_SERVER_URL", "https://codeberg.org"),
    ]);
    assert_forge(&forgejo, Some("forgejo"), Some("https://codeberg.org"));

    let gitea = sandbox.run(&[
        ("GITHUB_ACTIONS", "true"),
        ("GITEA_ACTIONS", "true"),
        ("GITHUB_SERVER_URL", "https://gitea.example"),
    ]);
    assert_forge(&gitea, Some("forgejo"), Some("https://gitea.example"));

    let unknown = sandbox.run(&[("GITHUB_SERVER_URL", "https://unknown.example")]);
    assert_forge(&unknown, None, None);

    let no_address = sandbox.run(&[("FORGEJO_ACTIONS", "true")]);
    assert_forge(&no_address, None, None);
}
