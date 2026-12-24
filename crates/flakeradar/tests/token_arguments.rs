//! The committed scripts never put a token in `curl`'s arguments.
//!
//! Every user of a machine can read a process's arguments, so each script hands
//! its token to `curl` in a private header file. Each case runs one script with
//! a stand-in `curl` first on `PATH`. The stand-in records its arguments and the
//! mode of each header file, and answers what the script needs to go on, so no
//! server runs.

// Rust guideline compliant 2026-07-21

#![cfg(unix)]
#![expect(
    clippy::expect_used,
    reason = "a test that cannot write its stand-in or run a script has failed"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The API token each script is given, and the one the stand-in mints.
const TOKEN: &str = "flkr_stand-in-api-token";

/// The MCP access token the stand-in issues to `scripts/smoke.sh`.
const ACCESS_TOKEN: &str = "flka_stand-in-access-token";

/// The GitHub token of the summary action's pull request comment.
const GITHUB_TOKEN: &str = "ghs_stand-in-github-token";

/// `curl` as far as the scripts use it.
///
/// Arguments are recorded NUL-terminated, because a comment body holds newlines.
const CURL: &str = r#"#!/usr/bin/env bash
printf '%s\0' "$@" >> "$RECORD/arguments"
out="" format="" url="" header="" previous=""
for argument in "$@"; do
  case "$previous" in
    -o) out="$argument" ;;
    -w) format="$argument" ;;
    -H)
      if [[ "$argument" == @* ]]; then
        header="${argument#@}"
        ls -ld "$header" | cut -c1-10 >> "$RECORD/modes"
        cat "$header" >> "$RECORD/headers"
      fi
      ;;
  esac
  case "$argument" in
    http://*) url="$argument" ;;
    @-) cat >/dev/null ;;
  esac
  previous="$argument"
done

code=200 body='{}'
case "$url" in
  */api/health/ready) body='{"database":true}' ;;
  */api/auth/login/totp)
    code=422
    body='{"detail":"Send either code or recovery_code"}'
    ;;
  */api/auth/login) body='{"status":"ok","user":{"must_change_password":false}}' ;;
  */api/admin/tokens) body="{\"secret\":\"$STUB_TOKEN\"}" ;;
  */api/ingest*) code=202 body='{"report_id":7,"status":"pending"}' ;;
  */api/reports/7) body='{"status":"processed"}' ;;
  */api/tests*)
    if [ -z "$header" ]; then code=401; fi
    body='test_cart_total_sums_line_items test_refund_requires_an_order'
    ;;
  */api/ci-runs/*) body='{"reports":{"pending":0},"failures":[{"ci_job_id":"1","name":"test_a","status":"failed","tier":"flaky","flakiness_score":0.5,"confirmed_flake_count":1,"test_id":1}]}' ;;
  */comments*) body='[]' ;;
  */api/quarantine*) body='[]' ;;
  */docs) ;;
  */openapi.json) body='{"openapi":"3.1.0"}' ;;
  */oauth/register) body='{"client_id":"client"}' ;;
  */api/oauth/authorize\?*) body='{"request_id":"request"}' ;;
  */api/oauth/authorize) body='{"redirect_to":"http://127.0.0.1/callback?code=code"}' ;;
  */oauth/token) body="{\"access_token\":\"$STUB_ACCESS_TOKEN\"}" ;;
  */mcp/)
    # The first call asks for the status only, with an API token.
    if [ -n "$format" ]; then
      code=401
    else
      body="$(printf '"inputSchema" %.0s' 1 2 3 4 5 6 7 8 9 10 11 12)"
    fi
    ;;
  *) code=404 ;;
esac

if [ -n "$out" ]; then printf '%s' "$body" > "$out"; else printf '%s' "$body"; fi
if [ -n "$format" ]; then printf '%s' "$code"; fi
"#;

/// The server binary `scripts/smoke.sh` starts: it only waits to be stopped.
const SERVER: &str = r#"#!/usr/bin/env bash
case "${1:-}" in
  admin) cat >/dev/null ;;
  healthcheck) ;;
  *)
    trap 'exit 0' TERM
    while :; do sleep 0.1; done
    ;;
esac
"#;

/// A file or directory of this repository.
fn repository(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// The directories one case works in, removed when it ends.
struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(case: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "flakeradar-token-arguments-{case}-{}",
            std::process::id()
        ));
        for directory in ["bin", "tmp", "record"] {
            fs::create_dir_all(root.join(directory)).expect("the sandbox is created");
        }
        let sandbox = Self { root };
        sandbox.program("curl", CURL);
        sandbox
    }

    /// Writes an executable stand-in named `name` and answers its path.
    fn program(&self, name: &str, text: &str) -> PathBuf {
        let path = self.root.join("bin").join(name);
        fs::write(&path, text).expect("the stand-in is written");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("the stand-in is executable");
        path
    }

    /// Runs `script` with `arguments` and only `variables` beside the stand-ins.
    fn run(&self, script: &str, arguments: &[&str], variables: &[(&str, &str)]) {
        let mut path = self.root.join("bin").into_os_string();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        let output = Command::new("bash")
            .arg(repository(script))
            .args(arguments)
            .current_dir(&self.root)
            .env_clear()
            .env("PATH", path)
            .env("TMPDIR", self.root.join("tmp"))
            .env("RECORD", self.root.join("record"))
            .env("STUB_TOKEN", TOKEN)
            .env("STUB_ACCESS_TOKEN", ACCESS_TOKEN)
            .envs(variables.iter().copied())
            .output()
            .expect("bash runs");
        assert!(
            output.status.success(),
            "{script} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn record(&self, name: &str) -> String {
        fs::read_to_string(self.root.join("record").join(name))
            .expect("the script called curl with a header file")
    }

    /// Asserts that `headers` reached `curl` in private files that are now gone.
    fn assert_private(&self, headers: &[String]) {
        let arguments = self.record("arguments");
        for token in [TOKEN, ACCESS_TOKEN, GITHUB_TOKEN] {
            assert!(!arguments.contains(token), "{token} is in curl's arguments");
        }
        let sent = self.record("headers");
        for header in headers {
            assert!(sent.contains(header.as_str()), "{header} was not sent");
        }
        let modes = self.record("modes");
        assert!(modes.lines().all(|mode| mode == "-rw-------"), "{modes}");
        let left = fs::read_dir(self.root.join("tmp"))
            .expect("the temporary directory is readable")
            .count();
        assert_eq!(left, 0, "a temporary file outlived the script");
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // What a failed removal leaves is in the temporary directory, and the
        // case already has its verdict.
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn api_key() -> String {
    format!("X-API-Key: {TOKEN}")
}

#[test]
fn the_report_action_keeps_the_token_out_of_arguments() {
    let sandbox = Sandbox::new("report");
    let fixtures = repository("actions/report/test");
    sandbox.run(
        "actions/report/report.sh",
        &[],
        &[
            ("FR_URL", "http://127.0.0.1:1"),
            ("FR_TOKEN", TOKEN),
            ("FR_FILES", "fixture-*.xml"),
            ("FR_FAIL_ON_ERROR", "true"),
            ("GITHUB_WORKSPACE", &fixtures.to_string_lossy()),
            ("GITHUB_REPOSITORY", "acme/app"),
            ("GITHUB_SHA", "aaa111"),
        ],
    );
    sandbox.assert_private(&[api_key()]);
}

#[test]
fn the_summary_action_keeps_both_tokens_out_of_arguments() {
    let sandbox = Sandbox::new("summary");
    let event = sandbox.root.join("event.json");
    fs::write(
        &event,
        r#"{"pull_request":{"number":1,"base":{"repo":{"full_name":"acme/app"}},"head":{"repo":{"full_name":"acme/app"}}}}"#,
    )
    .expect("the event file is written");
    sandbox.run(
        "actions/summary/summary.sh",
        &[],
        &[
            ("FR_URL", "http://127.0.0.1:1"),
            ("FR_TOKEN", TOKEN),
            ("FR_REPO", "acme/app"),
            ("FR_RUN_ID", "1"),
            ("FR_ATTEMPT", "1"),
            ("FR_JOB_ID", "1"),
            ("FR_TIMEOUT", "0"),
            ("FR_PR_COMMENT", "true"),
            ("FR_GITHUB_TOKEN", GITHUB_TOKEN),
            ("FR_SUMMARY_FILE", "summary.md"),
            ("GITHUB_EVENT_PATH", &event.to_string_lossy()),
            ("GITHUB_API_URL", "http://127.0.0.1:1"),
        ],
    );
    sandbox.assert_private(&[api_key(), format!("Authorization: Bearer {GITHUB_TOKEN}")]);
}

#[test]
fn the_smoke_test_keeps_its_tokens_out_of_arguments() {
    let sandbox = Sandbox::new("smoke");
    let server = sandbox.program("flakeradar", SERVER);
    sandbox.run(
        "scripts/smoke.sh",
        &[&server.to_string_lossy(), "postgresql://unused"],
        &[],
    );
    sandbox.assert_private(&[
        api_key(),
        format!("Authorization: Bearer {TOKEN}"),
        format!("Authorization: Bearer {ACCESS_TOKEN}"),
    ]);
}

#[test]
fn the_quarantine_samples_keep_the_token_out_of_arguments() {
    for (case, script) in [
        ("nextest", "samples/quarantine/nextest/quarantine-filter.sh"),
        ("go", "samples/quarantine/go/quarantine-skip.sh"),
    ] {
        let sandbox = Sandbox::new(case);
        sandbox.run(
            script,
            &[],
            &[
                ("FLAKERADAR_URL", "http://127.0.0.1:1"),
                ("FLAKERADAR_TOKEN", TOKEN),
                ("FLAKERADAR_REPO", "acme/app"),
            ],
        );
        sandbox.assert_private(&[api_key()]);
    }
}
