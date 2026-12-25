//! Pending plugin write keys: one per target and operation, cleared on settlement.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or database refusal misbehaves"
)]

use chrono::TimeDelta;
use flakeradar_core::model::EntityKind;
use flakeradar_db::issue_links::{IssueTarget, NewFiledLink, store_filed_link};
use flakeradar_db::tracker_write_keys::{
    IdempotencyKey, Operation, PENDING_CREATE_MAX_AGE_DAYS, clear_all_for_tracker,
    clear_for_target, clear_matching, key_for, pending_creates,
};
use flakeradar_db::trackers::{
    SealedCredential, TrackerPatch, replace_tracker_credential, update_tracker,
};
use flakeradar_test_support::{
    FIXTURE_INSTANT, TestDb, make_job, make_pipeline, make_project, make_test_case, make_tracker,
};
use sea_orm::{ConnectionTrait, DbBackend, Statement};

struct Fixture {
    test: IssueTarget,
    job: IssueTarget,
    tracker: i32,
}

async fn fixture(db: &TestDb) -> Fixture {
    let tracker = make_tracker().create(db).await.id;
    let project = make_project()
        .repo("acme/plugin")
        .project("default")
        .create(db)
        .await;
    let test = make_test_case(&project).create(db).await.id;
    let pipeline = make_pipeline()
        .repo("acme/plugin")
        .provider("gitlab")
        .create(db)
        .await;
    let job = make_job(&pipeline).create(db).await.id;
    Fixture {
        test: IssueTarget {
            entity: EntityKind::Test,
            entity_id: test,
        },
        job: IssueTarget {
            entity: EntityKind::Job,
            entity_id: job,
        },
        tracker,
    }
}

async fn keys_for(db: &TestDb, tracker_id: i32) -> i64 {
    let row = db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT count(*)::BIGINT AS value FROM tracker_write_keys WHERE tracker_id = $1",
            [sea_orm::Value::from(tracker_id)],
        ))
        .await
        .expect("the count reads")
        .expect("one row");
    row.try_get("", "value").expect("a count")
}

#[tokio::test]
async fn one_key_is_reused_until_the_target_tracker_destination_or_issue_changes() {
    let db = TestDb::new().await.expect("a test database");
    let fixture = fixture(&db).await;
    let other_tracker = make_tracker()
        .name("Other")
        .is_default(false)
        .create(&db)
        .await
        .id;
    let first = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("the first key writes");
    assert!(IdempotencyKey::from_wire(first.expose()).is_some());
    let again = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("the repeated key reads");
    assert_eq!(first, again, "the pending key survives a retry");

    for (tracker, destination, issue) in [
        (fixture.tracker, "ENG", ""),
        (fixture.tracker, "QA", "issue-1"),
        (other_tracker, "QA", ""),
    ] {
        let changed = key_for(
            db.connection(),
            fixture.test,
            Operation::Create,
            tracker,
            destination,
            issue,
            FIXTURE_INSTANT,
        )
        .await
        .expect("a changed write gets a key");
        assert_ne!(changed, first, "a changed write does not reuse the old key");
        let restored = key_for(
            db.connection(),
            fixture.test,
            Operation::Create,
            fixture.tracker,
            "QA",
            "",
            FIXTURE_INSTANT,
        )
        .await
        .expect("the old write keys again");
        assert_ne!(restored, changed, "the row holds one key at a time");
    }
}

#[tokio::test]
async fn and_job_keys_and_operations_are_independent() {
    let db = TestDb::new().await.expect("a test database");
    let fixture = fixture(&db).await;
    let test_key = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Test key");
    let job_key = key_for(
        db.connection(),
        fixture.job,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Job key");
    let note_key = key_for(
        db.connection(),
        fixture.test,
        Operation::NoteFixed,
        fixture.tracker,
        "QA",
        "issue-1",
        FIXTURE_INSTANT,
    )
    .await
    .expect("the note key");
    let reopen_key = key_for(
        db.connection(),
        fixture.test,
        Operation::ReopenComment,
        fixture.tracker,
        "QA",
        "issue-1",
        FIXTURE_INSTANT,
    )
    .await
    .expect("the reopen key");
    for key in [&job_key, &note_key, &reopen_key] {
        assert_ne!(key, &test_key, "each target and operation has its own key");
    }
    assert_eq!(keys_for(&db, fixture.tracker).await, 4);
}

#[tokio::test]
async fn clearing_matches_only_its_target_operation_and_key() {
    let db = TestDb::new().await.expect("a test database");
    let fixture = fixture(&db).await;
    let key = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("the key");
    let wrong_operation = Operation::NoteFixed;
    assert!(
        !clear_matching(db.connection(), fixture.test, wrong_operation, &key)
            .await
            .expect("the wrong operation clears nothing"),
        "another operation is not matched"
    );
    let wrong_target = IssueTarget {
        entity: EntityKind::Test,
        entity_id: fixture.test.entity_id + 1000,
    };
    assert!(
        !clear_matching(db.connection(), wrong_target, Operation::Create, &key)
            .await
            .expect("the wrong target clears nothing")
    );
    assert_eq!(keys_for(&db, fixture.tracker).await, 1);
    assert!(
        clear_matching(db.connection(), fixture.test, Operation::Create, &key)
            .await
            .expect("the matching key clears")
    );
    assert!(
        !clear_matching(db.connection(), fixture.test, Operation::Create, &key)
            .await
            .expect("a second clear matches nothing")
    );
    let fresh = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("a fresh key writes");
    assert_ne!(fresh, key, "a settled write gets a new key");
}

#[tokio::test]
async fn tracker_clear_removes_only_that_trackers_keys_and_cascades_remove_their_owner() {
    let db = TestDb::new().await.expect("a test database");
    let fixture = fixture(&db).await;
    let other = make_tracker()
        .name("Other")
        .is_default(false)
        .create(&db)
        .await
        .id;
    for (tracker, target, operation) in [
        (fixture.tracker, fixture.test, Operation::Create),
        (fixture.tracker, fixture.job, Operation::NoteFixed),
        (other, fixture.test, Operation::ReopenComment),
        (other, fixture.job, Operation::Create),
    ] {
        let _ = key_for(
            db.connection(),
            target,
            operation,
            tracker,
            "QA",
            "issue-1",
            FIXTURE_INSTANT,
        )
        .await
        .expect("a key");
    }
    assert_eq!(keys_for(&db, fixture.tracker).await, 2);
    assert_eq!(
        clear_all_for_tracker(db.connection(), fixture.tracker)
            .await
            .expect("clears"),
        2
    );
    assert_eq!(keys_for(&db, fixture.tracker).await, 0);
    assert_eq!(
        keys_for(&db, other).await,
        2,
        "another Tracker keeps its keys"
    );

    let _ = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("a Test key");
    db.connection()
        .execute_unprepared(&format!(
            "DELETE FROM test_cases WHERE id = {}",
            fixture.test.entity_id
        ))
        .await
        .expect("the Test deletes");
    assert_eq!(
        keys_for(&db, fixture.tracker).await,
        0,
        "Test delete cascades"
    );
    let _ = key_for(
        db.connection(),
        fixture.job,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("a Job key");
    db.connection()
        .execute_unprepared(&format!(
            "DELETE FROM trackers WHERE id = {}",
            fixture.tracker
        ))
        .await
        .expect("the Tracker deletes");
    assert_eq!(
        keys_for(&db, fixture.tracker).await,
        0,
        "Tracker delete cascades"
    );
}

#[tokio::test]
async fn pending_creates_answers_unlinked_targets_and_clear_for_target_answers() {
    let db = TestDb::new().await.expect("a test database");
    let fixture = fixture(&db).await;
    let project = make_project()
        .repo("acme/plugin")
        .project("other")
        .create(&db)
        .await;
    let unlinked_test = IssueTarget {
        entity: EntityKind::Test,
        entity_id: make_test_case(&project).create(&db).await.id,
    };
    let pipeline = make_pipeline()
        .repo("acme/plugin")
        .provider("gitlab")
        .name("other")
        .create(&db)
        .await;
    let unlinked_job = IssueTarget {
        entity: EntityKind::Job,
        entity_id: make_job(&pipeline).create(&db).await.id,
    };
    for target in [fixture.test, fixture.job, unlinked_test, unlinked_job] {
        let _ = key_for(
            db.connection(),
            target,
            Operation::Create,
            fixture.tracker,
            "QA",
            "",
            FIXTURE_INSTANT,
        )
        .await
        .expect("a pending create row");
    }
    for (target, issue) in [(fixture.test, "QA-1"), (fixture.job, "QA-2")] {
        store_filed_link(
            db.connection(),
            target,
            NewFiledLink {
                tracker_id: Some(fixture.tracker),
                destination: Some("QA".to_owned()),
                issue_id: issue.to_owned(),
                key: issue.to_owned(),
                url: format!("https://jira.example/browse/{issue}"),
            },
            FIXTURE_INSTANT,
        )
        .await
        .expect("the live link stores");
    }

    let answer = pending_creates(db.connection(), FIXTURE_INSTANT)
        .await
        .expect("pending creates read");
    assert_eq!(answer.len(), 2, "only the two unlinked targets answer");
    assert!(answer.contains(&unlinked_test));
    assert!(answer.contains(&unlinked_job));
    assert_eq!(
        keys_for(&db, fixture.tracker).await,
        2,
        "the linked targets' young rows were removed"
    );
    assert!(
        clear_for_target(db.connection(), unlinked_test, Operation::Create)
            .await
            .expect("the unlinked row clears")
    );
    assert!(
        !clear_for_target(db.connection(), unlinked_test, Operation::Create)
            .await
            .expect("a second clear matches nothing")
    );
}

#[tokio::test]
async fn pending_creates_skips_a_corrupt_row_with_no_target() {
    let db = TestDb::new().await.expect("a test database");
    let fixture = fixture(&db).await;
    db.connection()
        .execute_unprepared(
            "ALTER TABLE tracker_write_keys DROP CONSTRAINT ck_tracker_write_keys_target",
        )
        .await
        .expect("the target constraint drops");
    let _ = key_for(
        db.connection(),
        fixture.job,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("a valid Job pending create row");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO tracker_write_keys \
             (test_case_id, job_id, tracker_id, destination, operation, issue_id, \
              idempotency_key, created_at) \
             VALUES (NULL, NULL, {}, 'QA', 'create', '', 'corrupt-key', '{}')",
            fixture.tracker,
            FIXTURE_INSTANT.to_rfc3339(),
        ))
        .await
        .expect("the corrupt row inserts");

    let answer = pending_creates(db.connection(), FIXTURE_INSTANT)
        .await
        .expect("pending creates read");
    assert_eq!(
        answer,
        vec![fixture.job],
        "the row with neither target is skipped and the valid Job still answers"
    );
}

#[tokio::test]
async fn pending_creates_reads_only_rows_younger_than_the_age_bound() {
    let db = TestDb::new().await.expect("a test database");
    let fixture = fixture(&db).await;
    let project = make_project()
        .repo("acme/plugin")
        .project("boundary")
        .create(&db)
        .await;
    let boundary = IssueTarget {
        entity: EntityKind::Test,
        entity_id: make_test_case(&project).create(&db).await.id,
    };
    let current = FIXTURE_INSTANT;
    let young = current - TimeDelta::days(PENDING_CREATE_MAX_AGE_DAYS - 1);
    let boundary_time = current - TimeDelta::days(PENDING_CREATE_MAX_AGE_DAYS);
    let old = current - TimeDelta::days(PENDING_CREATE_MAX_AGE_DAYS + 1);
    for (target, created_at) in [
        (fixture.test, young),
        (boundary, boundary_time),
        (fixture.job, old),
    ] {
        let _ = key_for(
            db.connection(),
            target,
            Operation::Create,
            fixture.tracker,
            "QA",
            "",
            created_at,
        )
        .await
        .expect("a pending create row");
    }
    let answer = pending_creates(db.connection(), current)
        .await
        .expect("pending creates read");
    assert_eq!(answer, vec![fixture.test], "only the young row answers");
    assert_eq!(
        keys_for(&db, fixture.tracker).await,
        3,
        "old and boundary rows stay in the table"
    );
}

#[tokio::test]
async fn the_table_refuses_a_bad_target_operation_or_key() {
    let db = TestDb::new().await.expect("a test database");
    let fixture = fixture(&db).await;
    for sql in [
        format!(
            "INSERT INTO tracker_write_keys (test_case_id, job_id, tracker_id, destination, operation, issue_id, idempotency_key, created_at) VALUES ({}, {}, {}, 'QA', 'create', '', 'k1', now())",
            fixture.test.entity_id, fixture.job.entity_id, fixture.tracker
        ),
        format!(
            "INSERT INTO tracker_write_keys (test_case_id, tracker_id, destination, operation, issue_id, idempotency_key, created_at) VALUES ({}, {}, 'QA', 'bogus', '', 'k2', now())",
            fixture.test.entity_id, fixture.tracker
        ),
        format!(
            "INSERT INTO tracker_write_keys (test_case_id, tracker_id, destination, operation, issue_id, idempotency_key, created_at) VALUES ({}, {}, 'QA', 'create', '', '', now())",
            fixture.test.entity_id, fixture.tracker
        ),
        format!(
            "INSERT INTO tracker_write_keys (test_case_id, tracker_id, destination, operation, issue_id, idempotency_key, created_at) VALUES ({}, {}, 'QA', 'create', '', repeat('k', 201), now())",
            fixture.test.entity_id, fixture.tracker
        ),
    ] {
        assert!(
            db.connection().execute_unprepared(&sql).await.is_err(),
            "the constraint refuses {sql}"
        );
    }
    let _ = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("a good key writes");
    let duplicate = format!(
        "INSERT INTO tracker_write_keys (job_id, tracker_id, destination, operation, issue_id, idempotency_key, created_at) SELECT {}, {}, 'QA', 'create', '', idempotency_key, now() FROM tracker_write_keys",
        fixture.job.entity_id, fixture.tracker
    );
    db.connection()
        .execute_unprepared(&duplicate)
        .await
        .expect_err("the duplicate key is refused");
}

#[tokio::test]
async fn a_stored_key_that_breaks_its_rule_is_refused_without_logging_the_key() {
    let db = TestDb::new().await.expect("a test database");
    let fixture = fixture(&db).await;
    let _ = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("a pending key");
    let tampered = "tampered-secret-key/with-control";
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE tracker_write_keys SET idempotency_key = '{tampered}' WHERE tracker_id = {}",
            fixture.tracker
        ))
        .await
        .expect("the stored key is tampered");
    let error = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("a stored key that breaks its rule is refused");
    assert!(
        matches!(error, flakeradar_db::DbError::UnusableStoredValue { .. }),
        "{error}"
    );
    let rendered = error.to_string();
    assert!(
        rendered.contains("not a URL-safe value of at most 200 characters"),
        "{rendered}"
    );
    assert!(!rendered.contains(tampered), "{rendered}");
}

#[test]
fn keys_validate_their_wire_shape_and_never_debug_their_text() {
    for bad in ["", "a b", "a/b", "a\nb", &"x".repeat(201)] {
        assert!(
            IdempotencyKey::from_wire(bad).is_none(),
            "{bad:?} is refused"
        );
    }
    let key = IdempotencyKey::from_wire("V1St0G3tQ0RleU5vdGVz").expect("a valid key");
    assert_eq!(key.expose(), "V1St0G3tQ0RleU5vdGVz");
    assert!(!format!("{key:?}").contains(key.expose()));
}

#[tokio::test]
async fn changing_a_trackers_address_or_kind_clears_its_keys_but_replacing_its_credential_keeps_them()
 {
    let db = TestDb::new().await.expect("a test database");
    let fixture = fixture(&db).await;
    let _ = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("a pending key");
    let sealed = SealedCredential {
        key_id: "key".to_owned(),
        nonce: vec![1, 2, 3],
        ciphertext: vec![4, 5, 6],
    };
    assert!(
        replace_tracker_credential(db.connection(), fixture.tracker, &sealed, FIXTURE_INSTANT)
            .await
            .expect("the credential replaces")
    );
    assert_eq!(
        keys_for(&db, fixture.tracker).await,
        1,
        "replacing the credential keeps pending keys"
    );

    let same_address = TrackerPatch {
        address: Some("https://github.com/".to_owned()),
        ..TrackerPatch::default()
    };
    let updated = update_tracker(
        db.connection(),
        fixture.tracker,
        &same_address,
        FIXTURE_INSTANT,
    )
    .await
    .expect("the update answers")
    .expect("the Tracker exists");
    assert!(!updated.credential_cleared);
    assert_eq!(
        keys_for(&db, fixture.tracker).await,
        1,
        "writing the same address with a trailing slash keeps keys"
    );

    let new_address = TrackerPatch {
        address: Some("https://github.example".to_owned()),
        ..TrackerPatch::default()
    };
    let updated = update_tracker(
        db.connection(),
        fixture.tracker,
        &new_address,
        FIXTURE_INSTANT,
    )
    .await
    .expect("the update answers")
    .expect("the Tracker exists");
    assert!(updated.credential_cleared);
    assert_eq!(
        keys_for(&db, fixture.tracker).await,
        0,
        "an address change clears pending keys"
    );

    let _ = key_for(
        db.connection(),
        fixture.test,
        Operation::Create,
        fixture.tracker,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("another pending key");
    let new_kind = TrackerPatch {
        kind: Some(flakeradar_core::tracker::TrackerKind::Plugin),
        ..TrackerPatch::default()
    };
    let updated = update_tracker(db.connection(), fixture.tracker, &new_kind, FIXTURE_INSTANT)
        .await
        .expect("the update answers")
        .expect("the Tracker exists");
    assert!(updated.credential_cleared);
    assert_eq!(
        keys_for(&db, fixture.tracker).await,
        0,
        "a kind change clears pending keys"
    );
}
