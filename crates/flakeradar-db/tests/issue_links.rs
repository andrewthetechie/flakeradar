//! The Issue link's reopen window: which remembered closes [`reopenable`] still
//! answers, read from the `github_issue_last_closed_*` columns.
//!
//! The filer asks this module rather than reading the columns itself, so the
//! window — and the disabled window that files fresh — is decided here.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a query misbehaves"
)]

use std::collections::BTreeMap;

use chrono::TimeDelta;
use flakeradar_core::model::EntityKind;
use flakeradar_db::issue_links::reopenable;
use flakeradar_test_support::{
    FIXTURE_INSTANT, TestDb, make_project, make_test_case, stamp, stamp_link,
};

/// A Test in its own Repo whose remembered close is `age` before [`FIXTURE_INSTANT`].
async fn closed_ago(db: &TestDb, repo: &str, age: TimeDelta) -> i32 {
    let project = make_project().repo(repo).create(db).await;
    let test = make_test_case(&project).create(db).await;
    stamp_link(
        db,
        EntityKind::Test,
        test.id,
        stamp().last_closed(7, (FIXTURE_INSTANT - age).fixed_offset()),
    )
    .await;
    test.id
}

/// The window in days, as an age a close may have.
fn days(days: i64) -> TimeDelta {
    TimeDelta::days(days)
}

#[tokio::test]
async fn reopenable_answers_a_close_inside_the_window_and_drops_an_older_one() {
    let db = TestDb::new().await.expect("a test database");
    let test = closed_ago(&db, "acme/window", days(5)).await;

    let inside = reopenable(
        db.connection(),
        EntityKind::Test,
        &[test],
        7,
        FIXTURE_INSTANT,
    )
    .await
    .expect("the window answers");
    assert_eq!(
        inside,
        BTreeMap::from([(test, 7)]),
        "a close 5 days old is reopenable for 7 days"
    );

    let outside = reopenable(
        db.connection(),
        EntityKind::Test,
        &[test],
        3,
        FIXTURE_INSTANT,
    )
    .await
    .expect("the window answers");
    assert!(
        outside.is_empty(),
        "a close 5 days old is not reopenable for 3 days"
    );
}

#[tokio::test]
async fn reopenable_answers_an_empty_map_for_a_disabled_window_or_no_ids() {
    let db = TestDb::new().await.expect("a test database");
    let test = closed_ago(&db, "acme/off", days(5)).await;

    for reopen_days in [0, -1, i64::MIN] {
        let off = reopenable(
            db.connection(),
            EntityKind::Test,
            &[test],
            reopen_days,
            FIXTURE_INSTANT,
        )
        .await
        .expect("the disabled window answers");
        assert!(
            off.is_empty(),
            "{reopen_days} days files fresh, exactly as 0 does"
        );
    }

    let no_ids = reopenable(db.connection(), EntityKind::Test, &[], 7, FIXTURE_INSTANT)
        .await
        .expect("the empty read answers");
    assert!(no_ids.is_empty(), "no ids to ask about answers no reopens");
}

#[tokio::test]
async fn a_window_or_ids_nobody_asked_about_asks_the_database_nothing_at_all() {
    use sea_orm::ConnectionTrait as _;

    let db = TestDb::new().await.expect("a test database");
    let test = closed_ago(&db, "acme/silent", days(5)).await;
    for statement in [
        "ALTER TABLE test_cases DROP COLUMN github_issue_last_closed_number",
        "ALTER TABLE test_cases DROP COLUMN github_issue_last_closed_at",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the column is dropped");
    }

    // The guard runs before the read, so a window nobody asked for survives a
    // schema the read could not answer: it files fresh without looking.
    let off = reopenable(
        db.connection(),
        EntityKind::Test,
        &[test],
        0,
        FIXTURE_INSTANT,
    )
    .await
    .expect("a disabled window reads nothing");
    assert!(off.is_empty(), "a disabled window reopens nothing");

    // An empty id list is answered without a query, for the same reason: the
    // read lists no row to look up, so the unreadable schema stays unread too.
    let no_ids = reopenable(db.connection(), EntityKind::Test, &[], 7, FIXTURE_INSTANT)
        .await
        .expect("no ids read nothing");
    assert!(no_ids.is_empty(), "no ids reopens nothing");

    let unreadable = reopenable(
        db.connection(),
        EntityKind::Test,
        &[test],
        7,
        FIXTURE_INSTANT,
    )
    .await;
    assert!(
        unreadable.is_err(),
        "the same read with a live window is what the missing column costs"
    );
}

#[tokio::test]
async fn reopenable_clamps_an_unrepresentable_window_and_keeps_the_edge_of_another() {
    let db = TestDb::new().await.expect("a test database");
    let widest = closed_ago(&db, "acme/clamped", days(5)).await;
    let edge = closed_ago(&db, "acme/edge", days(5)).await;
    let just_past = closed_ago(&db, "acme/past", days(5) + TimeDelta::seconds(1)).await;
    let at_once = closed_ago(&db, "acme/now", TimeDelta::zero()).await;

    // The window the settings can carry but `TimeDelta` cannot: it reopens
    // instead of panicking, which is what a setting that large meant.
    let answer = reopenable(
        db.connection(),
        EntityKind::Test,
        &[widest],
        i64::MAX,
        FIXTURE_INSTANT,
    )
    .await
    .expect("the clamped window answers");
    assert_eq!(answer, BTreeMap::from([(widest, 7)]));

    // A close exactly `reopen_days` old is still inside the window, one a moment
    // older is not, and one at the clock itself always is.
    let admitted = reopenable(
        db.connection(),
        EntityKind::Test,
        &[edge, just_past, at_once],
        5,
        FIXTURE_INSTANT,
    )
    .await
    .expect("the edge window answers");
    assert_eq!(
        admitted,
        BTreeMap::from([(edge, 7), (at_once, 7)]),
        "the edge of the window reopens and a moment past it files fresh"
    );
}
