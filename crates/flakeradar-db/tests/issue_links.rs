//! The Issue link's remembered close and reopen window.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails loudly when a query misbehaves"
)]

use std::collections::BTreeMap;

use chrono::TimeDelta;
use flakeradar_core::auth::Caller;
use flakeradar_core::model::EntityKind;
use flakeradar_core::tracker::{IssueState, TrackerKind};
use flakeradar_db::entities::repos;
use flakeradar_db::issue_links::{
    Check, IssueLinkError, IssueTarget, LinkError, LinkIssue, LinkedOut, NewFiledLink,
    ReopenTarget, StoreFiled, link_context, link_issue, link_issue_found, link_of as active_link,
    record_check, reopenable, store_filed_link,
};
use flakeradar_db::reads::{ReadSettings, Scope, get_test};
use flakeradar_db::trackers::{self, AssignmentError, ResolveAssignmentError};
use flakeradar_test_support::{
    FIXTURE_INSTANT, TestDb, ensure_test_default_tracker, link_of, make_project, make_test_case,
    make_tracker, stamp, stamp_link,
};
use sea_orm::ConnectionTrait as _;
use sea_orm::{ActiveModelTrait as _, EntityTrait as _, IntoActiveModel as _, Set};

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
    let map = targets(std::slice::from_ref(&one));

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
        &targets(std::slice::from_ref(&one)),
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
        &targets(std::slice::from_ref(&widest)),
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

/// One Test in `acme/app`, ready for a filed-link store to target.
async fn stored_test(db: &TestDb) -> i32 {
    let _ = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let project = make_project()
        .repo("acme/app")
        .project("default")
        .create(db)
        .await;
    make_test_case(&project)
        .name("test_total")
        .classname("tests.test_cart")
        .create(db)
        .await
        .id
}

#[tokio::test]
async fn store_filed_link_answers_already_linked_when_a_live_link_is_there() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    stamp_link(
        &db,
        EntityKind::Test,
        test,
        stamp().number_filed_elsewhere(7),
    )
    .await;

    let outcome = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink::from_number(8),
        FIXTURE_INSTANT,
    )
    .await
    .expect("the store answers");
    assert_eq!(outcome, StoreFiled::AlreadyLinked);
    assert_eq!(
        link_of(&db, EntityKind::Test, test).await.number,
        Some(7),
        "a live link is left alone"
    );
}

#[tokio::test]
async fn store_filed_link_answers_entity_gone_when_the_row_is_missing() {
    let db = TestDb::new().await.expect("a test database");
    let outcome = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: 999_999,
        },
        NewFiledLink::from_number(8),
        FIXTURE_INSTANT,
    )
    .await
    .expect("the store answers");
    assert_eq!(outcome, StoreFiled::EntityGone);
}

#[tokio::test]
async fn store_filed_link_answers_entity_gone_when_the_row_vanishes_before_insert() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    for statement in [
        format!(
            "CREATE FUNCTION drop_inserted_test() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN DELETE FROM test_cases WHERE id = {test}; RETURN NEW; END; $$"
        ),
        "CREATE TRIGGER drop_inserted_test BEFORE INSERT ON issue_links \
         FOR EACH ROW EXECUTE FUNCTION drop_inserted_test()"
            .to_owned(),
    ] {
        db.connection()
            .execute_unprepared(statement.as_str())
            .await
            .expect("the vanish trigger installs");
    }

    let outcome = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink::from_number(8),
        FIXTURE_INSTANT,
    )
    .await
    .expect("the store answers");
    assert_eq!(outcome, StoreFiled::EntityGone);
}

#[tokio::test]
async fn store_filed_link_answers_tracker_gone_when_the_tracker_vanishes_before_insert() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    for statement in [
        format!(
            "CREATE FUNCTION drop_inserted_tracker() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN DELETE FROM trackers WHERE id = {tracker_id}; RETURN NEW; END; $$"
        ),
        "CREATE TRIGGER drop_inserted_tracker BEFORE INSERT ON issue_links \
         FOR EACH ROW EXECUTE FUNCTION drop_inserted_tracker()"
            .to_owned(),
    ] {
        db.connection()
            .execute_unprepared(statement.as_str())
            .await
            .expect("the vanish trigger installs");
    }

    let outcome = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink::from_number(8),
        FIXTURE_INSTANT,
    )
    .await
    .expect("the store answers");
    assert_eq!(outcome, StoreFiled::TrackerGone);
}

#[tokio::test]
async fn resolve_assignment_refuses_a_repo_that_uses_no_tracker() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/no-tracker")
        .project("default")
        .create(&db)
        .await;
    let repo = repos::Entity::find_by_id(project.repo_id)
        .one(db.connection())
        .await
        .expect("the Repo reads")
        .expect("the Repo exists");
    let mut update = repo.into_active_model();
    update.use_default_tracker = Set(false);
    update
        .update(db.connection())
        .await
        .expect("the Repo uses no Tracker");

    let error = trackers::resolve_assignment(db.connection(), "acme/no-tracker", FIXTURE_INSTANT)
        .await
        .expect_err("a Repo with no Tracker is refused");
    assert!(
        matches!(
            error,
            ResolveAssignmentError::Refused(AssignmentError::NoTracker)
        ),
        "{error}"
    );
}

#[tokio::test]
async fn resolve_assignment_refuses_a_default_repo_when_no_default_tracker_exists() {
    let db = TestDb::new().await.expect("a test database");
    make_project()
        .repo("acme/no-default")
        .project("default")
        .create(&db)
        .await;
    let error = trackers::resolve_assignment(db.connection(), "acme/no-default", FIXTURE_INSTANT)
        .await
        .expect_err("a Repo using the default with none set is refused");
    assert!(
        matches!(
            error,
            ResolveAssignmentError::Refused(AssignmentError::NoDefaultTracker)
        ),
        "{error}"
    );
    assert!(
        trackers::list_trackers(db.connection())
            .await
            .expect("trackers read")
            .is_empty(),
        "resolving never creates a Tracker"
    );
}

#[tokio::test]
async fn resolve_assignment_refuses_a_plugin_tracker_without_a_destination() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = make_tracker()
        .name("Triage")
        .kind("plugin")
        .is_default(false)
        .create(&db)
        .await;
    let project = make_project()
        .repo("acme/plugin")
        .project("default")
        .create(&db)
        .await;
    let repo = repos::Entity::find_by_id(project.repo_id)
        .one(db.connection())
        .await
        .expect("the Repo reads")
        .expect("the Repo exists");
    let mut update = repo.into_active_model();
    update.use_default_tracker = Set(false);
    update.tracker_id = Set(Some(tracker.id));
    update
        .update(db.connection())
        .await
        .expect("the Repo selects the plugin Tracker");

    let error = trackers::resolve_assignment(db.connection(), "acme/plugin", FIXTURE_INSTANT)
        .await
        .expect_err("a plugin Tracker needs a Destination");
    assert!(
        matches!(
            error,
            ResolveAssignmentError::Refused(AssignmentError::MissingDestination)
        ),
        "{error}"
    );
}

#[tokio::test]
async fn resolve_assignment_refuses_an_unknown_repo() {
    let db = TestDb::new().await.expect("a test database");
    let error = trackers::resolve_assignment(db.connection(), "acme/missing", FIXTURE_INSTANT)
        .await
        .expect_err("an unknown Repo is refused");
    assert!(
        matches!(
            error,
            ResolveAssignmentError::Refused(AssignmentError::RepoNotFound(ref repo))
                if repo == "acme/missing"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn store_filed_link_refuses_when_no_default_tracker_exists() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/no-default")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&project)
        .name("test_total")
        .classname("tests.test_cart")
        .create(&db)
        .await
        .id;
    let outcome = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink::from_number(1),
        FIXTURE_INSTANT,
    )
    .await;
    assert!(outcome.is_err(), "no Tracker is created implicitly");
    assert_eq!(
        trackers::list_trackers(db.connection())
            .await
            .expect("trackers read")
            .len(),
        0,
        "no Tracker row is created"
    );
}

#[tokio::test]
async fn link_of_reads_a_live_link_and_reports_unusable_stored_values() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    let target = IssueTarget {
        entity: EntityKind::Test,
        entity_id: test,
    };
    assert_eq!(
        active_link(db.connection(), target)
            .await
            .expect("the read answers"),
        None
    );
    stamp_link(&db, EntityKind::Test, test, stamp().number(12)).await;
    let link = active_link(db.connection(), target)
        .await
        .expect("the read answers")
        .expect("the link exists");
    assert_eq!(link.tracker_kind, TrackerKind::GitHub);
    assert_eq!(link.destination, "acme/app");
    assert_eq!(link.issue_id, "12");
    assert_eq!(link.key, "12");
    assert_eq!(link.url, "https://github.com/acme/app/issues/12");
    assert_eq!(link.state, IssueState::Open);
    assert!(link.filed);

    db.connection()
        .execute_unprepared("ALTER TABLE issue_links DROP CONSTRAINT ck_issue_links_state")
        .await
        .expect("the constraint drops");
    db.connection()
        .execute_unprepared("UPDATE issue_links SET state = 'weird'")
        .await
        .expect("the drifted state writes");
    let error = active_link(db.connection(), target)
        .await
        .expect_err("an unknown state is reported");
    assert!(
        matches!(
            error,
            flakeradar_db::DbError::UnusableStoredValue { column, what, ref detail }
                if column == "issue_links.state"
                    && what == "an Issue link state"
                    && detail == "weird"
        ),
        "{error}"
    );

    let db = TestDb::new().await.expect("a second test database");
    let test = stored_test(&db).await;
    stamp_link(&db, EntityKind::Test, test, stamp().number(12)).await;
    db.connection()
        .execute_unprepared("ALTER TABLE trackers DROP CONSTRAINT ck_trackers_kind")
        .await
        .expect("the constraint drops");
    db.connection()
        .execute_unprepared("UPDATE trackers SET kind = 'jira'")
        .await
        .expect("the drifted kind writes");
    let error = active_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
    )
    .await
    .expect_err("an unknown Tracker kind is reported");
    assert!(
        matches!(
            error,
            flakeradar_db::DbError::UnusableStoredValue { column, what, ref detail }
                if column == "trackers.kind"
                    && what == "a Tracker kind"
                    && detail == "jira"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn answers_report_unusable_tracker_kind_and_link_state() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    let settings = ReadSettings::default();
    let scope = Scope::for_access(flakeradar_core::auth::Scope::all());
    stamp_link(&db, EntityKind::Test, test, stamp().number(12)).await;
    db.connection()
        .execute_unprepared("ALTER TABLE trackers DROP CONSTRAINT ck_trackers_kind")
        .await
        .expect("the constraint drops");
    db.connection()
        .execute_unprepared("UPDATE trackers SET kind = 'jira'")
        .await
        .expect("the drifted kind writes");
    let error = get_test(db.connection(), &scope, i64::from(test), &settings, 10)
        .await
        .expect_err("an unknown Tracker kind is reported");
    assert!(
        matches!(
            error,
            flakeradar_db::DbError::UnusableStoredValue { column, what, ref detail }
                if column == "trackers.kind"
                    && what == "a Tracker kind"
                    && detail == "jira"
        ),
        "{error}"
    );

    let db = TestDb::new().await.expect("a second test database");
    let test = stored_test(&db).await;
    stamp_link(&db, EntityKind::Test, test, stamp().number(12)).await;
    db.connection()
        .execute_unprepared("ALTER TABLE issue_links DROP CONSTRAINT ck_issue_links_state")
        .await
        .expect("the constraint drops");
    db.connection()
        .execute_unprepared("UPDATE issue_links SET state = 'weird'")
        .await
        .expect("the drifted state writes");
    let error = get_test(db.connection(), &scope, i64::from(test), &settings, 10)
        .await
        .expect_err("an unknown Issue link state is reported");
    assert!(
        matches!(
            error,
            flakeradar_db::DbError::UnusableStoredValue { column, what, ref detail }
                if column == "issue_links.state"
                    && what == "an Issue link state"
                    && detail == "weird"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn store_filed_link_resolves_its_tracker_and_takes_an_explicit_url() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let outcome = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: None,
            issue_id: "41".to_owned(),
            key: "41".to_owned(),
            url: String::new(),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the store answers");
    assert_eq!(outcome, StoreFiled::Stored);
    let link = active_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
    )
    .await
    .expect("the link reads")
    .expect("the link exists");
    assert_eq!(link.tracker_id, tracker_id);
    assert_eq!(link.destination, "acme/app");
    assert_eq!(
        link.url, "https://github.com/acme/app/issues/41",
        "an empty URL builds the GitHub URL"
    );

    let db = TestDb::new().await.expect("a second test database");
    let test = stored_test(&db).await;
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    let explicit = "https://github.com/acme/elsewhere/issues/8";
    let outcome = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink {
            tracker_id: Some(tracker_id),
            destination: Some("acme/elsewhere".to_owned()),
            issue_id: "8".to_owned(),
            key: "8".to_owned(),
            url: explicit.to_owned(),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the store answers");
    assert_eq!(outcome, StoreFiled::Stored);
    let link = active_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
    )
    .await
    .expect("the link reads")
    .expect("the link exists");
    assert_eq!(link.destination, "acme/elsewhere");
    assert_eq!(link.url, explicit, "an explicit URL is stored as given");
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test stages the missing Tracker, a refusal, a schema loss and a failed write"
)]
async fn store_filed_link_reports_a_missing_tracker_as_gone_and_write_failures() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    let missing = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink {
            tracker_id: Some(999_999),
            destination: None,
            issue_id: "5".to_owned(),
            key: "5".to_owned(),
            url: String::new(),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("a missing Tracker answers");
    assert_eq!(missing, StoreFiled::TrackerGone);

    let db = TestDb::new().await.expect("a second test database");
    let project = make_project()
        .repo("acme/none")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&project).create(&db).await.id;
    let repo = repos::Entity::find_by_id(project.repo_id)
        .one(db.connection())
        .await
        .expect("the Repo reads")
        .expect("the Repo exists");
    let mut update = repo.into_active_model();
    update.use_default_tracker = Set(false);
    update.tracker_id = Set(None);
    update
        .update(db.connection())
        .await
        .expect("the Repo uses no Tracker");
    let refused = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink::from_number(5),
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("a Repo without a Tracker is refused");
    assert!(
        matches!(
            refused,
            flakeradar_db::DbError::Database(sea_orm::DbErr::RecordNotFound(ref message))
                if message == "the Repo uses no Tracker"
        ),
        "{refused}"
    );

    let db = TestDb::new().await.expect("a third test database");
    let test = stored_test(&db).await;
    db.connection()
        .execute_unprepared("DROP TABLE trackers CASCADE")
        .await
        .expect("the Tracker table drops");
    let failed = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink::from_number(5),
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("a database failure is reported");
    assert!(
        matches!(failed, flakeradar_db::DbError::Database(_)),
        "{failed}"
    );

    let db = TestDb::new().await.expect("a fourth test database");
    let test = stored_test(&db).await;
    for statement in [
        "CREATE FUNCTION fail_link_store() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'the link store is broken'; END; $$ LANGUAGE plpgsql",
        "CREATE TRIGGER fail_link_store BEFORE INSERT ON issue_links \
         FOR EACH ROW EXECUTE FUNCTION fail_link_store()",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the failing trigger installs");
    }
    let failed = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink::from_number(5),
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("a non-foreign-key write failure is reported");
    assert!(
        matches!(failed, flakeradar_db::DbError::Database(_)),
        "{failed}"
    );
}

#[tokio::test]
async fn a_foreign_key_failure_from_an_unknown_constraint_is_a_database_error() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    for statement in [
        "CREATE FUNCTION fail_unknown_fk() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'foreign key constraint from an unknown constraint'; END; $$ \
         LANGUAGE plpgsql",
        "CREATE TRIGGER fail_unknown_fk BEFORE INSERT ON issue_links \
         FOR EACH ROW EXECUTE FUNCTION fail_unknown_fk()",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the trigger installs");
    }
    let failed = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink::from_number(5),
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("an unknown foreign-key failure is not a vanished row");
    assert!(
        matches!(failed, flakeradar_db::DbError::Database(_)),
        "{failed}"
    );
}

#[tokio::test]
async fn a_sqlstate_fk_failure_without_a_known_constraint_is_a_database_error() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    for statement in [
        "CREATE FUNCTION fail_sqlstate_fk() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION '23503 from an unknown constraint' USING ERRCODE = '23503'; END; $$ \
         LANGUAGE plpgsql",
        "CREATE TRIGGER fail_sqlstate_fk BEFORE INSERT ON issue_links \
         FOR EACH ROW EXECUTE FUNCTION fail_sqlstate_fk()",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the trigger installs");
    }
    let failed = store_filed_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        NewFiledLink::from_number(5),
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("a SQLSTATE foreign-key failure with no known constraint is reported");
    assert!(
        matches!(failed, flakeradar_db::DbError::Database(_)),
        "{failed}"
    );
}

#[tokio::test]
async fn record_check_moves_a_link_to_another_destination_and_issue() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    let tracker_id = ensure_test_default_tracker(db.connection())
        .await
        .expect("the default Tracker exists");
    stamp_link(&db, EntityKind::Test, test, stamp().number(12)).await;
    let at = FIXTURE_INSTANT + TimeDelta::minutes(3);
    let moved = record_check(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        tracker_id,
        "12",
        Check::Moved {
            destination: "acme/moved".to_owned(),
            issue_id: "99".to_owned(),
            key: "99".to_owned(),
            url: "https://github.com/acme/moved/issues/99".to_owned(),
            state: IssueState::Open,
        },
        at,
    )
    .await
    .expect("the move writes");
    assert!(moved, "the moved row is updated");
    let link = active_link(
        db.connection(),
        IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
    )
    .await
    .expect("the link reads")
    .expect("the link exists");
    assert_eq!(link.destination, "acme/moved");
    assert_eq!(link.issue_id, "99");
    assert_eq!(link.key, "99");
    assert_eq!(link.url, "https://github.com/acme/moved/issues/99");
    assert_eq!(link.state, IssueState::Open);
    assert_eq!(link.checked_at, Some(at));
}

#[tokio::test]
async fn a_candidate_read_reports_a_resolution_database_error() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    db.connection()
        .execute_unprepared("DROP TABLE trackers CASCADE")
        .await
        .expect("the Tracker table drops");
    let gate = flakeradar_db::filing::FilingGate::new(0.0, 0, 0, None);
    let error = flakeradar_db::filing::test_candidates(
        db.connection(),
        &[test],
        &gate,
        50,
        FIXTURE_INSTANT.fixed_offset(),
    )
    .await
    .expect_err("the failed resolution is reported");
    assert!(
        matches!(error, flakeradar_db::DbError::Database(_)),
        "{error}"
    );
}

/// Links through the engine as the CLI, in `access`.
async fn link_number(
    db: &TestDb,
    access: &flakeradar_core::auth::Scope,
    test: i32,
    number: i64,
    url: Option<&str>,
    replace: bool,
) -> Result<LinkedOut, LinkError> {
    link_issue(
        db.connection(),
        access,
        &Caller::cli(),
        None,
        EntityKind::Test,
        i64::from(test),
        number,
        url,
        replace,
        &ReadSettings::default(),
    )
    .await
}

/// The refusal a link answered.
fn refusal(result: Result<LinkedOut, LinkError>) -> IssueLinkError {
    match result.expect_err("the link is refused") {
        LinkError::Refused(refused) => refused,
        LinkError::Database(error) => panic!("a database failure: {error}"),
    }
}

/// Runs each statement, failing the test on the first that does not.
async fn run(db: &TestDb, statements: &[&str]) {
    for statement in statements {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the statement runs");
    }
}

#[tokio::test]
async fn a_numeric_link_refuses_a_url_that_is_not_its_issue_and_an_unseen_repo() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    let all = flakeradar_core::auth::Scope::all();

    for url in [
        "https://github.com/acme/app/issues/13",
        "https://github.com/other/app/issues/12",
        "https://evil.example/acme/app/issues/12",
        "https://github.com/acme/app/-/work_items/12",
    ] {
        let refused = refusal(link_number(&db, &all, test, 12, Some(url), false).await);
        assert!(
            matches!(&refused, IssueLinkError::NotLinkable(detail)
                if detail.starts_with("url must be https://github.com/acme/app/issues/12")),
            "{url}: {refused:?}"
        );
    }

    let other = flakeradar_core::auth::Scope::from_parts(false, ["other/repo".to_owned()])
        .expect("a Repo list");
    let refused = refusal(link_number(&db, &other, test, 12, None, false).await);
    assert!(
        matches!(refused, IssueLinkError::NotFound(_)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_gitlab_conflict_names_the_stored_key_once() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    let all = flakeradar_core::auth::Scope::all();
    run(
        &db,
        &["UPDATE trackers SET kind = 'gitlab', address = 'https://gitlab.com'"],
    )
    .await;
    let url = "https://gitlab.com/acme/app/-/work_items/12";
    link_number(&db, &all, test, 12, Some(url), false)
        .await
        .expect("a work item url names the issue");
    let refused = refusal(link_number(&db, &all, test, 13, None, false).await);
    assert!(
        matches!(&refused, IssueLinkError::Conflict(detail)
            if detail == "Test already links issue #12; pass replace=true to replace it"),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_found_issue_that_is_incomplete_or_elsewhere_is_not_stored() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    let whole = LinkIssue {
        destination: "acme/app".to_owned(),
        issue_id: "12".to_owned(),
        key: "12".to_owned(),
        url: "https://github.com/acme/app/issues/12".to_owned(),
    };
    let broken: [fn(&mut LinkIssue); 5] = [
        |link| link.destination = " ".to_owned(),
        |link| link.destination = "other/repo".to_owned(),
        |link| link.issue_id = " ".to_owned(),
        |link| link.key = String::new(),
        |link| link.url = String::new(),
    ];
    for spoil in broken {
        let mut link = whole.clone();
        spoil(&mut link);
        let result = link_issue_found(
            db.connection(),
            &flakeradar_core::auth::Scope::all(),
            &Caller::cli(),
            None,
            EntityKind::Test,
            i64::from(test),
            link.clone(),
            false,
            &ReadSettings::default(),
        )
        .await;
        let refused = refusal(result);
        assert!(
            matches!(&refused, IssueLinkError::NotLinkable(detail)
                if detail.starts_with("the issue must be in the Repo itself")),
            "{link:?}: {refused:?}"
        );
    }
    assert_eq!(
        active_link(
            db.connection(),
            IssueTarget {
                entity: EntityKind::Test,
                entity_id: test
            }
        )
        .await
        .expect("the read answers"),
        None
    );
}

#[tokio::test]
async fn a_numeric_link_reports_why_the_repo_cannot_take_it() {
    let all = flakeradar_core::auth::Scope::all();
    for (change, expected) in [
        (
            "UPDATE trackers SET enabled = false",
            "the Repo's Tracker is disabled",
        ),
        (
            "UPDATE repos SET use_default_tracker = false, tracker_id = NULL",
            "the Repo uses no Tracker",
        ),
    ] {
        let db = TestDb::new().await.expect("a test database");
        let test = stored_test(&db).await;
        run(&db, &[change]).await;
        let refused = refusal(link_number(&db, &all, test, 12, None, false).await);
        assert_eq!(refused.detail(), expected);
    }

    // A stored value nothing can read is a failure, not a refusal.
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    run(
        &db,
        &[
            "ALTER TABLE trackers DROP CONSTRAINT ck_trackers_kind",
            "UPDATE trackers SET kind = 'jira'",
        ],
    )
    .await;
    let written = link_number(&db, &all, test, 12, None, false).await;
    let read = link_context(
        db.connection(),
        &all,
        EntityKind::Test,
        i64::from(test),
        FIXTURE_INSTANT,
    )
    .await;
    for error in [written.err(), read.err()] {
        assert!(matches!(error, Some(LinkError::Database(_))), "{error:?}");
    }
}

#[tokio::test]
async fn a_repo_that_vanishes_during_the_link_context_read_is_not_found() {
    let db = TestDb::new().await.expect("a test database");
    let test = stored_test(&db).await;
    run(
        &db,
        &[
            "CREATE SCHEMA shadow",
            "CREATE VIEW shadow.repos AS SELECT * FROM public.repos \
             WHERE current_query() NOT LIKE '%LEFT JOIN trackers%'",
        ],
    )
    .await;
    let shadow = sea_orm::Database::connect(format!(
        "{}?options=-c%20search_path%3Dshadow%2Cpublic",
        db.url()
    ))
    .await
    .expect("the shadow connection opens");
    let error = link_context(
        &shadow,
        &flakeradar_core::auth::Scope::all(),
        EntityKind::Test,
        i64::from(test),
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("the Repo is gone");
    assert!(
        matches!(&error, LinkError::Refused(IssueLinkError::NotFound(_))),
        "{error:?}"
    );
}
