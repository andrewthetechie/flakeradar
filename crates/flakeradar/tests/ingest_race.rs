//! Parallel first uploads to one new Repo and Project.
//!
//! Every upload must be stored once, with one Repo and one Project, and none may
//! answer 500 when the Repo or Project is created at the same time.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a first upload is refused"
)]

use axum::http::StatusCode;
use flakeradar_core::auth::AccessLevel;
use flakeradar_db::entities::{projects, reports, repos};
use flakeradar_test_support::{TestDb, app, make_junit, post, sign_in};
use sea_orm::{EntityTrait, PaginatorTrait as _};

#[tokio::test]
async fn parallel_first_uploads_store_every_report_once() {
    let db = TestDb::new().await.expect("a migrated test database");
    let token = sign_in(&db, AccessLevel::Write, None).token;
    let app = app(&db, &[]);
    let mut report_ids = Vec::new();
    for round in 0..5_u32 {
        let repo = format!("acme/race-{round}");
        let mut uploads = Vec::new();
        for upload in 0..8_u32 {
            let app = app.clone();
            let token = token.clone();
            let repo = repo.clone();
            let body = make_junit(&[(&format!("t-{round}-{upload}"), "passed")]);
            uploads.push(tokio::spawn(async move {
                let uri = format!(
                    "/api/ingest?repo={repo}&project=backend&commit_sha=sha-{round}-{upload}\
                     &ci_run_id=run-{round}-{upload}"
                );
                let reply = post(&app, &uri, &[("x-api-key", &token)], body).await;
                assert_eq!(
                    reply.status,
                    StatusCode::ACCEPTED,
                    "upload {upload} of round {round}: {}",
                    reply.text()
                );
                let answer = reply.json();
                assert_eq!(answer["duplicate"], false);
                answer["report_id"].as_i64().expect("an accepted Report id")
            }));
        }
        for upload in uploads {
            report_ids.push(upload.await.expect("the upload task finishes"));
        }
    }
    report_ids.sort_unstable();
    report_ids.dedup();
    assert_eq!(report_ids.len(), 40, "every upload stored one Report");
    assert_eq!(
        repos::Entity::find()
            .count(db.connection())
            .await
            .expect("a Repo count"),
        5
    );
    assert_eq!(
        projects::Entity::find()
            .count(db.connection())
            .await
            .expect("a Project count"),
        5
    );
    assert_eq!(
        reports::Entity::find()
            .count(db.connection())
            .await
            .expect("a Report count"),
        40
    );
}
