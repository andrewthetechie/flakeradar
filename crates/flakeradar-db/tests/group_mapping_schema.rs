//! The Group mapping schema: rule checks, unique group names and Repo cascade.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the schema refuses or accepts the wrong row"
)]

use flakeradar_test_support::TestDb;
use sea_orm::ConnectionTrait;

#[tokio::test]
async fn a_rule_holds_one_group_and_its_repos_are_removed_with_it() {
    let db = TestDb::new().await.expect("a migrated test database");
    let connection = db.connection();
    connection
        .execute_unprepared(
            "INSERT INTO group_mappings \
             (group_name, access_level, all_repos, created_at, updated_at) \
             VALUES ('team-a', 'write', false, now(), now())",
        )
        .await
        .expect("a write rule with one Repo is valid");
    connection
        .execute_unprepared(
            "INSERT INTO group_mapping_repos (mapping_id, repo_name) \
             SELECT id, 'acme/app' FROM group_mappings WHERE group_name = 'team-a'",
        )
        .await
        .expect("a Repo belongs to the rule");

    let refused = connection
        .execute_unprepared(
            "INSERT INTO group_mappings \
             (group_name, access_level, all_repos, created_at, updated_at) \
             VALUES ('team-a', 'read', true, now(), now())",
        )
        .await
        .expect_err("a group name appears once");
    assert!(refused.to_string().contains("duplicate key"), "{refused}");

    connection
        .execute_unprepared("DELETE FROM group_mappings WHERE group_name = 'team-a'")
        .await
        .expect("the rule is deleted");
    let statement = sea_orm::Statement::from_string(
        sea_orm::DatabaseBackend::Postgres,
        "SELECT count(*)::bigint AS n FROM group_mapping_repos".to_owned(),
    );
    let remaining = connection
        .query_one_raw(statement)
        .await
        .expect("the table is readable")
        .expect("one count row")
        .try_get::<i64>("", "n")
        .expect("a count");
    assert_eq!(remaining, 0, "deleting a rule deletes its Repos");
}

#[tokio::test]
async fn rule_values_are_checked() {
    let db = TestDb::new().await.expect("a migrated test database");
    let connection = db.connection();
    connection
        .execute_unprepared(
            "INSERT INTO group_mappings \
             (group_name, access_level, all_repos, created_at, updated_at) \
             VALUES ('dup', 'read', true, now(), now())",
        )
        .await
        .expect("a baseline rule");
    for (values, label) in [
        ("('', 'read', true, now(), now())", "an empty group name"),
        (
            "('dup', 'read', true, now(), now())",
            "a group name that repeats",
        ),
        (
            "('team', 'owner', true, now(), now())",
            "an unknown Access level",
        ),
        (
            "('team', 'admin', false, now(), now())",
            "an admin rule without all Repos",
        ),
    ] {
        let sql = format!(
            "INSERT INTO group_mappings \
             (group_name, access_level, all_repos, created_at, updated_at) VALUES {values}"
        );
        let error = connection.execute_unprepared(&sql).await.expect_err(label);
        assert!(
            error.to_string().contains("check constraint")
                || error.to_string().contains("duplicate key"),
            "{label}: {error}"
        );
    }
    let long_name = "g".repeat(256);
    let error = connection
        .execute_unprepared(&format!(
            "INSERT INTO group_mappings \
             (group_name, access_level, all_repos, created_at, updated_at) \
             VALUES ('{long_name}', 'read', true, now(), now())"
        ))
        .await
        .expect_err("a group name longer than 255 is refused");
    assert!(error.to_string().contains("check constraint"), "{error}");

    connection
        .execute_unprepared(
            "INSERT INTO group_mappings \
             (group_name, access_level, all_repos, created_at, updated_at) \
             VALUES ('team', 'admin', true, now(), now())",
        )
        .await
        .expect("an admin rule with all Repos is valid");
}
