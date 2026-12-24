//! Tracker rows, credentials, Repo assignments and cascade counts.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or the statement it checks fails"
)]

use chrono::TimeDelta;
use flakeradar_core::tracker::{ForgeKind, ForgeSource, TrackerKind};
use flakeradar_db::DbError;
use flakeradar_db::entities::repos;
use flakeradar_db::trackers::{
    self, AssignmentError, NewTracker, RepoAssignmentChoice, RepoForge, ResolveAssignmentError,
    SealedCredential, TrackerError, TrackerHealth, TrackerPatch,
};
use flakeradar_test_support::{
    FIXTURE_INSTANT, TestDb, make_pipeline, make_project, make_test_case, make_tracker,
};
use sea_orm::{
    ActiveModelTrait as _, ConnectionTrait as _, DbBackend, EntityTrait as _, IntoActiveModel as _,
    Set, Statement, TransactionTrait as _, Value,
};

fn sealed() -> SealedCredential {
    SealedCredential {
        key_id: "0123456789abcdef".to_owned(),
        nonce: vec![1; 12],
        ciphertext: vec![2; 24],
    }
}

fn github(name: &str, is_default: bool, credential: Option<SealedCredential>) -> NewTracker {
    NewTracker {
        name: name.to_owned(),
        kind: TrackerKind::GitHub,
        address: "https://github.com".to_owned(),
        issue_label: "flakeradar".to_owned(),
        declined_label: "wontfix".to_owned(),
        default_destination: None,
        enabled: true,
        is_default,
        credential,
    }
}

async fn insert(db: &TestDb, tracker: &NewTracker) -> i32 {
    let id = trackers::reserve_tracker_id(db.connection())
        .await
        .expect("an id is reserved");
    trackers::insert_tracker(db.connection(), id, tracker, FIXTURE_INSTANT)
        .await
        .expect("the Tracker inserts")
        .id
}

#[tokio::test]
async fn a_credential_round_trips_and_debug_hides_its_bytes() {
    let db = TestDb::new().await.expect("a test database");
    let credential = sealed();
    let debug = format!("{credential:?}");
    assert!(!debug.contains("0123456789abcdef"), "{debug}");
    assert!(!debug.contains("[1, 1, 1"), "{debug}");
    assert!(!debug.contains("[2, 2, 2"), "{debug}");
    let id = insert(&db, &github("GitHub", true, Some(credential.clone()))).await;
    assert_eq!(
        trackers::tracker_credential(db.connection(), id)
            .await
            .expect("the credential reads"),
        Some(credential)
    );
}

#[tokio::test]
async fn changing_the_address_path_or_kind_clears_the_credential() {
    let db = TestDb::new().await.expect("a test database");
    let id = insert(&db, &github("GitHub", true, Some(sealed()))).await;
    let path_patch = TrackerPatch {
        address: Some("https://example.test/github".to_owned()),
        ..TrackerPatch::default()
    };
    let updated = trackers::update_tracker(db.connection(), id, &path_patch, FIXTURE_INSTANT)
        .await
        .expect("the update answers")
        .expect("the Tracker exists");
    assert_eq!(updated.row.address, "https://example.test/github");
    assert!(updated.credential_cleared);
    assert!(
        trackers::tracker_credential(db.connection(), id)
            .await
            .expect("the columns read")
            .is_none(),
        "a path change clears the credential"
    );

    let id = insert(&db, &github("Second", false, Some(sealed()))).await;
    let kind_patch = TrackerPatch {
        kind: Some(TrackerKind::GitLab),
        ..TrackerPatch::default()
    };
    let updated = trackers::update_tracker(db.connection(), id, &kind_patch, FIXTURE_INSTANT)
        .await
        .expect("the update answers")
        .expect("the Tracker exists");
    assert_eq!(updated.row.kind, TrackerKind::GitLab);
    assert!(updated.credential_cleared);
    assert!(
        trackers::tracker_credential(db.connection(), id)
            .await
            .expect("the columns read")
            .is_none()
    );
}

#[tokio::test]
async fn rewriting_only_a_trailing_slash_keeps_the_credential() {
    let db = TestDb::new().await.expect("a test database");
    let id = insert(&db, &github("GitHub", true, Some(sealed()))).await;
    let patch = TrackerPatch {
        address: Some("https://github.com/".to_owned()),
        ..TrackerPatch::default()
    };
    let updated = trackers::update_tracker(db.connection(), id, &patch, FIXTURE_INSTANT)
        .await
        .expect("the update answers")
        .expect("the Tracker exists");
    assert!(!updated.credential_cleared);
    assert!(
        trackers::tracker_credential(db.connection(), id)
            .await
            .expect("the columns read")
            .is_some()
    );
}

#[tokio::test]
async fn replacing_a_credential_keeps_the_row_and_sets_the_new_columns() {
    let db = TestDb::new().await.expect("a test database");
    let id = insert(&db, &github("GitHub", true, None)).await;
    let replacement = sealed();
    assert!(
        trackers::replace_tracker_credential(db.connection(), id, &replacement, FIXTURE_INSTANT)
            .await
            .expect("the replace answers")
    );
    assert_eq!(
        trackers::tracker_credential(db.connection(), id)
            .await
            .expect("the credential reads"),
        Some(replacement)
    );
    assert!(
        !trackers::replace_tracker_credential(db.connection(), 999_999, &sealed(), FIXTURE_INSTANT)
            .await
            .expect("the replace answers")
    );
}

#[tokio::test]
async fn a_second_default_clears_the_previous_and_a_duplicate_name_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let first = insert(&db, &github("GitHub", true, None)).await;
    let second = insert(&db, &github("Other", true, None)).await;
    let all = trackers::list_trackers(db.connection())
        .await
        .expect("trackers read");
    assert_eq!(all.len(), 2);
    assert!(
        !all.iter()
            .find(|t| t.id == first)
            .expect("first")
            .is_default
    );
    assert!(
        all.iter()
            .find(|t| t.id == second)
            .expect("second")
            .is_default
    );

    let patch = TrackerPatch {
        is_default: Some(true),
        ..TrackerPatch::default()
    };
    trackers::update_tracker(db.connection(), first, &patch, FIXTURE_INSTANT)
        .await
        .expect("the update answers")
        .expect("the Tracker exists");
    let all = trackers::list_trackers(db.connection())
        .await
        .expect("trackers read");
    assert!(
        all.iter()
            .find(|t| t.id == first)
            .expect("first")
            .is_default
    );
    assert!(
        !all.iter()
            .find(|t| t.id == second)
            .expect("second")
            .is_default
    );

    let error = insert_result(&db, &github("GitHub", false, None)).await;
    assert!(matches!(error, TrackerError::DuplicateName(_)), "{error}");
}

async fn insert_result(db: &TestDb, tracker: &NewTracker) -> TrackerError {
    let id = trackers::reserve_tracker_id(db.connection())
        .await
        .expect("an id is reserved");
    trackers::insert_tracker(db.connection(), id, tracker, FIXTURE_INSTANT)
        .await
        .expect_err("the duplicate name is refused")
}

#[tokio::test]
async fn counts_and_delete_cascade_links_closes_and_repo_assignment() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = insert(&db, &github("GitHub", true, None)).await;
    let project = make_project()
        .repo("acme/app")
        .project("default")
        .create(&db)
        .await;
    let test = make_test_case(&project).create(&db).await;
    let closed_test = make_test_case(&project).name("closed").create(&db).await;
    trackers::assign_repo(
        db.connection(),
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(tracker),
            destination: Some("acme/triage".to_owned()),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the Repo assignment stores");

    for (test_id, issue_id, state, closed_at) in [
        (test.id, "1", "open", None),
        (closed_test.id, "2", "closed", Some(FIXTURE_INSTANT)),
    ] {
        db.connection()
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "INSERT INTO issue_links (test_case_id, tracker_id, destination, issue_id, \
                 key, url, state, closed_at) VALUES ($1, $2, 'acme/triage', $3, $3, \
                 'https://github.com/acme/triage/issues/1', $4, $5)",
                [
                    Value::from(test_id),
                    Value::from(tracker),
                    Value::from(issue_id),
                    Value::from(state),
                    closed_at.map_or_else(
                        || Value::from(None::<chrono::DateTime<chrono::Utc>>),
                        Value::from,
                    ),
                ],
            ))
            .await
            .expect("the link inserts");
    }
    let counts = trackers::tracker_counts(db.connection(), tracker)
        .await
        .expect("the counts read")
        .expect("the Tracker exists");
    assert_eq!(counts.live_links, 1);
    assert_eq!(counts.assigned_repos, 1);
    let listed = trackers::list_trackers_with_counts(db.connection())
        .await
        .expect("the list reads");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1, counts);

    let deleted = trackers::delete_tracker(db.connection(), tracker)
        .await
        .expect("the delete answers")
        .expect("the Tracker existed");
    assert_eq!(deleted.id, tracker);
    assert!(
        trackers::delete_tracker(db.connection(), tracker)
            .await
            .expect("the delete answers")
            .is_none()
    );
    let repo = repos::Entity::find()
        .one(db.connection())
        .await
        .expect("the Repo reads")
        .expect("the Repo exists");
    assert_eq!(repo.tracker_id, None);
    assert!(
        !repo.use_default_tracker,
        "a deleted named Tracker leaves none"
    );
    let link_count: i64 = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT count(*) AS count FROM issue_links".to_owned(),
        ))
        .await
        .expect("the count reads")
        .expect("count answers")
        .try_get("", "count")
        .expect("a count");
    assert_eq!(link_count, 0);
}

#[tokio::test]
async fn repo_assignments_list_every_repo_in_name_order_and_assign_stores_a_choice() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = insert(&db, &github("GitHub", false, None)).await;
    for repo in ["acme/two", "acme/one"] {
        make_project()
            .repo(repo)
            .project("default")
            .create(&db)
            .await;
    }
    let assigned = trackers::assign_repo(
        db.connection(),
        "acme/one",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(tracker),
            destination: Some("acme/triage".to_owned()),
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the assignment stores");
    assert_eq!(assigned.repo, "acme/one");
    assert_eq!(assigned.tracker.as_ref().map(|t| t.id), Some(tracker));
    assert_eq!(assigned.destination.as_deref(), Some("acme/triage"));
    assert!(!assigned.uses_default);

    let all = trackers::repo_assignments_all(db.connection())
        .await
        .expect("the assignments read");
    assert_eq!(
        all.iter().map(|a| a.repo.as_str()).collect::<Vec<_>>(),
        vec!["acme/one", "acme/two"]
    );
    assert!(all[0].forge.is_none(), "a newly created Repo sets no Forge");

    let missing = trackers::assign_repo(
        db.connection(),
        "acme/missing",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: None,
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("an unknown Repo is refused");
    assert!(matches!(missing, TrackerError::NotFound(_)));
    let missing_tracker = trackers::assign_repo(
        db.connection(),
        "acme/two",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(999_999),
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("an unknown Tracker is refused");
    assert!(matches!(missing_tracker, TrackerError::NotFound(_)));
}

#[tokio::test]
async fn a_manual_forge_sets_clears_and_canonicalizes_the_legacy_github_host() {
    let db = TestDb::new().await.expect("a test database");
    make_project()
        .repo("acme/app")
        .project("default")
        .create(&db)
        .await;
    let legacy_project = make_project()
        .repo("acme/legacy")
        .project("default")
        .create(&db)
        .await;
    make_project()
        .repo("acme/bare")
        .project("default")
        .create(&db)
        .await;

    let forge = RepoForge {
        kind: ForgeKind::GitLab,
        address: "https://gitlab.example".to_owned(),
    };
    trackers::set_repo_forge(db.connection(), "acme/app", Some(&forge))
        .await
        .expect("the Forge stores");
    let legacy = repo_row(&db, legacy_project.repo_id).await;
    let mut update = legacy.into_active_model();
    update.forge_kind = Set(Some("github".to_owned()));
    update.forge_address = Set(Some("github.com".to_owned()));
    update
        .update(db.connection())
        .await
        .expect("the legacy Forge row writes");
    let bare_id: i32 = db
        .connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT id FROM repos WHERE name = 'acme/bare'".to_owned(),
        ))
        .await
        .expect("the Repo reads")
        .expect("the Repo exists")
        .try_get("", "id")
        .expect("an id");
    let bare = repo_row(&db, bare_id).await;
    let mut update = bare.into_active_model();
    update.forge_kind = Set(Some("gitlab".to_owned()));
    update.forge_address = Set(Some("gitlab.example".to_owned()));
    update
        .update(db.connection())
        .await
        .expect("the bare non-legacy Forge row writes");

    let names = [
        "acme/app".to_owned(),
        "acme/legacy".to_owned(),
        "acme/bare".to_owned(),
    ];
    let assignments = trackers::assignments_for_repos(db.connection(), &names)
        .await
        .expect("the assignments read");
    assert_eq!(
        assignments["acme/app"].forge,
        Some(RepoForge {
            kind: ForgeKind::GitLab,
            address: "https://gitlab.example".to_owned(),
        })
    );
    assert_eq!(
        assignments["acme/legacy"].forge,
        Some(RepoForge {
            kind: ForgeKind::GitHub,
            address: "https://github.com".to_owned(),
        })
    );
    assert_eq!(
        assignments["acme/bare"].forge,
        Some(RepoForge {
            kind: ForgeKind::GitLab,
            address: "gitlab.example".to_owned(),
        })
    );

    trackers::set_repo_forge(db.connection(), "acme/app", None)
        .await
        .expect("the Forge clears");
    let mut assignments = trackers::assignments_for_repos(db.connection(), &names)
        .await
        .expect("the assignments read");
    assert_eq!(
        assignments.remove("acme/app").expect("the Repo").forge,
        None
    );

    let missing = trackers::set_repo_forge(db.connection(), "acme/missing", None)
        .await
        .expect_err("an unknown Repo is refused");
    assert!(matches!(missing, TrackerError::NotFound(_)));
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test walks every Forge precedence step and its refusal"
)]
async fn source_forges_prefer_manual_then_tracker_then_a_github_pipeline() {
    let db = TestDb::new().await.expect("a test database");
    for repo in [
        "acme/manual",
        "acme/manual-upload",
        "acme/disabled",
        "acme/upload",
        "acme/upload-pipeline",
        "acme/plugin",
        "acme/plugin-upload",
        "acme/plugin-github",
        "acme/pipeline",
        "acme/other-pipeline",
        "acme/none",
    ] {
        make_project()
            .repo(repo)
            .project("default")
            .create(&db)
            .await;
    }
    let gitlab = make_tracker()
        .name("Team GitLab")
        .kind("gitlab")
        .address("https://gitlab.example/api/v4")
        .is_default(false)
        .create(&db)
        .await;
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE trackers SET enabled = false WHERE id = {}",
            gitlab.id
        ))
        .await
        .expect("the Tracker disables");
    let plugin = make_tracker()
        .name("Jira")
        .kind("plugin")
        .address("https://jira.example")
        .default_destination("QA")
        .is_default(false)
        .create(&db)
        .await;
    for (repo, tracker_id) in [
        ("acme/manual", gitlab.id),
        ("acme/disabled", gitlab.id),
        ("acme/plugin", plugin.id),
        ("acme/plugin-github", plugin.id),
    ] {
        trackers::assign_repo(
            db.connection(),
            repo,
            &RepoAssignmentChoice {
                use_default_tracker: false,
                tracker_id: Some(tracker_id),
                destination: None,
            },
            FIXTURE_INSTANT,
        )
        .await
        .expect("the assignment stores");
    }
    trackers::set_repo_forge(
        db.connection(),
        "acme/manual",
        Some(&RepoForge {
            kind: ForgeKind::Forgejo,
            address: "https://codeberg.org".to_owned(),
        }),
    )
    .await
    .expect("the manual Forge stores");
    for statement in [
        "UPDATE repos SET upload_forge_kind = 'gitlab', \
         upload_forge_address = 'https://gitlab.example' WHERE name = 'acme/manual-upload'",
        "UPDATE repos SET upload_forge_kind = 'forgejo', \
         upload_forge_address = 'https://codeberg.org' WHERE name = 'acme/disabled'",
        "UPDATE repos SET upload_forge_kind = 'gitlab', \
         upload_forge_address = 'https://gitlab.example' WHERE name = 'acme/upload'",
        "UPDATE repos SET upload_forge_kind = 'gitlab', \
         upload_forge_address = 'https://gitlab.example' WHERE name = 'acme/upload-pipeline'",
        "UPDATE repos SET upload_forge_kind = 'forgejo', \
         upload_forge_address = 'https://codeberg.org' WHERE name = 'acme/plugin-upload'",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the upload Forge writes");
    }
    trackers::assign_repo(
        db.connection(),
        "acme/manual-upload",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: None,
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the assignment stores");
    trackers::set_repo_forge(
        db.connection(),
        "acme/manual-upload",
        Some(&RepoForge {
            kind: ForgeKind::GitHub,
            address: "https://github.com".to_owned(),
        }),
    )
    .await
    .expect("the manual Forge stores");
    trackers::assign_repo(
        db.connection(),
        "acme/plugin-upload",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(plugin.id),
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the plugin assignment stores");
    make_pipeline()
        .repo("acme/plugin-github")
        .provider("github")
        .create(&db)
        .await;
    make_pipeline()
        .repo("acme/upload-pipeline")
        .provider("github")
        .create(&db)
        .await;
    make_pipeline()
        .repo("acme/pipeline")
        .provider("github")
        .create(&db)
        .await;
    make_pipeline()
        .repo("acme/other-pipeline")
        .provider("gitlab")
        .create(&db)
        .await;

    let names: Vec<String> = [
        "acme/manual",
        "acme/manual-upload",
        "acme/disabled",
        "acme/upload",
        "acme/upload-pipeline",
        "acme/plugin",
        "acme/plugin-upload",
        "acme/plugin-github",
        "acme/pipeline",
        "acme/other-pipeline",
        "acme/none",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let forges = trackers::source_forges_for_repos(db.connection(), &names)
        .await
        .expect("the source Forges read");
    assert_eq!(
        forges.get("acme/manual"),
        Some(&trackers::RepoSourceForge {
            kind: ForgeKind::Forgejo,
            base: "https://codeberg.org".to_owned(),
            source: ForgeSource::Manual,
        })
    );
    assert_eq!(
        forges.get("acme/disabled"),
        Some(&trackers::RepoSourceForge {
            kind: ForgeKind::GitLab,
            base: "https://gitlab.example".to_owned(),
            source: ForgeSource::Tracker,
        }),
        "a disabled Forge Tracker still names the Repo's Forge, without its /api/v4 suffix and over the upload Forge"
    );
    assert_eq!(
        forges.get("acme/manual-upload"),
        Some(&trackers::RepoSourceForge {
            kind: ForgeKind::GitHub,
            base: "https://github.com".to_owned(),
            source: ForgeSource::Manual,
        }),
        "the manual Source forge wins over the newest upload Forge"
    );
    assert_eq!(
        forges.get("acme/upload"),
        Some(&trackers::RepoSourceForge {
            kind: ForgeKind::GitLab,
            base: "https://gitlab.example".to_owned(),
            source: ForgeSource::Upload,
        }),
        "the upload Forge names the Repo's Forge when no manual forge or forge Tracker exists"
    );
    assert_eq!(
        forges.get("acme/upload-pipeline"),
        Some(&trackers::RepoSourceForge {
            kind: ForgeKind::GitLab,
            base: "https://gitlab.example".to_owned(),
            source: ForgeSource::Upload,
        }),
        "the upload Forge wins over a github Pipeline"
    );
    assert_eq!(forges.get("acme/plugin"), None);
    assert_eq!(
        forges.get("acme/plugin-upload"),
        Some(&trackers::RepoSourceForge {
            kind: ForgeKind::Forgejo,
            base: "https://codeberg.org".to_owned(),
            source: ForgeSource::Upload,
        }),
        "a plugin Tracker is not a Forge, so the upload Forge applies"
    );
    assert_eq!(
        forges.get("acme/plugin-github"),
        Some(&trackers::RepoSourceForge {
            kind: ForgeKind::GitHub,
            base: "https://github.com".to_owned(),
            source: ForgeSource::Pipeline,
        }),
        "a plugin Tracker is not a Forge, so a GitHub Actions Pipeline still applies"
    );
    assert_eq!(
        forges.get("acme/pipeline"),
        Some(&trackers::RepoSourceForge {
            kind: ForgeKind::GitHub,
            base: "https://github.com".to_owned(),
            source: ForgeSource::Pipeline,
        })
    );
    assert_eq!(forges.get("acme/other-pipeline"), None);
    assert_eq!(forges.get("acme/none"), None);
    assert_eq!(
        trackers::source_forge_for_repo(db.connection(), "acme/pipeline")
            .await
            .expect("one source Forge reads")
            .map(|forge| forge.kind),
        Some(ForgeKind::GitHub)
    );
    assert!(
        trackers::source_forges_for_repos(db.connection(), &[])
            .await
            .expect("an empty list asks nothing")
            .is_empty()
    );
}

#[tokio::test]
async fn a_stored_tracker_kind_this_version_does_not_know_is_reported_in_source_forges() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = make_tracker()
        .name("Drifted")
        .kind("github")
        .address("https://github.com")
        .is_default(false)
        .create(&db)
        .await;
    make_project()
        .repo("acme/drift")
        .project("default")
        .create(&db)
        .await;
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
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE repos SET use_default_tracker = false, tracker_id = {} \
             WHERE name = 'acme/drift'",
            tracker.id
        ))
        .await
        .expect("the Repo names the drifted Tracker");
    let error = trackers::source_forges_for_repos(db.connection(), &["acme/drift".to_owned()])
        .await
        .expect_err("a drifted Tracker kind is refused");
    assert!(matches!(
        error,
        DbError::UnusableStoredValue { column, what, detail }
            if column == "trackers.kind" && what == "a Tracker kind" && detail == "jira"
    ));
}

#[tokio::test]
async fn web_base_maps_public_github_and_strips_one_rest_suffix() {
    let db = TestDb::new().await.expect("a test database");
    let public = insert(&db, &github("GitHub", true, None)).await;
    assert_eq!(
        trackers::tracker_row(db.connection(), public)
            .await
            .expect("the Tracker reads")
            .expect("the Tracker exists")
            .web_base(),
        "https://github.com"
    );
    let cases = [
        ("https://git.example/api/v3", "https://git.example"),
        ("https://git.example/api/v4", "https://git.example"),
        ("https://git.example/api/v4/", "https://git.example"),
        ("https://git.example/api/v1", "https://git.example"),
        (
            "https://example.com/gitlab/api/v4",
            "https://example.com/gitlab",
        ),
        ("http://127.0.0.1:8080/", "http://127.0.0.1:8080"),
        (
            "https://example.com/api/v3/api/v4",
            "https://example.com/api/v3",
        ),
    ];
    for (index, (address, expected)) in cases.into_iter().enumerate() {
        let mut row = github(&format!("Self {index}"), false, None);
        row.address = address.to_owned();
        let id = insert(&db, &row).await;
        assert_eq!(
            trackers::tracker_row(db.connection(), id)
                .await
                .expect("the Tracker reads")
                .expect("the Tracker exists")
                .web_base(),
            expected,
            "{address}"
        );
    }
}

#[tokio::test]
async fn a_success_clears_the_error_and_its_time() {
    let db = TestDb::new().await.expect("a test database");
    let id = insert(&db, &github("GitHub", true, None)).await;
    trackers::mark_tracker_error(db.connection(), id, FIXTURE_INSTANT, "boom")
        .await
        .expect("the error stores");
    let failed = trackers::tracker_row(db.connection(), id)
        .await
        .expect("reads")
        .expect("exists");
    assert_eq!(failed.last_error.as_deref(), Some("boom"));
    assert!(failed.last_error_at.is_some());
    trackers::mark_tracker_success(db.connection(), id, FIXTURE_INSTANT)
        .await
        .expect("the success stores");
    let row = trackers::tracker_row(db.connection(), id)
        .await
        .expect("reads")
        .expect("exists");
    assert_eq!(row.last_error, None);
    assert_eq!(row.last_error_at, None);
    assert!(row.last_success_at.is_some());
}

#[tokio::test]
async fn tracker_health_reports_enabled_failing_rows_in_name_order() {
    let db = TestDb::new().await.expect("a test database");
    let alpha = insert(&db, &github("Alpha", false, None)).await;
    let beta = insert(&db, &github("Beta", false, None)).await;
    let gamma = insert(&db, &github("Gamma", false, None)).await;
    let delta = insert(&db, &github("Delta", false, None)).await;
    trackers::mark_tracker_error(db.connection(), beta, FIXTURE_INSTANT, "boom")
        .await
        .expect("the error stores");
    trackers::set_tracker_enabled(db.connection(), gamma, false, FIXTURE_INSTANT)
        .await
        .expect("the Tracker disables")
        .expect("the Tracker exists");
    trackers::mark_tracker_error(db.connection(), gamma, FIXTURE_INSTANT, "quiet")
        .await
        .expect("the error stores");
    trackers::mark_tracker_error(db.connection(), delta, FIXTURE_INSTANT, "fixed")
        .await
        .expect("the error stores");
    trackers::mark_tracker_success(db.connection(), delta, FIXTURE_INSTANT)
        .await
        .expect("the success clears the error");

    assert_eq!(
        trackers::tracker_health(db.connection())
            .await
            .expect("the health reads"),
        vec![
            TrackerHealth {
                name: "Alpha".to_owned(),
                enabled: true,
                failing: false,
            },
            TrackerHealth {
                name: "Beta".to_owned(),
                enabled: true,
                failing: true,
            },
            TrackerHealth {
                name: "Delta".to_owned(),
                enabled: true,
                failing: false,
            },
            TrackerHealth {
                name: "Gamma".to_owned(),
                enabled: false,
                failing: false,
            },
        ]
    );
    let _ = alpha;
}

#[tokio::test]
async fn concurrent_updates_keep_the_locked_row_state() {
    let db = TestDb::new().await.expect("a test database");
    let id = insert(&db, &github("GitHub", false, None)).await;
    let first = db.connection().begin().await.expect("first transaction");
    trackers::update_tracker(
        &first,
        id,
        &TrackerPatch {
            is_default: Some(true),
            ..TrackerPatch::default()
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the first update answers")
    .expect("the Tracker exists");
    let connection = db.connection().clone();
    let second = tokio::spawn(async move {
        let tx = connection.begin().await.expect("second transaction");
        trackers::update_tracker(
            &tx,
            id,
            &TrackerPatch {
                name: Some("Renamed".to_owned()),
                ..TrackerPatch::default()
            },
            FIXTURE_INSTANT,
        )
        .await
        .expect("the second update answers")
        .expect("exists");
        tx.commit().await.expect("second commit");
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    first.commit().await.expect("first commit");
    second.await.expect("the second task joins");
    let row = trackers::tracker_row(db.connection(), id)
        .await
        .expect("reads")
        .expect("exists");
    assert!(
        row.is_default,
        "the second update kept the first one's default"
    );
    assert_eq!(row.name, "Renamed");
}

#[tokio::test]
async fn missing_trackers_and_an_unknown_database_error_answer_none_and_database() {
    let db = TestDb::new().await.expect("a test database");
    assert_eq!(
        trackers::tracker_credential(db.connection(), 999_999)
            .await
            .expect("the read answers"),
        None
    );
    assert_eq!(
        trackers::tracker_counts(db.connection(), 999_999)
            .await
            .expect("the counts answer"),
        None
    );
    assert!(
        trackers::update_tracker(
            db.connection(),
            999_999,
            &TrackerPatch::default(),
            FIXTURE_INSTANT
        )
        .await
        .expect("the update answers")
        .is_none()
    );
    for statement in [
        "CREATE FUNCTION fail_tracker_insert() RETURNS trigger AS $$ BEGIN \
         RAISE EXCEPTION 'the tracker write is broken'; END; $$ LANGUAGE plpgsql",
        "CREATE TRIGGER fail_tracker_insert BEFORE INSERT ON trackers \
         FOR EACH ROW EXECUTE FUNCTION fail_tracker_insert()",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the failing trigger installs");
    }
    let id = trackers::reserve_tracker_id(db.connection())
        .await
        .expect("an id is reserved");
    let error = trackers::insert_tracker(
        db.connection(),
        id,
        &github("Broken", false, None),
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("the failed write is reported");
    assert!(matches!(error, TrackerError::Database(_)), "{error}");
}

#[tokio::test]
async fn two_simultaneous_defaults_answer_a_duplicate_name_error() {
    let db = TestDb::new().await.expect("a test database");
    let first_id = trackers::reserve_tracker_id(db.connection())
        .await
        .expect("an id");
    let second_id = trackers::reserve_tracker_id(db.connection())
        .await
        .expect("an id");
    let first_new = github("First", true, None);
    let second_new = github("Second", true, None);
    let first = db.connection().begin().await.expect("first transaction");
    trackers::insert_tracker(&first, first_id, &first_new, FIXTURE_INSTANT)
        .await
        .expect("the first default inserts");
    let connection = db.connection().clone();
    let second = tokio::spawn(async move {
        let tx = connection.begin().await.expect("second transaction");
        trackers::insert_tracker(&tx, second_id, &second_new, FIXTURE_INSTANT).await
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    first.commit().await.expect("first commit");
    let result = second.await.expect("the second task joins");
    let error = result.expect_err("only one default is allowed");
    assert!(matches!(error, TrackerError::DuplicateName(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("became the default at the same time"),
        "{error}"
    );
}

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
    assert_eq!(found.last_error_at, None);
    assert_eq!(found.last_error, None);

    assert_eq!(
        trackers::tracker_row(db.connection(), created.id + 999)
            .await
            .expect("a missing Tracker reads as none"),
        None
    );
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
async fn a_stored_upload_forge_kind_this_version_does_not_know_is_reported() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project().repo("acme/drift").create(&db).await;
    db.connection()
        .execute_unprepared("ALTER TABLE repos DROP CONSTRAINT ck_repos_upload_forge_kind")
        .await
        .expect("the constraint is dropped to store a drifted value");
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE repos SET upload_forge_kind = 'bitbucket', \
             upload_forge_address = 'https://bitbucket.example' WHERE id = {}",
            project.repo_id
        ))
        .await
        .expect("the drifted upload Forge writes");
    let error = trackers::assignments_for_repos(db.connection(), &["acme/drift".to_owned()])
        .await
        .expect_err("the assignment reports it");
    assert!(
        matches!(
            &error,
            DbError::UnusableStoredValue { column, what, detail }
                if *column == "repos.upload_forge_kind"
                    && *what == "a Forge kind"
                    && detail == "bitbucket"
        ),
        "{error}"
    );
    let error = trackers::source_forges_for_repos(db.connection(), &["acme/drift".to_owned()])
        .await
        .expect_err("the source Forge read reports it");
    assert!(
        matches!(
            &error,
            DbError::UnusableStoredValue { column, what, detail }
                if *column == "repos.upload_forge_kind"
                    && *what == "a Forge kind"
                    && detail == "bitbucket"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn a_drifted_upload_forge_kind_does_not_break_a_forge_tracker() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = make_tracker()
        .name("GitHub")
        .kind("github")
        .address("https://github.com")
        .is_default(false)
        .create(&db)
        .await;
    let project = make_project().repo("acme/drift").create(&db).await;
    trackers::assign_repo(
        db.connection(),
        "acme/drift",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(tracker.id),
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the assignment stores");
    db.connection()
        .execute_unprepared("ALTER TABLE repos DROP CONSTRAINT ck_repos_upload_forge_kind")
        .await
        .expect("the constraint is dropped to store a drifted value");
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE repos SET upload_forge_kind = 'bitbucket', \
             upload_forge_address = 'https://bitbucket.example' WHERE id = {}",
            project.repo_id
        ))
        .await
        .expect("the drifted upload Forge writes");
    let forges = trackers::source_forges_for_repos(db.connection(), &["acme/drift".to_owned()])
        .await
        .expect("the forge Tracker wins without parsing the upload Forge");
    assert_eq!(
        forges.get("acme/drift"),
        Some(&trackers::RepoSourceForge {
            kind: ForgeKind::GitHub,
            base: "https://github.com".to_owned(),
            source: ForgeSource::Tracker,
        })
    );
}

#[tokio::test]
async fn a_deleted_named_tracker_falls_through_to_the_upload_forge() {
    let db = TestDb::new().await.expect("a test database");
    let tracker = make_tracker()
        .name("GitHub")
        .kind("github")
        .address("https://github.com")
        .is_default(false)
        .create(&db)
        .await;
    make_project()
        .repo("acme/deleted")
        .upload_forge("gitlab", "https://gitlab.example")
        .create(&db)
        .await;
    trackers::assign_repo(
        db.connection(),
        "acme/deleted",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: Some(tracker.id),
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect("the assignment stores");
    let before = trackers::source_forge_for_repo(db.connection(), "acme/deleted")
        .await
        .expect("the source Forge reads")
        .expect("a Forge");
    assert_eq!(before.source, ForgeSource::Tracker);
    trackers::delete_tracker(db.connection(), tracker.id)
        .await
        .expect("the delete answers")
        .expect("the Tracker existed");
    let after = trackers::source_forge_for_repo(db.connection(), "acme/deleted")
        .await
        .expect("the source Forge reads")
        .expect("a Forge");
    assert_eq!(
        after,
        trackers::RepoSourceForge {
            kind: ForgeKind::GitLab,
            base: "https://gitlab.example".to_owned(),
            source: ForgeSource::Upload,
        }
    );
}

#[tokio::test]
async fn clearing_the_upload_forge_clears_the_pair_and_refuses_a_missing_repo() {
    let db = TestDb::new().await.expect("a test database");
    let project = make_project()
        .repo("acme/upload")
        .upload_forge("gitlab", "https://gitlab.example")
        .create(&db)
        .await;
    trackers::clear_repo_upload_forge(db.connection(), "acme/upload")
        .await
        .expect("the upload Forge clears");
    let repo = repo_row(&db, project.repo_id).await;
    assert_eq!(repo.upload_forge_kind, None);
    assert_eq!(repo.upload_forge_address, None);
    let missing = trackers::clear_repo_upload_forge(db.connection(), "acme/missing")
        .await
        .expect_err("an unknown Repo is refused");
    assert!(matches!(missing, TrackerError::NotFound(_)));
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
async fn an_insert_the_database_drops_is_not_reported_as_stored() {
    let db = TestDb::new().await.expect("a test database");
    for statement in [
        "CREATE FUNCTION skip_insert() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN RETURN NULL; END; $$",
        "CREATE TRIGGER skip_insert BEFORE INSERT ON trackers \
         FOR EACH ROW EXECUTE FUNCTION skip_insert()",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the trigger installs");
    }
    let error = insert_result(&db, &github("Docs", false, None)).await;
    assert!(matches!(error, TrackerError::NotFound(_)), "{error}");
}

#[tokio::test]
async fn an_assignment_whose_repo_vanishes_before_the_read_back_is_not_found() {
    let db = TestDb::new().await.expect("a test database");
    make_project().repo("acme/app").create(&db).await;
    for statement in [
        "CREATE SCHEMA shadow",
        "CREATE VIEW shadow.repos AS SELECT * FROM public.repos \
         WHERE current_query() NOT LIKE '%LEFT JOIN trackers%'",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the shadow view installs");
    }
    let shadow = sea_orm::Database::connect(format!(
        "{}?options=-c%20search_path%3Dshadow%2Cpublic",
        db.url()
    ))
    .await
    .expect("the shadow connection opens");
    let error = trackers::assign_repo(
        &shadow,
        "acme/app",
        &RepoAssignmentChoice {
            use_default_tracker: false,
            tracker_id: None,
            destination: None,
        },
        FIXTURE_INSTANT,
    )
    .await
    .expect_err("the Repo is gone");
    assert!(
        matches!(&error, TrackerError::NotFound(detail) if detail == "Repo acme/app not found"),
        "{error}"
    );
}

#[tokio::test]
async fn source_forges_report_a_stored_forge_kind_this_version_does_not_know() {
    let db = TestDb::new().await.expect("a test database");
    make_project().repo("acme/drift").create(&db).await;
    for statement in [
        "ALTER TABLE repos DROP CONSTRAINT ck_repos_forge_kind",
        "UPDATE repos SET forge_kind = 'bitbucket', forge_address = 'bitbucket.example'",
    ] {
        db.connection()
            .execute_unprepared(statement)
            .await
            .expect("the drifted Forge writes");
    }
    let error = trackers::source_forges_for_repos(db.connection(), &["acme/drift".to_owned()])
        .await
        .expect_err("the unknown kind is reported");
    assert!(
        matches!(
            &error,
            DbError::UnusableStoredValue { column, detail, .. }
                if *column == "repos.forge_kind" && detail == "bitbucket"
        ),
        "{error}"
    );
}
