//! The REST client's own tests: what an answer classifies as, and what a token does.

// Rust guideline compliant 2026-07-21

use std::time::Duration;

use flakeradar::settings::Secret;
use flakeradar::trackers as github;
use flakeradar::trackers::Api;
use flakeradar::trackers::http::{Http, HttpError, RESPONSE_LIMIT_BYTES};
use flakeradar_test_support::{TestDb, Unanswered};
use reqwest::Method;
use serde_json::json;
use wiremock::MockServer;

use crate::support::{
    CapturedLog, Loopback, TOKEN, api, close_issues_after_removal_with_token, gh_settings,
    mount_close, requested_paths,
};

#[test]
fn an_issue_state_reason_that_is_not_text_reads_as_none() {
    let answer = github::Answer::new(
        200,
        wiremock::http::HeaderMap::new(),
        json!({"state": "closed", "state_reason": 42}).to_string(),
    );
    assert_eq!(answer.state_reason(), None);
    assert_eq!(answer.issue_state().as_deref(), Some("closed"));
}

#[test]
fn an_api_never_prints_its_token() {
    let api =
        Api::new(Secret::new(TOKEN), "https://api.github.com").expect("the HTTP client builds");
    let debug = format!("{api:?}");
    assert!(debug.contains("https://api.github.com"), "{debug}");
    assert!(
        !debug.contains(TOKEN),
        "the Debug line redacts the token: {debug}"
    );
}

#[test]
fn a_failed_client_build_is_an_error_at_construction() {
    let error = Api::with_client_build(Secret::new(TOKEN), "https://api.github.com", || {
        Err(anyhow::anyhow!("the TLS backend did not initialize"))
    })
    .expect_err("a failed build is an error, not a client without its timeout");
    assert_eq!(
        format!("{error:#}"),
        "building the GitHub HTTP client: the TLS backend did not initialize",
        "the error carries the builder's own"
    );
}

#[tokio::test]
async fn a_token_the_header_cannot_carry_goes_out_with_no_credentials() {
    let server = MockServer::start().await;
    mount_close(&server, 123, 201, false).await;
    mount_close(&server, 123, 200, true).await;
    let db = TestDb::new().await.expect("a test database");
    // A newline cannot be part of a header value, so `Bearer <token>` is no
    // header at all: the request still goes out, carrying no credentials.
    let settings = gh_settings(&[]);

    let logged = CapturedLog::during(close_issues_after_removal_with_token(
        db.connection(),
        &settings,
        &api(&server),
        Some("tok\nen"),
        "acme/app",
        &[123],
    ))
    .await;

    let requests = server
        .received_requests()
        .await
        .expect("the stub records requests");
    assert_eq!(
        requested_paths(&server).await,
        vec![
            "/repos/acme/app/issues/123/comments".to_owned(),
            "/repos/acme/app/issues/123".to_owned(),
        ],
        "an unrepresentable token does not stop the request"
    );
    assert!(
        requests
            .first()
            .is_some_and(|request| request.headers.get("authorization").is_none()),
        "the request carries no authorization header"
    );
    // Not a log scrape: that a credential never reaches a log line is the rule this
    // test exists for, so the line is the outcome and not a proxy for one.
    assert!(
        !logged.contains("tok"),
        "a token never reaches a log line: {logged}"
    );
}

#[test]
fn an_echoing_answer_debug_omits_its_body_and_token() {
    let answer = github::Answer::new(
        401,
        reqwest::header::HeaderMap::new(),
        format!("Authorization: Bearer {TOKEN}"),
    );
    let debug = format!("{answer:?}");
    assert!(!debug.contains(TOKEN), "{debug}");
}

#[tokio::test]
async fn a_call_that_never_answers_ends_at_the_fifteen_second_deadline() {
    let endpoint = Unanswered::start().await;
    let http = Http::new().expect("the HTTP client builds");
    let url = format!("{}/never", endpoint.base);
    let call =
        tokio::spawn(async move { http.send(Method::GET, &url, Some(TOKEN), &[], None).await });
    endpoint.arrived().await;
    tokio::time::pause();
    assert!(
        !call.is_finished(),
        "the held answer keeps the call open until the deadline"
    );
    tokio::time::advance(Duration::from_secs(16)).await;
    let error = call
        .await
        .expect("the call task joins")
        .expect_err("the deadline ends the call");
    assert!(
        matches!(&error, HttpError::Transport(detail) if detail.contains("timed out")),
        "{error}"
    );
}

#[tokio::test]
async fn a_chunked_body_over_the_cap_is_refused_without_a_content_length() {
    let chunk = "x".repeat(RESPONSE_LIMIT_BYTES + 1);
    let answer = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\
         Connection: close\r\n\r\n{:x}\r\n{chunk}\r\n0\r\n\r\n",
        chunk.len()
    );
    let loopback = Loopback::answering(answer).await;
    let http = Http::new().expect("the HTTP client builds");
    let error = http
        .send(
            Method::GET,
            &format!("{}/chunked", loopback.base),
            Some(TOKEN),
            &[],
            None,
        )
        .await
        .expect_err("a chunked body over the cap is refused");
    assert!(matches!(error, HttpError::TooLarge), "{error}");
}

#[test]
fn the_remaining_rate_limit_is_the_header_or_unknown() {
    // The log line a rate limit leaves carries this text, so it reads the header
    // when GitHub sent one and says "unknown" when it did not.
    let answer = |headers: &[(&str, &str)]| {
        let mut map = reqwest::header::HeaderMap::new();
        for (name, value) in headers {
            map.insert(
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).expect("a header name"),
                reqwest::header::HeaderValue::from_str(value).expect("a header value"),
            );
        }
        github::Answer::new(403, map, String::new())
    };

    assert_eq!(
        answer(&[("x-ratelimit-remaining", "42")]).remaining_text(),
        "42"
    );
    assert_eq!(answer(&[]).remaining_text(), "unknown");
}

#[tokio::test]
async fn a_rate_limit_classifies_only_throttling() {
    use reqwest::header::HeaderMap;

    let answer = |status: u16, headers: &[(&str, &str)], text: &str| {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.insert(
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).expect("a header name"),
                reqwest::header::HeaderValue::from_str(value).expect("a header value"),
            );
        }
        github::Answer::new(status, map, text.to_owned())
    };

    assert!(answer(429, &[], "").rate_limited());
    assert!(answer(403, &[("x-ratelimit-remaining", "0")], "{}").rate_limited());
    assert!(answer(403, &[("retry-after", "60")], "{}").rate_limited());
    assert!(
        answer(
            403,
            &[],
            r#"{"message": "You have exceeded a secondary rate limit"}"#
        )
        .rate_limited()
    );
    assert!(
        answer(
            403,
            &[],
            r#"{"message": "You have exceeded a Secondary Rate Limit"}"#
        )
        .rate_limited()
    );
    assert!(
        !answer(
            403,
            &[],
            r#"{"message": "Resource not accessible by personal access token"}"#
        )
        .rate_limited(),
        "a permission 403 is not throttling"
    );
    assert!(!answer(403, &[], "{}").rate_limited());
    assert!(
        !answer(403, &[], "<html>Gateway</html>").rate_limited(),
        "a non-JSON body must not raise"
    );
    assert!(!answer(403, &[], "[1, 2]").rate_limited());
    assert!(!answer(403, &[], "null").rate_limited());
    assert!(!answer(404, &[], "{}").rate_limited());
    assert!(!answer(410, &[], "{}").rate_limited());
    assert!(!answer(201, &[], r#"{"number": 5}"#).rate_limited());
}
