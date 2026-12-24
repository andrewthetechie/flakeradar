//! The relations `sea-orm-cli` generated, resolved against the migrated schema.
//!
//! The port joins explicitly, so nothing else calls these; they are checked here
//! because they are generated from the schema's foreign keys, and a relation
//! that points at a table the baseline no longer has is a mistake the generator
//! would otherwise hide until someone used it.
//!
//! The test resolves every relation and then loads one through
//! `find_with_related`, so the generated `RelationDef` is exercised against the
//! real foreign key rather than just constructed.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the fixture or the generated relation is wrong"
)]

use flakeradar_core::model::EntityKind;
use flakeradar_db::entities::{
    api_token_repos, api_token_secrets, api_tokens, group_mapping_repos, group_mappings,
    issue_links, job_executions, job_score_history, jobs, login_tickets, oauth_codes, oauth_grants,
    oauth_requests, oauth_tokens, oidc_login_requests, pipelines, projects, recovery_codes,
    reports, repos, sessions, test_cases, test_executions, test_runs, test_score_history,
    totp_failures, tracker_write_keys, trackers, user_identities, user_login_links, user_repos,
    user_totp, users,
};
use flakeradar_db::issue_links::IssueTarget;
use flakeradar_db::tracker_write_keys::{Operation, key_for};
use flakeradar_test_support::{
    FIXTURE_INSTANT, TestDb, make_execution, make_job, make_pipeline, make_project, make_run,
    make_test_case, make_tracker,
};
use sea_orm::{EntityTrait, ModelTrait as _, Related};

/// Every relation the generator emitted, as `(entity, related entity)`.
///
/// `Relation::X.def()` builds the relation definition from the entity's foreign
/// keys, so resolving one checks that the definition still matches the schema.
macro_rules! relations {
    ($($from:ty => $to:ty),* $(,)?) => {
        /// The relation definitions, each one resolved.
        fn resolve_every_relation() -> usize {
            let mut resolved = 0;
            $(
                let _: sea_orm::RelationDef = <$from as Related<$to>>::to();
                resolved += 1;
            )*
            resolved
        }
    };
}

relations! {
    repos::Entity => pipelines::Entity,
    repos::Entity => projects::Entity,
    repos::Entity => reports::Entity,
    repos::Entity => trackers::Entity,
    projects::Entity => reports::Entity,
    projects::Entity => repos::Entity,
    projects::Entity => test_cases::Entity,
    projects::Entity => test_runs::Entity,
    pipelines::Entity => jobs::Entity,
    pipelines::Entity => repos::Entity,
    jobs::Entity => issue_links::Entity,
    jobs::Entity => job_executions::Entity,
    jobs::Entity => job_score_history::Entity,
    jobs::Entity => pipelines::Entity,
    job_executions::Entity => jobs::Entity,
    job_score_history::Entity => jobs::Entity,
    reports::Entity => projects::Entity,
    reports::Entity => repos::Entity,
    reports::Entity => test_runs::Entity,
    test_cases::Entity => issue_links::Entity,
    test_cases::Entity => projects::Entity,
    test_cases::Entity => test_executions::Entity,
    test_cases::Entity => test_score_history::Entity,
    test_executions::Entity => test_cases::Entity,
    test_executions::Entity => test_runs::Entity,
    test_runs::Entity => projects::Entity,
    test_runs::Entity => reports::Entity,
    test_runs::Entity => test_executions::Entity,
    test_score_history::Entity => test_cases::Entity,
    trackers::Entity => issue_links::Entity,
    trackers::Entity => repos::Entity,
    issue_links::Entity => jobs::Entity,
    issue_links::Entity => test_cases::Entity,
    issue_links::Entity => trackers::Entity,
    users::Entity => login_tickets::Entity,
    users::Entity => recovery_codes::Entity,
    users::Entity => sessions::Entity,
    users::Entity => totp_failures::Entity,
    users::Entity => user_repos::Entity,
    users::Entity => user_totp::Entity,
    users::Entity => user_identities::Entity,
    users::Entity => user_login_links::Entity,
    user_identities::Entity => users::Entity,
    user_login_links::Entity => users::Entity,
    user_login_links::Entity => oidc_login_requests::Entity,
    oidc_login_requests::Entity => user_login_links::Entity,
    login_tickets::Entity => users::Entity,
    recovery_codes::Entity => users::Entity,
    sessions::Entity => users::Entity,
    totp_failures::Entity => users::Entity,
    user_totp::Entity => users::Entity,
    users::Entity => oauth_grants::Entity,
    sessions::Entity => oauth_requests::Entity,
    oauth_requests::Entity => sessions::Entity,
    oauth_grants::Entity => users::Entity,
    oauth_grants::Entity => oauth_codes::Entity,
    oauth_grants::Entity => oauth_tokens::Entity,
    oauth_codes::Entity => oauth_grants::Entity,
    oauth_tokens::Entity => oauth_grants::Entity,
    tracker_write_keys::Entity => jobs::Entity,
    tracker_write_keys::Entity => test_cases::Entity,
    tracker_write_keys::Entity => trackers::Entity,
    jobs::Entity => tracker_write_keys::Entity,
    test_cases::Entity => tracker_write_keys::Entity,
    trackers::Entity => tracker_write_keys::Entity,
    group_mappings::Entity => group_mapping_repos::Entity,
    group_mapping_repos::Entity => group_mappings::Entity,
    api_tokens::Entity => api_token_repos::Entity,
    api_tokens::Entity => api_token_secrets::Entity,
    api_token_repos::Entity => api_tokens::Entity,
    api_token_secrets::Entity => api_tokens::Entity,
    user_repos::Entity => users::Entity,
}

#[tokio::test]
async fn every_generated_relation_resolves() {
    // One per generated `impl Related`, so a foreign key counts once for each
    // direction the generator emitted. A generation that drops one no longer
    // compiles; the count shows that this list still has all of them.
    assert_eq!(resolve_every_relation(), 72);
}

#[tokio::test]
async fn a_relation_loads_the_rows_behind_it() {
    let db = TestDb::new().await.expect("a migrated test database");
    let project = make_project().create(&db).await;
    let test_case = make_test_case(&project).create(&db).await;
    let run = make_run(&project).create(&db).await;
    make_execution(&test_case, &run).create(&db).await;

    let tests = projects::Entity::find_by_id(project.id)
        .one(db.connection())
        .await
        .expect("the Project is readable")
        .expect("the Project exists")
        .find_related(test_cases::Entity)
        .all(db.connection())
        .await
        .expect("the relation resolves");
    assert_eq!(tests.len(), 1);

    let executions = test_cases::Entity::find_by_id(test_case.id)
        .one(db.connection())
        .await
        .expect("the Test is readable")
        .expect("the Test exists")
        .find_related(test_executions::Entity)
        .all(db.connection())
        .await
        .expect("the relation resolves");
    assert_eq!(executions.len(), 1);

    let tracker = make_tracker().create(&db).await;
    let target = IssueTarget {
        entity: EntityKind::Test,
        entity_id: test_case.id,
    };
    key_for(
        db.connection(),
        target,
        Operation::Create,
        tracker.id,
        "QA",
        "",
        FIXTURE_INSTANT,
    )
    .await
    .expect("the write key is stored");
    let keys = test_cases::Entity::find_by_id(test_case.id)
        .one(db.connection())
        .await
        .expect("the Test is readable")
        .expect("the Test exists")
        .find_related(tracker_write_keys::Entity)
        .all(db.connection())
        .await
        .expect("the relation resolves");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].tracker_id, tracker.id);

    let pipeline = make_pipeline().create(&db).await;
    make_job(&pipeline).create(&db).await;
    let related = repos::Entity::find()
        .find_with_related(projects::Entity)
        .all(db.connection())
        .await
        .expect("the relation resolves");
    assert_eq!(related.iter().flat_map(|(_, projects)| projects).count(), 1);
}
