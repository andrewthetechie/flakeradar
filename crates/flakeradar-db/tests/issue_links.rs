//! The Issue link's remembered close and reopen window.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a query misbehaves"
)]

use std::collections::BTreeMap;

use chrono::TimeDelta;
use flakeradar_core::model::EntityKind;
use flakeradar_db::issue_links::{ReopenTarget, reopenable};
use flakeradar_db::trackers;
use flakeradar_test_support::{
    FIXTURE_INSTANT, TestDb, make_project, make_test_case, stamp, stamp_link,
};

/// A Test in its own Repo, its remembered close `age` before [`FIXTURE_INSTANT`],
/// and the Repo's current assignment.
async fn closed_ago(db: &TestDb, repo: &str, age: TimeDelta) -> (i32, ReopenTarget) {
    let project = make_project().repo(repo).create(db).await;
    let test = make_test_case(&project).create(db).await;
    stamp_link(
        db,
        EntityKind::Test,
        test.id,
        stamp().last_closed(7, (FIXTURE_INSTANT - age).fixed_offset()),
    )
    .await;
    let tracker_id = trackers::list_trackers(db.connection())
        .await
        .expect("trackers read")
        .into_iter()
        .find(|tracker| tracker.is_default)
        .expect("a default Tracker")
        .id;
    (
        test.id,
        ReopenTarget {
            tracker_id,
            destination: repo.to_owned(),
        },
    )
}

/// The window in days, as an age a close may have.
fn days(days: i64) -> TimeDelta {
    TimeDelta::days(days)
}

/// The id-to-target map for `pairs`.
fn targets(pairs: &[(i32, ReopenTarget)]) -> BTreeMap<i32, ReopenTarget> {
    pairs.iter().cloned().collect()
}

#[tokio::test]
async fn reopenable_answers_a_close_inside_the_window_and_drops_an_older_one() {
    let db = TestDb::new().await.expect("a test database");
    let one = closed_ago(&db, "acme/window", days(5)).await;
    let map = targets(&[one.clone()]);

    let inside = reopenable(db.connection(), EntityKind::Test, &map, 7, FIXTURE_INSTANT)
        .await
        .expect("the window answers");
    assert_eq!(
        inside.get(&one.0).map(|close| close.key.as_str()),
        Some("7"),
        "a close 5 days old is reopenable for 7 days"
    );

    let outside = reopenable(db.connection(), EntityKind::Test, &map, 3, FIXTURE_INSTANT)
        .await
        .expect("the window answers");
    assert!(
        outside.is_empty(),
        "a close 5 days old is not reopenable for 3 days"
    );
}

#[tokio::test]
async fn reopenable_drops_a_close_from_another_tracker_or_destination() {
    let db = TestDb::new().await.expect("a test database");
    let (test, target) = closed_ago(&db, "acme/window", days(5)).await;
    let mut wrong_destination = target.clone();
    wrong_destination.destination = "acme/other".to_owned();
    let mut wrong_tracker = target;
    wrong_tracker.tracker_id += 1;
    for wrong in [wrong_destination, wrong_tracker] {
        let map = targets(&[(test, wrong)]);
        let answer = reopenable(db.connection(), EntityKind::Test, &map, 7, FIXTURE_INSTANT)
            .await
            .expect("the window answers");
        assert!(answer.is_empty(), "a reassigned link is not reopened");
    }
}

#[tokio::test]
async fn reopenable_answers_an_empty_map_for_a_disabled_window_or_no_targets() {
    let db = TestDb::new().await.expect("a test database");
    let one = closed_ago(&db, "acme/off", days(5)).await;
    let map = targets(&[one]);

    for reopen_days in [0, -1, i64::MIN] {
        let off = reopenable(
            db.connection(),
            EntityKind::Test,
            &map,
            reopen_days,
            FIXTURE_INSTANT,
        )
        .await
        .expect("the disabled window answers");
        assert!(off.is_empty(), "{reopen_days} days files fresh");
    }
    let no_ids = reopenable(
        db.connection(),
        EntityKind::Test,
        &BTreeMap::new(),
        7,
        FIXTURE_INSTANT,
    )
    .await
    .expect("the empty read answers");
    assert!(no_ids.is_empty(), "no ids to ask about answers no reopens");
}

#[tokio::test]
async fn a_window_or_ids_nobody_asked_about_asks_the_database_nothing_at_all() {
    use sea_orm::ConnectionTrait as _;

    let db = TestDb::new().await.expect("a test database");
    let one = closed_ago(&db, "acme/silent", days(5)).await;
    db.connection()
        .execute_unprepared("ALTER TABLE issue_links RENAME TO issue_links_hidden")
        .await
        .expect("the table is hidden");

    let off = reopenable(
        db.connection(),
        EntityKind::Test,
        &targets(&[one.clone()]),
        0,
        FIXTURE_INSTANT,
    )
    .await
    .expect("a disabled window reads nothing");
    assert!(off.is_empty(), "a disabled window reopens nothing");

    let no_ids = reopenable(
        db.connection(),
        EntityKind::Test,
        &BTreeMap::new(),
        7,
        FIXTURE_INSTANT,
    )
    .await
    .expect("no ids read nothing");
    assert!(no_ids.is_empty(), "no ids reopens nothing");

    let unreadable = reopenable(
        db.connection(),
        EntityKind::Test,
        &targets(&[one]),
        7,
        FIXTURE_INSTANT,
    )
    .await;
    assert!(
        unreadable.is_err(),
        "the live read is what the missing table costs"
    );
}

#[tokio::test]
async fn reopenable_clamps_an_unrepresentable_window_and_keeps_the_edge_of_another() {
    let db = TestDb::new().await.expect("a test database");
    let widest = closed_ago(&db, "acme/clamped", days(5)).await;
    let edge = closed_ago(&db, "acme/edge", days(5)).await;
    let just_past = closed_ago(&db, "acme/past", days(5) + TimeDelta::seconds(1)).await;
    let at_once = closed_ago(&db, "acme/now", TimeDelta::zero()).await;

    let answer = reopenable(
        db.connection(),
        EntityKind::Test,
        &targets(&[widest.clone()]),
        i64::MAX,
        FIXTURE_INSTANT,
    )
    .await
    .expect("the clamped window answers");
    assert_eq!(
        answer.get(&widest.0).map(|close| close.key.as_str()),
        Some("7")
    );

    let admitted = reopenable(
        db.connection(),
        EntityKind::Test,
        &targets(&[edge.clone(), just_past, at_once.clone()]),
        5,
        FIXTURE_INSTANT,
    )
    .await
    .expect("the edge window answers");
    assert_eq!(
        admitted.keys().copied().collect::<Vec<_>>(),
        vec![edge.0.min(at_once.0), edge.0.max(at_once.0)],
        "the edge of the window reopens and a moment past it files fresh"
    );
}
