//! Tracker rows, Repo assignments and the refusals a stored value gets.
//!
//! A Tracker row is read without its credential, a Repo resolves its Tracker
//! and Destination through one rule, and a stored kind this version does not
//! know is reported rather than guessed.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or an assignment does not behave"
)]

use chrono::TimeDelta;
use flakeradar_core::tracker::{ForgeKind, TrackerKind};
use flakeradar_db::DbError;
use flakeradar_db::entities::repos;
use flakeradar_db::trackers::{self, AssignmentError, RepoForge, ResolveAssignmentError};
use flakeradar_test_support::{FIXTURE_INSTANT, TestDb, make_project, make_tracker};
use sea_orm::{
    ActiveModelTrait as _, ConnectionTrait as _, EntityTrait as _, IntoActiveModel as _, Set,
};

/// Reads one Repo's stored row.
async fn repo_row(db: &TestDb, id: i32) -> repos::Model {
    repos::Entity::find_by_id(id)
        .one(db.connection())
        .await
        .expect("the Repo reads")
        .expect("the Repo exists")
}

#[tokio::test]
async fn tracker_rows_list_every_field_and_record_success_and_error() {
    let db = TestDb::new().await.expect("a test database");
    let at = FIXTURE_INSTANT;
    let created = make_tracker()
        .name("Triage")
        .kind("gitlab")
        .address("https://gitlab.example")
        .default_destination("group/app")
        .is_default(false)
        .create(&db)
        .await;

    trackers::mark_tracker_error(db.connection(), created.id, at, "the server refused")
        .await
        .expect("an error is recorded");
    let listed = trackers::list_trackers(db.connection())
        .await
        .expect("the Tracker reads");
    assert_eq!(listed.len(), 1);
    let row = &listed[0];
    assert_eq!(row.id, created.id);
    assert_eq!(row.name, "Triage");
    assert_eq!(row.kind, TrackerKind::GitLab);
    assert_eq!(row.address, "https://gitlab.example");
    assert_eq!(row.issue_label, "flakeradar");
    assert_eq!(row.declined_label, "wontfix");
    assert_eq!(row.default_destination.as_deref(), Some("group/app"));
    assert!(row.enabled);
    assert!(!row.is_default);
    assert_eq!(row.last_success_at, None);
    assert_eq!(row.last_error_at, Some(at));
    assert_eq!(row.last_error.as_deref(), Some("the server refused"));

    let later = at + TimeDelta::seconds(5);
    trackers::mark_tracker_success(db.connection(), created.id, later)
        .await
        .expect("a success is recorded");
    let found = trackers::tracker_row(db.connection(), created.id)
        .await
        .expect("the Tracker reads")
        .expect("the Tracker exists");
    assert_eq!(found.last_success_at, Some(later));
    assert_eq!(found.last_error_at, Some(at));
    assert_eq!(found.last_error, None);

    assert_eq!(
        trackers::tracker_row(db.connection(), created.id + 999)
            .await
            .expect("a missing Tracker reads as none"),
        None
    );
}

#[tokio::test]
async fn ensure_default_github_tracker_refuses_a_taken_name() {
    let db = TestDb::new().await.expect("a test database");
    make_tracker()
        .name("GitHub")
        .is_default(false)
        .create(&db)
        .await;
    let error = trackers::ensure_default_github_tracker(db.connection(), FIXTURE_INSTANT)
        .await
        .expect_err("the name GitHub is taken by a non-default row");
    assert!(
        matches!(
            error,
            DbError::Database(sea_orm::DbErr::RecordNotFound(ref message))
                if message == "the default Tracker was not created"
        ),
        "{error}"
    );
    let listed = trackers::list_trackers(db.connection())
        .await
        .expect("the Tracker reads");
    assert_eq!(listed.len(), 1, "no second Tracker was inserted");
    assert!(!listed[0].is_default);
}

#[tokio::test]
async fn assignments_answer_each_repo_choice_and_its_forge() {
    let db = TestDb::new().await.expect("a test database");
    let default = make_tracker().create(&db).await;
    let plugin = make_tracker()
        .name("Triage")
        .kind("plugin")
        .address("https://triage.example")
        .default_destination("QA")
        .is_default(false)
        .create(&db)
        .await;
    let manual = make_project().repo("acme/manual").create(&db).await;
    let repo = repo_row(&db, manual.repo_id).await;
    let mut update = repo.into_active_model();
    update.use_default_tracker = Set(false);
    update.tracker_id = Set(Some(plugin.id));
    update.destination = Set(Some("QA-2".to_owned()));
    update.forge_kind = Set(Some("gitlab".to_owned()));
    update.forge_address = Set(Some("gitlab.example".to_owned()));
    update
        .update(db.connection())
        .await
        .expect("the Repo selects the plugin Tracker");
    make_project().repo("acme/default").create(&db).await;
    let none = make_project().repo("acme/none").create(&db).await;
    let repo = repo_row(&db, none.repo_id).await;
    let mut update = repo.into_active_model();
    update.use_default_tracker = Set(false);
    update.tracker_id = Set(None);
    update
        .update(db.connection())
        .await
        .expect("the Repo selects no Tracker");

    let names = [
        "acme/manual".to_owned(),
        "acme/default".to_owned(),
        "acme/none".to_owned(),
    ];
    let assignments = trackers::assignments_for_repos(db.connection(), &names)
        .await
        .expect("the assignments read");
    assert_eq!(assignments.len(), 3);

    let manual = &assignments["acme/manual"];
    assert_eq!(manual.tracker.as_ref().map(|row| row.id), Some(plugin.id));
    assert_eq!(manual.destination.as_deref(), Some("QA-2"));
    assert!(!manual.uses_default);
    assert_eq!(
        manual.forge,
        Some(RepoForge {
            kind: ForgeKind::GitLab,
            address: "gitlab.example".to_owned(),
        })
    );

    let defaulted = &assignments["acme/default"];
    assert_eq!(
        defaulted.tracker.as_ref().map(|row| row.id),
        Some(default.id)
    );
    assert!(defaulted.uses_default);
    assert_eq!(defaulted.destination, None);
    assert_eq!(defaulted.forge, None);

    let unassigned = &assignments["acme/none"];
    assert!(unassigned.tracker.is_none());
    assert!(!unassigned.uses_default);
    assert_eq!(unassigned.forge, None);

    let empty = trackers::assignments_for_repos(db.connection(), &[])
        .await
        .expect("an empty list asks nothing");
    assert!(empty.is_empty());
}

#[tokio::test]
async fn a_stored_tracker_kind_this_version_does_not_know_is_reported() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = make_tracker().is_default(false).create(&db).await;
    db.connection()
        .execute_unprepared("ALTER TABLE trackers DROP CONSTRAINT ck_trackers_kind")
        .await
        .expect("the constraint is dropped to store a drifted value");
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE trackers SET kind = 'jira' WHERE id = {}",
            tracker.id
        ))
        .await
        .expect("the drifted kind writes");
    for error in [
        trackers::list_trackers(db.connection())
            .await
            .expect_err("the list reports it"),
        trackers::tracker_row(db.connection(), tracker.id)
            .await
            .expect_err("the single read reports it"),
    ] {
        assert!(
            matches!(
                &error,
                DbError::UnusableStoredValue { column, what, detail }
                    if *column == "trackers.kind"
                        && *what == "a Tracker kind"
                        && detail == "jira"
            ),
            "{error}"
        );
    }
}

#[tokio::test]
async fn a_stored_forge_kind_this_version_does_not_know_is_reported() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().repo("acme/drift").create(&db).await;
    db.connection()
        .execute_unprepared("ALTER TABLE repos DROP CONSTRAINT ck_repos_forge_kind")
        .await
        .expect("the constraint is dropped to store a drifted value");
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE repos SET forge_kind = 'bitbucket', forge_address = 'bitbucket.example' \
             WHERE id = {}",
            project.repo_id
        ))
        .await
        .expect("the drifted Forge writes");
    let error = trackers::assignments_for_repos(db.connection(), &["acme/drift".to_owned()])
        .await
        .expect_err("the assignment reports it");
    assert!(
        matches!(
            &error,
            DbError::UnusableStoredValue { column, what, detail }
                if *column == "repos.forge_kind"
                    && *what == "a Forge kind"
                    && detail == "bitbucket"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn a_default_plugin_tracker_uses_its_destination_and_refuses_without_one() {
    let db = TestDb::new().await.expect("a test database");
    let plugin = make_tracker()
        .name("Triage")
        .kind("plugin")
        .address("https://triage.example")
        .is_default(true)
        .create(&db)
        .await;
    make_project().repo("acme/plugin").create(&db).await;

    let error = trackers::resolve_assignment(db.connection(), "acme/plugin", FIXTURE_INSTANT)
        .await
        .expect_err("a plugin Tracker without a Destination is refused");
    assert!(
        matches!(
            error,
            ResolveAssignmentError::Refused(AssignmentError::MissingDestination)
        ),
        "{error}"
    );

    db.connection()
        .execute_unprepared(&format!(
            "UPDATE trackers SET default_destination = 'QA' WHERE id = {}",
            plugin.id
        ))
        .await
        .expect("the plugin Destination writes");
    let (tracker, destination) =
        trackers::resolve_assignment(db.connection(), "acme/plugin", FIXTURE_INSTANT)
            .await
            .expect("the plugin Tracker resolves");
    assert_eq!(tracker.id, plugin.id);
    assert_eq!(destination, "QA");
}

#[tokio::test]
async fn a_repo_using_the_default_gets_a_github_tracker_at_its_own_repo() {
    let db = TestDb::new().await.expect("a test database");
    make_project().repo("acme/default").create(&db).await;
    let (tracker, destination) =
        trackers::resolve_assignment(db.connection(), "acme/default", FIXTURE_INSTANT)
            .await
            .expect("the default Tracker is created");
    assert_eq!(tracker.kind, TrackerKind::GitHub);
    assert!(tracker.is_default);
    assert_eq!(destination, "acme/default");
}
