//! GitLab adapter tests against a real GitLab container.
//!
//! These tests are skipped unless `FLAKERADAR_TEST_GITLAB_URL` and
//! `FLAKERADAR_TEST_GITLAB_TOKEN` (a root personal access token with the `api`
//! scope) are set. They are not a CI job: the container is too heavy.
//!
//! Start a pinned GitLab CE container with the low-memory settings from
//! `docs/agents/gitlab-real.md` (or run `scripts/gitlab-real-check.sh`, which
//! starts nothing but creates the token and runs this test), then run:
//!
//! ```bash
//! FLAKERADAR_TEST_GITLAB_URL=http://127.0.0.1:8929 \
//! FLAKERADAR_TEST_GITLAB_TOKEN=<root-api-token> \
//! cargo nextest run --all-features -E 'binary(trackers) & test(a_real_gitlab)'
//! ```

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a real container or assertion failure is the test failing loudly"
)]

use flakeradar::settings::Secret;
use flakeradar::trackers::gitlab::GitLabTracker;
use flakeradar::trackers::http::Http;
use flakeradar::trackers::policy::Verdict;
use flakeradar::trackers::{
    CloseReason, CreateIssue, IssueOutcome, IssueRef, Tracker, TrackerLimits,
};
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::trackers::TrackerRow;
use reqwest::header::HeaderMap;
use reqwest::{Client, Method};
use serde_json::{Value, json};

const URL_ENV: &str = "FLAKERADAR_TEST_GITLAB_URL";
const TOKEN_ENV: &str = "FLAKERADAR_TEST_GITLAB_TOKEN";

struct Real {
    base: String,
    admin: String,
    http: Client,
}

impl Real {
    fn from_env() -> Option<Self> {
        let base = std::env::var(URL_ENV)
            .ok()?
            .trim_end_matches('/')
            .to_owned();
        let admin = std::env::var(TOKEN_ENV).ok()?;
        Some(Self {
            base,
            admin,
            http: Client::new(),
        })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (u16, HeaderMap, Value) {
        let mut request = self.http.request(method, format!("{}{path}", self.base));
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("the GitLab request answers");
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let text = response.text().await.expect("the answer is text");
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, headers, body)
    }

    async fn admin(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let (status, _headers, answer) = self.call(method, path, Some(&self.admin), body).await;
        assert!(
            (200..300).contains(&status),
            "admin {path} answered {status}: {answer}"
        );
        answer
    }

    fn tracker(address: &str, token: &str) -> GitLabTracker {
        let row = TrackerRow {
            id: 1,
            name: "GitLab".to_owned(),
            kind: TrackerKind::GitLab,
            address: address.to_owned(),
            issue_label: "flakeradar".to_owned(),
            declined_label: "wontfix".to_owned(),
            default_destination: None,
            enabled: true,
            is_default: true,
            last_success_at: None,
            last_error_at: None,
            last_error: None,
        };
        GitLabTracker::new(
            row,
            Secret::new(token),
            Http::new().expect("the HTTP client builds"),
        )
        .expect("the GitLab Tracker builds")
    }
}

fn encoded_destination(destination: &str) -> String {
    form_urlencoded::byte_serialize(destination.as_bytes()).collect()
}

fn issue_ref(destination: &str, issue_id: &str, key: &str, url: &str) -> IssueRef {
    IssueRef {
        tracker_id: 1,
        destination: destination.to_owned(),
        issue_id: issue_id.to_owned(),
        key: key.to_owned(),
        url: url.to_owned(),
    }
}

async fn make_token(
    real: &Real,
    path: &str,
    name: &str,
    scopes: &[&str],
    level: u16,
    expires: &str,
) -> String {
    let token = real
        .admin(
            Method::POST,
            path,
            Some(json!({
                "name": name,
                "scopes": scopes,
                "access_level": level,
                "expires_at": expires,
            })),
        )
        .await;
    token
        .get("token")
        .and_then(Value::as_str)
        .expect("a new access token is in the answer")
        .to_owned()
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one ordered end-to-end proof against a single real GitLab container"
)]
async fn a_real_gitlab_proves_every_adapter_contract() {
    let Some(real) = Real::from_env() else {
        return;
    };
    let suffix = std::process::id().to_string();
    let group_path = format!("fr435-g-{suffix}");
    let subgroup_path = format!("sub-{suffix}");
    let user_name = format!("fr435dev{suffix}");
    let reporter_name = format!("fr435rep{suffix}");
    let guest_name = format!("fr435guest{suffix}");

    let (status, _headers, version) = real
        .call(Method::GET, "/api/v4/version", Some(&real.admin), None)
        .await;
    assert_eq!(status, 200, "Bearer auth on REST v4 works: {version}");

    let group = real
        .admin(
            Method::POST,
            "/api/v4/groups",
            Some(json!({"name": "Fr435 Real Group", "path": group_path, "visibility": "private"})),
        )
        .await;
    let group_id = group["id"].as_i64().expect("a group id");
    let subgroup = real
        .admin(
            Method::POST,
            "/api/v4/groups",
            Some(json!({
                "name": "Sub",
                "path": subgroup_path,
                "parent_id": group_id,
                "visibility": "private",
            })),
        )
        .await;
    let subgroup_id = subgroup["id"].as_i64().expect("a subgroup id");
    let project = real
        .admin(
            Method::POST,
            "/api/v4/projects",
            Some(json!({
                "name": "App",
                "path": "app",
                "namespace_id": subgroup_id,
                "visibility": "private",
                "initialize_with_readme": true,
            })),
        )
        .await;
    let project_id = project["id"].as_i64().expect("a project id");
    let destination = format!("{group_path}/{subgroup_path}/app");
    let encoded = encoded_destination(&destination);
    let other = real
        .admin(
            Method::POST,
            "/api/v4/projects",
            Some(json!({
                "name": "Other",
                "path": "other",
                "namespace_id": subgroup_id,
                "visibility": "private",
                "initialize_with_readme": true,
            })),
        )
        .await;
    let other_id = other["id"].as_i64().expect("another project id");

    let mut user_tokens = Vec::new();
    for (name, password) in [
        (&user_name, "Dev"),
        (&reporter_name, "Reporter"),
        (&guest_name, "Guest"),
    ] {
        let user = real
            .admin(
                Method::POST,
                "/api/v4/users",
                Some(json!({
                    "username": name,
                    "name": format!("{password} User"),
                    "email": format!("{name}@example.com"),
                    "password": "X7!vQ2#nM9$pL4@zR8&kT3%",
                    "skip_confirmation": true,
                })),
            )
            .await;
        let user_id = user["id"].as_i64().expect("a user id");
        let level = match password {
            "Dev" => 30,
            "Reporter" => 20,
            _ => 10,
        };
        real.admin(
            Method::POST,
            &format!("/api/v4/groups/{group_id}/members"),
            Some(json!({"user_id": user_id, "access_level": level})),
        )
        .await;
        let pat = real
            .admin(
                Method::POST,
                &format!("/api/v4/users/{user_id}/personal_access_tokens"),
                Some(json!({
                    "name": format!("pat-{name}"),
                    "scopes": ["api"],
                    "expires_at": "2027-01-31",
                })),
            )
            .await;
        user_tokens.push(pat["token"].as_str().expect("a user token").to_owned());
    }
    let person_token = &user_tokens[0];
    let settings_admin_name = format!("fr435adm{suffix}");
    let settings_admin = real
        .admin(
            Method::POST,
            "/api/v4/users",
            Some(json!({
                "username": settings_admin_name,
                "name": "Settings Admin",
                "email": format!("{settings_admin_name}@example.com"),
                "password": "X7!vQ2#nM9$pL4@zR8&kT3%",
                "skip_confirmation": true,
                "admin": true,
            })),
        )
        .await;
    let settings_token = real
        .admin(
            Method::POST,
            &format!(
                "/api/v4/users/{}/personal_access_tokens",
                settings_admin["id"].as_i64().expect("an admin id")
            ),
            Some(json!({
                "name": "settings",
                "scopes": ["api"],
                "expires_at": "2027-01-31",
            })),
        )
        .await["token"]
        .as_str()
        .expect("a settings admin token")
        .to_owned();

    let project_tokens = format!("/api/v4/projects/{project_id}/access_tokens");
    let dev_token = make_token(
        &real,
        &project_tokens,
        "api-dev",
        &["api"],
        30,
        "2027-01-31",
    )
    .await;
    let reporter_token = make_token(
        &real,
        &project_tokens,
        "api-rep",
        &["api"],
        20,
        "2027-01-31",
    )
    .await;
    let guest_token = make_token(
        &real,
        &project_tokens,
        "api-guest",
        &["api"],
        10,
        "2027-01-31",
    )
    .await;
    let read_api_token = make_token(
        &real,
        &project_tokens,
        "read-api",
        &["read_api"],
        30,
        "2027-01-31",
    )
    .await;
    let read_repo_token = make_token(
        &real,
        &project_tokens,
        "read-repo",
        &["read_repository"],
        30,
        "2027-01-31",
    )
    .await;
    let expired_token = make_token(
        &real,
        &project_tokens,
        "expired",
        &["api"],
        30,
        "2020-01-01",
    )
    .await;
    let group_token = make_token(
        &real,
        &format!("/api/v4/groups/{group_id}/access_tokens"),
        "group-api",
        &["api"],
        30,
        "2027-01-31",
    )
    .await;

    let dev = Real::tracker(&real.base, &dev_token);
    let guest = Real::tracker(&real.base, &guest_token);
    let reporter = Real::tracker(&real.base, &reporter_token);
    assert!(
        dev.check_connection()
            .await
            .expect("a project token signs in")
            .starts_with("Signed in as project_")
    );
    assert!(
        Real::tracker(&real.base, &group_token)
            .check_connection()
            .await
            .expect("a group token signs in")
            .starts_with("Signed in as group_")
    );
    let suffix_base = format!("{}/api/v4", real.base);
    assert_eq!(
        Real::tracker(&suffix_base, &dev_token)
            .check_connection()
            .await
            .expect("a stored /api/v4 suffix works"),
        dev.check_connection().await.expect("Still signed in")
    );
    assert!(
        Real::tracker(&real.base, &read_api_token)
            .check_connection()
            .await
            .is_ok(),
        "Test connection passes with read_api"
    );
    let read_api_error = Real::tracker(&real.base, &read_api_token)
        .create_issue(CreateIssue {
            destination: &destination,
            title: "scope check",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect_err("read_api cannot create an issue");
    assert_eq!(read_api_error.verdict, Verdict::RepoDenied);
    assert_eq!(read_api_error.status, Some(403));
    assert!(
        read_api_error.detail.contains("higher privileges"),
        "{}",
        read_api_error.detail
    );
    let read_repo_error = Real::tracker(&real.base, &read_repo_token)
        .check_connection()
        .await
        .expect_err("read_repository is not enough to read /user");
    assert_eq!(read_repo_error.verdict, Verdict::RepoDenied);
    assert!(
        read_repo_error.detail.contains("higher privileges"),
        "{}",
        read_repo_error.detail
    );
    let expired_error = Real::tracker(&real.base, &expired_token)
        .check_connection()
        .await
        .expect_err("an expired token is refused");
    assert_eq!(expired_error.verdict, Verdict::Unauthorized);
    assert_eq!(expired_error.status, Some(401));
    assert!(
        expired_error.detail.contains("Token is expired"),
        "{}",
        expired_error.detail
    );

    let guest_created = guest
        .create_issue(CreateIssue {
            destination: &destination,
            title: "guest can file",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("a Guest token can create an issue");
    assert_eq!(guest_created.key, format!("#{}", guest_created.issue_id));
    let reporter_created = reporter
        .create_issue(CreateIssue {
            destination: &destination,
            title: "reporter can file",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("a Reporter token can create an issue");
    assert_eq!(
        reporter_created.key,
        format!("#{}", reporter_created.issue_id)
    );

    let created = dev
        .create_issue(CreateIssue {
            destination: &destination,
            title: "real lifecycle",
            body: "body text",
            label: "flakeradar",
        })
        .await
        .expect("the issue creates through the nested encoded path");
    let iid = created.issue_id.parse::<i64>().expect("an iid");
    assert_eq!(created.key, format!("#{iid}"));
    assert_eq!(
        created.url,
        format!("{}/{destination}/-/work_items/{iid}", real.base)
    );
    let issue_path = format!("/api/v4/projects/{encoded}/issues/{iid}");
    let (status, _headers, object) = real
        .call(Method::GET, &issue_path, Some(&dev_token), None)
        .await;
    assert_eq!(status, 200);
    assert_eq!(object["web_url"], json!(created.url));
    assert_eq!(object["references"]["short"], json!(format!("#{iid}")));
    assert_eq!(object["labels"], json!(["flakeradar"]));
    let labels = real
        .admin(
            Method::GET,
            &format!("/api/v4/projects/{encoded}/labels"),
            None,
        )
        .await;
    assert!(
        labels
            .as_array()
            .expect("labels")
            .iter()
            .any(|label| label["name"] == json!("flakeradar")),
        "the issue label was created"
    );
    let reference = issue_ref(&destination, &created.issue_id, &created.key, &created.url);
    let outcomes = dev
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("reads one");
    assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(_))));

    dev.comment(&reference, "a note")
        .await
        .expect("the note lands on the nested path");
    dev.close(&reference, CloseReason::Declined)
        .await
        .expect("the declined close lands");
    let (_, _, declined) = real
        .call(Method::GET, &issue_path, Some(&dev_token), None)
        .await;
    assert_eq!(declined["state"], json!("closed"));
    assert_eq!(declined["labels"], json!(["flakeradar", "wontfix"]));
    let outcomes = dev
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("reads declined");
    assert!(matches!(
        outcomes.first(),
        Some(IssueOutcome::Closed {
            reason: CloseReason::Declined,
            ..
        })
    ));

    dev.reopen(&reference).await.expect("the reopen lands");
    let (_, _, reopened) = real
        .call(Method::GET, &issue_path, Some(&dev_token), None)
        .await;
    assert_eq!(reopened["state"], json!("opened"));
    assert_eq!(reopened["labels"], json!(["flakeradar", "wontfix"]));

    dev.close(&reference, CloseReason::Completed)
        .await
        .expect("the completed close lands");
    let (_, _, completed) = real
        .call(Method::GET, &issue_path, Some(&dev_token), None)
        .await;
    assert_eq!(completed["state"], json!("closed"));
    assert_eq!(completed["labels"], json!(["flakeradar"]));
    let outcomes = dev
        .read_states(std::slice::from_ref(&reference))
        .await
        .expect("reads completed");
    assert!(matches!(
        outcomes.first(),
        Some(IssueOutcome::Closed {
            reason: CloseReason::Completed,
            ..
        })
    ));

    let fresh = dev
        .create_issue(CreateIssue {
            destination: &destination,
            title: "fresh completed close",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("fresh issue");
    let fresh_ref = issue_ref(&destination, &fresh.issue_id, &fresh.key, &fresh.url);
    dev.close(&fresh_ref, CloseReason::Completed)
        .await
        .expect("remove_labels with no declined label is no error");
    let (_, _, fresh_closed) = real
        .call(
            Method::GET,
            &format!("/api/v4/projects/{encoded}/issues/{}", fresh.issue_id),
            Some(&dev_token),
            None,
        )
        .await;
    assert_eq!(fresh_closed["labels"], json!(["flakeradar"]));

    let human = dev
        .create_issue(CreateIssue {
            destination: &destination,
            title: "person closes",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("issue for the person close");
    let human_ref = issue_ref(&destination, &human.issue_id, &human.key, &human.url);
    dev.close(&human_ref, CloseReason::Declined)
        .await
        .expect("declined");
    dev.reopen(&human_ref).await.expect("reopened");
    let human_path = format!("/api/v4/projects/{encoded}/issues/{}", human.issue_id);
    let (status, _, _) = real
        .call(
            Method::PUT,
            &human_path,
            Some(person_token),
            Some(json!({"state_event": "close"})),
        )
        .await;
    assert_eq!(status, 200);
    let (_, _, human_closed) = real
        .call(Method::GET, &human_path, Some(&dev_token), None)
        .await;
    assert_eq!(human_closed["labels"], json!(["flakeradar", "wontfix"]));
    let outcomes = dev
        .read_states(std::slice::from_ref(&human_ref))
        .await
        .expect("reads the person's close");
    assert!(matches!(
        outcomes.first(),
        Some(IssueOutcome::Closed {
            reason: CloseReason::Declined,
            ..
        })
    ));

    let confidential = dev
        .create_issue(CreateIssue {
            destination: &destination,
            title: "confidential",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("confidential candidate");
    let confidential_ref = issue_ref(
        &destination,
        &confidential.issue_id,
        &confidential.key,
        &confidential.url,
    );
    real.admin(
        Method::PUT,
        &format!(
            "/api/v4/projects/{encoded}/issues/{}",
            confidential.issue_id
        ),
        Some(json!({"confidential": true})),
    )
    .await;
    let outcomes = guest
        .read_states(std::slice::from_ref(&confidential_ref))
        .await
        .expect("the Guest read is a 404, not an error");
    assert!(
        matches!(
            outcomes.first(),
            Some(IssueOutcome::NotFound {
                destination_readable: true
            })
        ),
        "{outcomes:?}"
    );

    let moved = dev
        .create_issue(CreateIssue {
            destination: &destination,
            title: "moved",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("issue to move");
    let moved_iid = moved.issue_id.parse::<i64>().expect("an iid");
    let moved_global = real
        .admin(
            Method::GET,
            &format!("/api/v4/projects/{encoded}/issues/{moved_iid}"),
            None,
        )
        .await["id"]
        .as_i64()
        .expect("a global issue id");
    real.admin(
        Method::POST,
        &format!("/api/v4/projects/{encoded}/issues/{moved_iid}/move"),
        Some(json!({"to_project_id": other_id})),
    )
    .await;
    let moved_ref = issue_ref(&destination, &moved.issue_id, &moved.key, &moved.url);
    let outcomes = dev
        .read_states(std::slice::from_ref(&moved_ref))
        .await
        .expect("reads moved");
    assert!(matches!(
        outcomes.first(),
        Some(IssueOutcome::Moved { readable: None, .. })
    ));
    let moved_error = dev
        .find_issue(&destination, Some(&moved.key), None)
        .await
        .expect_err("a moved issue is Gone");
    assert_eq!(moved_error.verdict, Verdict::Gone);
    let (status, _, _) = real
        .call(
            Method::GET,
            &format!("/api/v4/issues/{moved_global}"),
            Some(person_token),
            None,
        )
        .await;
    assert_eq!(status, 403, "/issues/:id is admin only");
    let (status, _, _) = real
        .call(
            Method::GET,
            &format!("/api/v4/issues/{moved_global}"),
            Some(&real.admin),
            None,
        )
        .await;
    assert_eq!(status, 200, "an administrator can read /issues/:id");

    let one = dev
        .create_issue(CreateIssue {
            destination: &destination,
            title: "batch one",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("one");
    let two = dev
        .create_issue(CreateIssue {
            destination: &destination,
            title: "batch two",
            body: "body",
            label: "flakeradar",
        })
        .await
        .expect("two");
    let batch = [
        issue_ref(&destination, &one.issue_id, &one.key, &one.url),
        issue_ref(&destination, &two.issue_id, &two.key, &two.url),
        issue_ref(&destination, "999999", "#999999", ""),
    ];
    let outcomes = dev.read_states(&batch).await.expect("reads a batch");
    assert_eq!(outcomes.len(), 3);
    assert!(matches!(outcomes.first(), Some(IssueOutcome::Open(_))));
    assert!(matches!(outcomes.get(1), Some(IssueOutcome::Open(_))));
    assert!(matches!(
        outcomes.get(2),
        Some(IssueOutcome::NotFound {
            destination_readable: true
        })
    ));

    for (key, url) in [
        (Some(one.key.as_str()), None),
        (
            None,
            Some(format!(
                "{}/{destination}/-/issues/{}",
                real.base, one.issue_id
            )),
        ),
        (
            None,
            Some(format!(
                "{}/{destination}/-/work_items/{}",
                real.base, one.issue_id
            )),
        ),
    ] {
        let found = dev
            .find_issue(&destination, key, url.as_deref())
            .await
            .expect("finds by key or either URL form");
        assert_eq!(found.issue_id, one.issue_id);
        assert_eq!(found.key, one.key);
        assert_eq!(found.url, one.url);
        assert_eq!(found.state, IssueState::Open);
    }
    let suffix_tracker = Real::tracker(&suffix_base, &dev_token);
    assert_eq!(
        suffix_tracker
            .find_issue(&destination, Some(&one.key), None)
            .await
            .expect("the /api/v4 suffix builds the same web base")
            .url,
        one.url
    );

    let limits: TrackerLimits = dev.limits();
    assert_eq!(limits.title_max_chars, 255);
    assert_eq!(limits.body_max_chars, 1_048_576);
    assert_eq!(limits.state_batch, 100);
    let long_body = "a".repeat(1_048_576);
    let big = dev
        .create_issue(CreateIssue {
            destination: &destination,
            title: "maximum body",
            body: &long_body,
            label: "flakeradar",
        })
        .await
        .expect("GitLab accepts 1,048,576 characters");
    assert_eq!(big.key, format!("#{}", big.issue_id));
    let (status, _, body_error) = real
        .call(
            Method::POST,
            &format!("/api/v4/projects/{encoded}/issues"),
            Some(&dev_token),
            Some(json!({"title": "too long", "description": "a".repeat(1_048_577)})),
        )
        .await;
    assert_eq!(status, 400);
    assert!(
        body_error["message"]["description"]
            .as_array()
            .is_some_and(|errors| errors
                .iter()
                .any(|error| error.as_str().is_some_and(|text| text.contains("1 MiB")))),
        "{body_error}"
    );
    let (status, _, title_error) = real
        .call(
            Method::POST,
            &format!("/api/v4/projects/{encoded}/issues"),
            Some(&dev_token),
            Some(json!({"title": "t".repeat(256), "description": "x"})),
        )
        .await;
    assert_eq!(status, 400);
    assert!(
        title_error["message"]["title"]
            .as_array()
            .is_some_and(|errors| errors
                .iter()
                .any(|error| error.as_str().is_some_and(|text| text.contains("255")))),
        "{title_error}"
    );
    let long_label = "L".repeat(255);
    let labelled = real
        .admin(
            Method::POST,
            &format!("/api/v4/projects/{encoded}/issues"),
            Some(json!({"title": "long label", "labels": long_label})),
        )
        .await;
    assert_eq!(labelled["labels"], json!([long_label]));
    let too_long_label = "L".repeat(256);
    let unlabelled = real
        .admin(
            Method::POST,
            &format!("/api/v4/projects/{encoded}/issues"),
            Some(json!({"title": "too long label", "labels": too_long_label})),
        )
        .await;
    assert_eq!(unlabelled["labels"], json!([]));

    let limited_token = make_token(
        &real,
        &project_tokens,
        "rate-limited",
        &["api"],
        30,
        "2027-01-31",
    )
    .await;
    let (status, _, _) = real
        .call(
            Method::PUT,
            "/api/v4/application/settings",
            Some(&settings_token),
            Some(json!({
                "throttle_authenticated_api_enabled": true,
                "throttle_authenticated_api_requests_per_period": 2,
                "throttle_authenticated_api_period_in_seconds": 60,
            })),
        )
        .await;
    assert_eq!(status, 200, "the rate limit turns on");
    let limited = Real::tracker(&real.base, &limited_token);
    let first = limited.check_connection().await;
    let second = limited.check_connection().await;
    let third = limited.check_connection().await;
    let (disable_status, _, _) = real
        .call(
            Method::PUT,
            "/api/v4/application/settings",
            Some(&settings_token),
            Some(json!({"throttle_authenticated_api_enabled": false})),
        )
        .await;
    assert_eq!(disable_status, 200, "the rate limit turns off again");
    assert!(first.is_ok(), "the first request is under the limit");
    assert!(second.is_ok(), "the second request is under the limit");
    let error = third.expect_err("the third request is 429");
    assert_eq!(error.verdict, Verdict::RateLimited);
    assert_eq!(error.status, Some(429));
    assert_eq!(error.remaining.as_deref(), Some("0"));
    assert!(
        error
            .retry_after
            .is_some_and(|wait| wait <= std::time::Duration::from_secs(60)),
        "{error:?}"
    );
    assert!(
        error.detail.contains("429"),
        "the real 429 body is plain text: {}",
        error.detail
    );
}
