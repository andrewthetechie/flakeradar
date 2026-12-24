//! Group mapping storage: preview counts, save application, lock checks and audit.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when storage answers the wrong rows or error"
)]

use flakeradar_core::account::GroupMappingPreviewOut;
use flakeradar_core::auth::{AccessLevel, Caller, Scope};
use flakeradar_core::group_mapping::MappingRule;
use flakeradar_db::auth::{AuthError, UserPatch};
use flakeradar_db::delete_repo;
use flakeradar_db::group_mapping::{list_rules, preview_rules, replace_rules};
use flakeradar_db::link;
use flakeradar_test_support::{FIXTURE_INSTANT, TestDb, wait_until};
use sea_orm::{ConnectionTrait, Statement, TransactionTrait};

fn rule(group: &str, level: AccessLevel, all: bool, repos: &[&str]) -> MappingRule {
    let scope = if all {
        Scope::All
    } else {
        Scope::from_repos(repos.iter().map(|name| (*name).to_owned()))
            .expect("valid test Repo names")
    };
    MappingRule {
        group: group.to_owned(),
        access_level: level,
        scope,
    }
}

/// Which identity a federated User has: none, unknown groups, or a known list.
enum Identity<'a> {
    None,
    Unknown,
    Known(&'a [&'a str]),
}

#[expect(
    clippy::too_many_arguments,
    reason = "the fixture names the User's row and identity in one call"
)]
async fn insert_user(
    db: &TestDb,
    name: &str,
    local: bool,
    level: &str,
    all_repos: bool,
    repos: &[&str],
    disabled: bool,
    identity: Identity<'_>,
) -> i64 {
    let hash = if local {
        "'$argon2id$placeholder'"
    } else {
        "NULL"
    };
    let disabled_sql = if disabled { "now()" } else { "NULL" };
    let sql = format!(
        "INSERT INTO users \
         (username, username_key, password_hash, access_level, all_repos, disabled_at, \
          created_at, created_by_name) \
         VALUES ('{name}', '{name}', {hash}, '{level}', {all_repos}, {disabled_sql}, \
                 now(), 'test') RETURNING id"
    );
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(sea_orm::DbBackend::Postgres, sql))
        .await
        .expect("the User inserts")
        .expect("one id row");
    let id: i64 = row.try_get("", "id").expect("an id");
    for repo in repos {
        db.connection()
            .execute_unprepared(&format!(
                "INSERT INTO user_repos (user_id, repo_name) VALUES ({id}, '{repo}')"
            ))
            .await
            .expect("a Repo row");
    }
    match identity {
        Identity::None => {}
        Identity::Unknown => {
            db.connection()
                .execute_unprepared(&format!(
                    "INSERT INTO user_identities \
                     (user_id, issuer, subject, groups, created_at, updated_at) \
                     VALUES ({id}, 'https://issuer.example', '{name}', NULL, now(), now())"
                ))
                .await
                .expect("an identity with unknown groups");
        }
        Identity::Known(groups) => {
            let json = serde_json::to_string(&groups).expect("json");
            db.connection()
                .execute_unprepared(&format!(
                    "INSERT INTO user_identities \
                     (user_id, issuer, subject, groups, created_at, updated_at) \
                     VALUES ({id}, 'https://issuer.example', '{name}', '{json}'::jsonb, now(), now())"
                ))
                .await
                .expect("an identity with known groups");
        }
    }
    id
}

async fn insert_session_and_grant(
    db: &TestDb,
    user_id: i64,
    now: chrono::DateTime<chrono::FixedOffset>,
) {
    let stamp = now.to_rfc3339();
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO sessions \
             (user_id, secret_hash, created_at, last_seen_at) \
             VALUES ({user_id}, repeat('{user_id}', 64), '{stamp}', '{stamp}')"
        ))
        .await
        .expect("a session");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO oauth_grants \
             (user_id, client_id, client_name, resource, read_only, created_at, last_used_at) \
             VALUES ({user_id}, 'client-{user_id}', 'Client', 'https://flake.example/mcp/', \
                     false, '{stamp}', '{stamp}')"
        ))
        .await
        .expect("a grant");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO oauth_tokens \
             (secret_hash, grant_id, kind, read_only, expires_at) \
             SELECT repeat('{user_id}', 64), id, 'access', false, \
                    '{stamp}'::timestamptz + interval '30 days' \
               FROM oauth_grants WHERE user_id = {user_id} LIMIT 1"
        ))
        .await
        .expect("a token");
}

async fn user_access(db: &TestDb, user_id: i64) -> (String, bool, Vec<String>) {
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT access_level, all_repos, \
                    COALESCE((SELECT jsonb_agg(repo_name ORDER BY repo_name) \
                                FROM user_repos WHERE user_id = {user_id}), '[]'::jsonb) AS repos \
                   FROM users WHERE id = {user_id}"
            ),
        ))
        .await
        .expect("the User is readable")
        .expect("one row");
    let level: String = row.try_get("", "access_level").expect("level");
    let all: bool = row.try_get("", "all_repos").expect("all");
    let repos: serde_json::Value = row.try_get("", "repos").expect("repos");
    let repos: Vec<String> = serde_json::from_value(repos).expect("array");
    (level, all, repos)
}

async fn count(db: &TestDb, sql: &str) -> i64 {
    let row = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT count(*)::bigint AS n FROM {sql}"),
        ))
        .await
        .expect("count runs")
        .expect("one row");
    row.try_get("", "n").expect("count")
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test checks the preview, the applied rows, connections and audits together"
)]
async fn a_save_previews_and_applies_access_for_each_change_class() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let local_admin = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let gain = insert_user(
        &db,
        "gain",
        false,
        "read",
        false,
        &[],
        false,
        Identity::Known(&["team-write"]),
    )
    .await;
    let lose = insert_user(
        &db,
        "lose",
        false,
        "write",
        false,
        &["acme/x"],
        false,
        Identity::Known(&["other"]),
    )
    .await;
    let change = insert_user(
        &db,
        "change",
        false,
        "read",
        true,
        &[],
        false,
        Identity::Known(&["team-write"]),
    )
    .await;
    let less = insert_user(
        &db,
        "less",
        false,
        "write",
        false,
        &["acme/x", "acme/y"],
        false,
        Identity::Known(&["team-read"]),
    )
    .await;
    let unknown = insert_user(
        &db,
        "unknown",
        false,
        "write",
        false,
        &["acme/z"],
        false,
        Identity::Unknown,
    )
    .await;
    let pending = insert_user(
        &db,
        "pending",
        false,
        "read",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let local = insert_user(
        &db,
        "local",
        true,
        "write",
        false,
        &["acme/x"],
        false,
        Identity::None,
    )
    .await;

    for user_id in [lose, change, unknown, local] {
        insert_session_and_grant(&db, user_id, now).await;
    }

    let rules = [
        rule("team-read", AccessLevel::Read, false, &["acme/x"]),
        rule("team-write", AccessLevel::Write, false, &["acme/x"]),
        rule("boss", AccessLevel::Admin, true, &[]),
    ];
    let preview = preview_rules(db.connection(), &rules, Some(local_admin))
        .await
        .expect("preview");
    assert_eq!(
        preview,
        GroupMappingPreviewOut {
            gain: 1,
            lose: 1,
            change: 2,
            unknown_groups: 2,
            admins_local: 1,
            admins_after: 1,
            admins_unknown_groups: 0,
            actor_loses_access: false,
        }
    );

    let saved = replace_rules(
        db.connection(),
        &rules,
        &preview,
        &[],
        &Caller::cli(),
        Some("127.0.0.1"),
        now,
    )
    .await
    .expect("save");
    assert_eq!(saved.gain, 1);
    assert_eq!(saved.lose, 1);
    assert_eq!(saved.change, 2);
    assert_eq!(saved.unknown_groups, 2);
    assert_eq!(saved.rules.len(), 3);
    assert_eq!(list_rules(db.connection()).await.expect("list"), {
        let mut sorted = rules.to_vec();
        sorted.sort_by(|left, right| left.group.cmp(&right.group));
        sorted
    });

    assert_eq!(
        user_access(&db, gain).await,
        ("write".to_owned(), false, vec!["acme/x".to_owned()])
    );
    assert_eq!(
        user_access(&db, lose).await,
        ("read".to_owned(), false, Vec::new()),
        "a User with no matching rule keeps no old access"
    );
    assert_eq!(
        user_access(&db, change).await,
        ("write".to_owned(), false, vec!["acme/x".to_owned()])
    );
    assert_eq!(
        user_access(&db, less).await,
        ("read".to_owned(), false, vec!["acme/x".to_owned()])
    );
    assert_eq!(
        user_access(&db, unknown).await,
        ("write".to_owned(), false, vec!["acme/z".to_owned()]),
        "unknown groups keep the stored access"
    );
    assert_eq!(
        user_access(&db, pending).await,
        ("read".to_owned(), true, Vec::new())
    );
    assert_eq!(
        user_access(&db, local).await,
        ("write".to_owned(), false, vec!["acme/x".to_owned()]),
        "a local User never changes"
    );

    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {lose}")).await,
        0,
        "losing access ends the sessions"
    );
    assert_eq!(
        count(&db, &format!("oauth_grants WHERE user_id = {lose}")).await,
        0,
        "losing access ends the MCP grants"
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {change}")).await,
        1,
        "a changed Scope ends no session"
    );
    assert_eq!(
        count(&db, &format!("oauth_grants WHERE user_id = {change}")).await,
        1
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {unknown}")).await,
        1,
        "unknown groups revoke nothing"
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {local}")).await,
        1
    );

    let mapping_rows = db
        .connection()
        .query_all_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT detail FROM audit_events WHERE action = 'group_mapping.update'".to_owned(),
        ))
        .await
        .expect("audit rows");
    assert_eq!(mapping_rows.len(), 1);
    let detail: serde_json::Value = mapping_rows[0].try_get("", "detail").expect("detail");
    assert_eq!(detail["before"], serde_json::json!([]));
    assert_eq!(detail["gain"], 1);
    assert_eq!(detail["lose"], 1);
    assert_eq!(detail["change"], 2);
    assert_eq!(detail["unknown_groups"], 2);
    assert_eq!(detail["after"].as_array().expect("array").len(), 3);

    let lose_rows = db
        .connection()
        .query_all_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!(
                "SELECT detail FROM audit_events \
                  WHERE action = 'user.update' AND target = '{lose}'"
            ),
        ))
        .await
        .expect("audit rows");
    assert_eq!(lose_rows.len(), 1, "the lost-access reset is audited");
    let detail: serde_json::Value = lose_rows[0].try_get("", "detail").expect("detail");
    assert_eq!(detail["source"], "group_mapping");
    assert_eq!(detail["old"]["access_level"], "write");
    assert_eq!(detail["new"]["access_level"], "read");
    assert_eq!(detail["new"]["all_repos"], false);

    for (user_id, old_level, new_level, label) in [
        (gain, "read", "write", "gain"),
        (change, "read", "write", "change"),
        (less, "write", "read", "less access"),
    ] {
        assert_eq!(
            count(
                &db,
                &format!(
                    "audit_events WHERE action = 'user.update' AND target = '{user_id}' \
                     AND detail->>'source' = 'group_mapping' \
                     AND detail->'old'->>'access_level' = '{old_level}' \
                     AND detail->'new'->>'access_level' = '{new_level}'"
                )
            )
            .await,
            1,
            "{label} writes one user.update"
        );
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the test sets up three Users, installs the audit trigger and checks the save"
)]
async fn a_save_cancels_all_lost_links_in_one_delete_statement() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let _admin = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let first = insert_user(
        &db,
        "first",
        false,
        "write",
        false,
        &["acme/x"],
        false,
        Identity::Known(&["gone"]),
    )
    .await;
    let second = insert_user(
        &db,
        "second",
        false,
        "write",
        false,
        &["acme/x"],
        false,
        Identity::Known(&["gone"]),
    )
    .await;
    let _no_link = insert_user(
        &db,
        "no-link",
        false,
        "write",
        false,
        &["acme/x"],
        false,
        Identity::Known(&["gone"]),
    )
    .await;
    for (user_id, secret) in [(first, "first-link"), (second, "second-link")] {
        link::create(db.connection(), user_id, secret, &Caller::cli(), None, now)
            .await
            .expect("a link");
    }
    db.connection()
        .execute_unprepared(
            "CREATE TABLE link_delete_audit (id SERIAL); \
             CREATE FUNCTION audit_link_delete() RETURNS TRIGGER LANGUAGE plpgsql AS $$ \
               BEGIN INSERT INTO link_delete_audit DEFAULT VALUES; RETURN NULL; END $$; \
             CREATE TRIGGER audit_link_delete AFTER DELETE ON user_login_links \
               FOR EACH STATEMENT EXECUTE FUNCTION audit_link_delete();",
        )
        .await
        .expect("the link delete audit installs");

    let rules = [rule("team", AccessLevel::Read, true, &[])];
    let preview = preview_rules(db.connection(), &rules, None)
        .await
        .expect("preview");
    assert_eq!(preview.lose, 3, "all three Users lose access");
    let saved = replace_rules(
        db.connection(),
        &rules,
        &preview,
        &[],
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("save");
    assert_eq!(saved.lose, 3);
    assert_eq!(
        count(&db, "link_delete_audit").await,
        1,
        "one DELETE statement clears every lost link"
    );
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'link.cancel' \
               AND detail->>'reason' = 'group_mapping.update'"
        )
        .await,
        2,
        "one link.cancel entry for each User whose link existed"
    );
    for (user_id, secret) in [(first, "first-link"), (second, "second-link")] {
        assert!(
            link::preview(db.connection(), secret, now)
                .await
                .expect("preview")
                .is_none()
        );
        assert_eq!(
            count(
                &db,
                &format!(
                    "audit_events WHERE action = 'link.cancel' AND target = '{user_id}' \
                     AND detail->>'reason' = 'group_mapping.update'"
                )
            )
            .await,
            1
        );
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one save checks active, disabled and unknown admins plus all-Repos clearing"
)]
async fn a_save_promotes_admins_clears_repo_lists_and_skips_unknown_admins() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let _local_admin = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let future_admin = insert_user(
        &db,
        "future-admin",
        false,
        "read",
        false,
        &["acme/old"],
        false,
        Identity::Known(&["boss"]),
    )
    .await;
    let disabled_admin = insert_user(
        &db,
        "disabled-admin",
        false,
        "read",
        true,
        &[],
        true,
        Identity::Known(&["boss"]),
    )
    .await;
    let all_reader = insert_user(
        &db,
        "all-reader",
        false,
        "read",
        false,
        &["acme/old"],
        false,
        Identity::Known(&["team"]),
    )
    .await;
    let unknown_admin = insert_user(
        &db,
        "unknown-admin",
        false,
        "admin",
        true,
        &[],
        false,
        Identity::Unknown,
    )
    .await;
    let _disabled_unknown_admin = insert_user(
        &db,
        "disabled-unknown-admin",
        false,
        "admin",
        true,
        &[],
        true,
        Identity::Unknown,
    )
    .await;
    let rules = [
        rule("boss", AccessLevel::Admin, true, &[]),
        rule("team", AccessLevel::Read, true, &[]),
    ];
    let preview = preview_rules(db.connection(), &rules, None)
        .await
        .expect("preview");
    assert_eq!(
        preview.admins_after, 2,
        "only active admins who can sign in"
    );
    assert_eq!(preview.admins_unknown_groups, 1);
    assert_eq!(preview.unknown_groups, 2);
    replace_rules(
        db.connection(),
        &rules,
        &preview,
        &[],
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("save");
    assert_eq!(
        user_access(&db, future_admin).await,
        ("admin".to_owned(), true, Vec::new())
    );
    assert_eq!(
        user_access(&db, disabled_admin).await,
        ("admin".to_owned(), true, Vec::new())
    );
    assert_eq!(
        user_access(&db, all_reader).await,
        ("read".to_owned(), true, Vec::new()),
        "an all-Repos rule clears the old Repo list"
    );
    assert_eq!(
        user_access(&db, unknown_admin).await,
        ("admin".to_owned(), true, Vec::new()),
        "an unknown-groups User keeps the stored access"
    );
}

#[tokio::test]
async fn list_rules_refuses_an_unknown_access_level_and_treats_admin_as_all_repos() {
    let db = TestDb::new().await.expect("a test database");
    db.connection()
        .execute_unprepared(
            "ALTER TABLE group_mappings DROP CONSTRAINT ck_group_mappings_access_level; \
             ALTER TABLE group_mappings DROP CONSTRAINT ck_group_mappings_admin_all_repos",
        )
        .await
        .expect("the stored-value checks are removed for the test rows");
    db.connection()
        .execute_unprepared(
            "INSERT INTO group_mappings \
             (group_name, access_level, all_repos, created_at, updated_at) \
             VALUES ('bad', 'owner', true, now(), now())",
        )
        .await
        .expect("a rule with an unknown level");
    let error = list_rules(db.connection())
        .await
        .expect_err("an unknown stored level is refused");
    assert!(
        matches!(
            error,
            flakeradar_db::DbError::UnusableStoredValue {
                column: "access_level",
                ..
            }
        ),
        "{error:?}"
    );
    db.connection()
        .execute_unprepared("DELETE FROM group_mappings")
        .await
        .expect("the bad rule is removed");
    db.connection()
        .execute_unprepared(
            "INSERT INTO group_mappings \
             (group_name, access_level, all_repos, created_at, updated_at) \
             VALUES ('boss', 'admin', false, now(), now())",
        )
        .await
        .expect("an admin rule with all_repos false");
    let rules = list_rules(db.connection()).await.expect("list");
    assert_eq!(rules[0].scope, Scope::All, "an admin rule covers all Repos");
}

#[tokio::test]
async fn load_users_refuses_an_unknown_stored_access_level() {
    let db = TestDb::new().await.expect("a test database");
    db.connection()
        .execute_unprepared("ALTER TABLE users DROP CONSTRAINT ck_users_access_level")
        .await
        .expect("the stored-value check is removed for the test row");
    db.connection()
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, \
              created_at, created_by_name) \
             VALUES ('broken', 'broken', NULL, 'owner', true, now(), 'test')",
        )
        .await
        .expect("a User with an unknown level");
    let error = preview_rules(db.connection(), &[], None)
        .await
        .expect_err("an unknown stored level is refused");
    assert!(
        matches!(
            error,
            flakeradar_db::DbError::UnusableStoredValue {
                column: "access_level",
                ..
            }
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn ending_grants_for_no_users_is_a_no_op() {
    let db = TestDb::new().await.expect("a test database");
    let ended =
        flakeradar_db::oauth::end_grants_for(db.connection(), &[], FIXTURE_INSTANT.fixed_offset())
            .await
            .expect("end grants");
    assert_eq!(ended, 0);
}

#[tokio::test]
async fn a_save_refuses_a_stale_preview_or_old_rule_list() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let _admin = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let user = insert_user(
        &db,
        "ada",
        false,
        "read",
        false,
        &[],
        false,
        Identity::Known(&["team"]),
    )
    .await;
    let rules = [rule("team", AccessLevel::Write, false, &["acme/x"])];
    let preview = preview_rules(db.connection(), &rules, None)
        .await
        .expect("preview");

    let wrong_before = [rule("other", AccessLevel::Read, true, &[])];
    let error = replace_rules(
        db.connection(),
        &rules,
        &preview,
        &wrong_before,
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect_err("the old rule list differs");
    assert!(
        matches!(error, AuthError::Conflict(ref message) if message.contains("Group mapping changed")),
        "{error:?}"
    );
    assert_eq!(
        list_rules(db.connection()).await.expect("list"),
        Vec::<MappingRule>::new(),
        "a refused save writes nothing"
    );

    // A login changed the User between preview and save.
    db.connection()
        .execute_unprepared(&format!(
            "UPDATE users SET access_level = 'write', all_repos = true WHERE id = {user}"
        ))
        .await
        .expect("the User changed");
    let error = replace_rules(
        db.connection(),
        &rules,
        &preview,
        &[],
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect_err("the preview no longer matches");
    assert!(
        matches!(error, AuthError::Conflict(ref message) if message.contains("Users changed")),
        "{error:?}"
    );
    assert_eq!(
        list_rules(db.connection()).await.expect("list"),
        Vec::<MappingRule>::new()
    );
}

#[tokio::test]
async fn a_save_that_leaves_no_admin_who_can_sign_in_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let boss = insert_user(
        &db,
        "boss",
        false,
        "admin",
        true,
        &[],
        false,
        Identity::Known(&["boss"]),
    )
    .await;
    let rules = [rule("boss", AccessLevel::Read, false, &["acme/x"])];
    let preview = preview_rules(db.connection(), &rules, Some(boss))
        .await
        .expect("preview");
    assert_eq!(preview.admins_after, 0);
    assert_eq!(preview.admins_unknown_groups, 0);
    assert!(!preview.actor_loses_access, "read is still some access");

    let error = replace_rules(
        db.connection(),
        &rules,
        &preview,
        &[],
        &Caller::user(boss, "boss", AccessLevel::Admin, Scope::All),
        None,
        now,
    )
    .await
    .expect_err("no admin remains");
    assert!(
        matches!(
            error,
            AuthError::Conflict(ref message)
                if message == "This save leaves no admin who can sign in. Add an admin rule or a local admin first."
        ),
        "{error:?}"
    );
    assert_eq!(
        user_access(&db, boss).await,
        ("admin".to_owned(), true, Vec::new())
    );
}

#[tokio::test]
async fn a_federated_admin_can_remove_their_own_access_and_loses_sessions() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let _local = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let boss = insert_user(
        &db,
        "boss",
        false,
        "admin",
        true,
        &[],
        false,
        Identity::Known(&["boss"]),
    )
    .await;
    insert_session_and_grant(&db, boss, now).await;

    let rules = [rule("team", AccessLevel::Read, true, &[])];
    let actor = Caller::user(boss, "boss", AccessLevel::Admin, Scope::All);
    let preview = preview_rules(db.connection(), &rules, Some(boss))
        .await
        .expect("preview");
    assert_eq!(preview.lose, 1);
    assert_eq!(preview.admins_after, 1, "the local admin remains");
    assert!(preview.actor_loses_access);

    let saved = replace_rules(db.connection(), &rules, &preview, &[], &actor, None, now)
        .await
        .expect("the self-removal save is allowed");
    assert_eq!(saved.lose, 1);
    assert_eq!(
        user_access(&db, boss).await,
        ("read".to_owned(), false, Vec::new())
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {boss}")).await,
        0
    );
    assert_eq!(
        count(&db, &format!("oauth_grants WHERE user_id = {boss}")).await,
        0
    );
    assert_eq!(
        count(
            &db,
            &format!(
                "audit_events WHERE action = 'user.update' AND target = '{boss}' \
                 AND detail->>'source' = 'group_mapping'"
            )
        )
        .await,
        1
    );
    assert_eq!(
        count(&db, "audit_events WHERE action = 'group_mapping.update'").await,
        1
    );
}

#[tokio::test]
async fn deleting_a_repo_keeps_a_rule_that_names_it() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let local_admin = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    db.connection()
        .execute_unprepared("INSERT INTO repos (name, created_at) VALUES ('acme/one', now())")
        .await
        .expect("a Repo inserts");
    let rules = [rule("team-write", AccessLevel::Write, false, &["acme/one"])];
    let preview = preview_rules(db.connection(), &rules, Some(local_admin))
        .await
        .expect("preview");
    replace_rules(
        db.connection(),
        &rules,
        &preview,
        &[],
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("the rule saves beside the Repo");

    let deleted = delete_repo(
        db.connection(),
        &Scope::all(),
        &Caller::cli(),
        None,
        now,
        "acme/one",
    )
    .await
    .expect("the delete succeeds")
    .expect("the Repo exists");
    assert_eq!(deleted.out.repo, "acme/one");
    assert_eq!(
        list_rules(db.connection()).await.expect("list"),
        rules,
        "a rule keeps a Repo name that has no Repo row yet"
    );
}

#[tokio::test]
async fn rules_keep_byte_order_under_a_non_byte_collation() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    db.connection()
        .execute_unprepared(
            "ALTER TABLE group_mappings \
             ALTER COLUMN group_name TYPE text COLLATE \"und-x-icu\"",
        )
        .await
        .expect("the group column takes a collation that differs from byte order");
    let _admin = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let rules = [
        rule("Team-B", AccessLevel::Read, true, &[]),
        rule("Team-a", AccessLevel::Write, false, &["acme/x"]),
    ];
    let preview = preview_rules(db.connection(), &rules, None)
        .await
        .expect("preview");
    replace_rules(
        db.connection(),
        &rules,
        &preview,
        &[],
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("first save");
    let stored = list_rules(db.connection()).await.expect("list");
    assert_eq!(
        stored
            .iter()
            .map(|rule| rule.group.as_str())
            .collect::<Vec<_>>(),
        vec!["Team-B", "Team-a"],
        "the list stays in byte order"
    );
    replace_rules(
        db.connection(),
        &rules,
        &preview,
        &stored,
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("a save whose expected_before came from the list still matches");
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers empty preview numbers, admin counts and the saved rows"
)]
async fn empty_rules_keep_users_and_report_unknown_and_admin_numbers() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let _local = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let fed_admin = insert_user(
        &db,
        "fed-admin",
        false,
        "admin",
        true,
        &[],
        false,
        Identity::Known(&["boss"]),
    )
    .await;
    let unknown_admin = insert_user(
        &db,
        "unknown-admin",
        false,
        "admin",
        true,
        &[],
        false,
        Identity::Unknown,
    )
    .await;
    let disabled_admin = insert_user(
        &db,
        "disabled-admin",
        false,
        "admin",
        true,
        &[],
        true,
        Identity::Known(&["boss"]),
    )
    .await;
    let pending = insert_user(
        &db,
        "pending",
        false,
        "write",
        false,
        &["acme/x"],
        false,
        Identity::None,
    )
    .await;
    insert_session_and_grant(&db, fed_admin, now).await;

    let initial = [rule("boss", AccessLevel::Admin, true, &[])];
    let before_preview = preview_rules(db.connection(), &initial, None)
        .await
        .expect("preview");
    replace_rules(
        db.connection(),
        &initial,
        &before_preview,
        &[],
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("seed rules");

    let preview = preview_rules(db.connection(), &[], None)
        .await
        .expect("empty preview");
    assert_eq!(
        preview,
        GroupMappingPreviewOut {
            gain: 0,
            lose: 0,
            change: 0,
            unknown_groups: 2,
            admins_local: 1,
            admins_after: 3,
            admins_unknown_groups: 0,
            actor_loses_access: false,
        },
        "with empty rules the unknown-groups admin signs in, so admins_after counts them"
    );
    assert_eq!(
        preview.admins_after + 1,
        4,
        "the disabled admin is not an admin who can sign in"
    );

    let saved = replace_rules(
        db.connection(),
        &[],
        &preview,
        &initial,
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("empty save");
    assert_eq!(saved.rules, Vec::new());
    assert_eq!(
        list_rules(db.connection()).await.expect("list"),
        Vec::<MappingRule>::new()
    );
    assert_eq!(
        user_access(&db, fed_admin).await,
        ("admin".to_owned(), true, Vec::new())
    );
    assert_eq!(
        user_access(&db, pending).await,
        ("write".to_owned(), false, vec!["acme/x".to_owned()])
    );
    assert_eq!(
        user_access(&db, unknown_admin).await,
        ("admin".to_owned(), true, Vec::new())
    );
    assert_eq!(
        user_access(&db, disabled_admin).await,
        ("admin".to_owned(), true, Vec::new())
    );
    assert_eq!(
        count(&db, &format!("sessions WHERE user_id = {fed_admin}")).await,
        1,
        "removing the last rule ends no session"
    );
    assert_eq!(
        count(
            &db,
            "audit_events WHERE action = 'group_mapping.update' \
             AND detail->'after' = '[]'::jsonb"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_disabled_row_is_updated_and_a_broken_groups_value_is_reported() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let _local = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let disabled = insert_user(
        &db,
        "disabled",
        false,
        "write",
        false,
        &["acme/x"],
        true,
        Identity::Known(&["team"]),
    )
    .await;
    let rules = [rule("team", AccessLevel::Read, false, &["acme/y"])];
    let preview = preview_rules(db.connection(), &rules, None)
        .await
        .expect("preview");
    replace_rules(
        db.connection(),
        &rules,
        &preview,
        &[],
        &Caller::cli(),
        None,
        now,
    )
    .await
    .expect("save");
    assert_eq!(
        user_access(&db, disabled).await,
        ("read".to_owned(), false, vec!["acme/y".to_owned()]),
        "a disabled federated User still gets the mapped access"
    );

    db.connection()
        .execute_unprepared("UPDATE user_identities SET groups = '{\"bad\": true}'::jsonb")
        .await
        .expect("a broken stored groups value");
    let error = preview_rules(db.connection(), &rules, None)
        .await
        .expect_err("a non-array groups value is refused");
    assert!(
        matches!(
            error,
            flakeradar_db::DbError::UnusableStoredValue {
                column: "groups",
                ..
            }
        ),
        "{error:?}"
    );

    db.connection()
        .execute_unprepared("UPDATE user_identities SET groups = '[1]'::jsonb")
        .await
        .expect("a non-string group entry");
    let error = preview_rules(db.connection(), &rules, None)
        .await
        .expect_err("a non-string group is refused");
    assert!(
        matches!(
            error,
            flakeradar_db::DbError::UnusableStoredValue {
                column: "groups",
                ..
            }
        ),
        "{error:?}"
    );
}

async fn wait_for_lock_wait(db: &TestDb, sql_fragment: &str) {
    let connection = db.connection().clone();
    wait_until("a statement waits on the lock", || {
        let connection = connection.clone();
        let fragment = sql_fragment.to_owned();
        async move {
            let row = connection
                .query_one_raw(Statement::from_string(
                    sea_orm::DbBackend::Postgres,
                    format!(
                        "SELECT count(*)::bigint AS n FROM pg_stat_activity \
                          WHERE datname = current_database() \
                            AND wait_event_type = 'Lock' \
                            AND query ILIKE '%{fragment}%'"
                    ),
                ))
                .await
                .expect("the lock probe runs")
                .expect("one row");
            row.try_get::<i64>("", "n").expect("count") > 0
        }
    })
    .await;
}

#[tokio::test]
async fn a_patch_whose_target_is_deleted_while_it_waits_is_not_found() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let _admin = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let target = insert_user(
        &db,
        "target",
        true,
        "read",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let holder = db.connection().begin().await.expect("a transaction");
    holder
        .execute_unprepared(&format!(
            "SELECT id FROM users WHERE id = {target} FOR UPDATE"
        ))
        .await
        .expect("the holder locks the target row");
    let connection = db.connection().clone();
    let patch = tokio::spawn(async move {
        flakeradar_db::auth::update_user(
            &connection,
            target,
            &UserPatch {
                access_level: Some(AccessLevel::Write),
                all_repos: Some(true),
                repos: None,
            },
            &Caller::cli(),
            None,
            now,
        )
        .await
    });
    wait_for_lock_wait(&db, "SELECT password_hash IS NOT NULL AS local FROM users").await;
    holder
        .execute_unprepared(&format!("DELETE FROM users WHERE id = {target}"))
        .await
        .expect("the target is deleted");
    holder.commit().await.expect("the delete commits");
    let error = patch
        .await
        .expect("the patch task finishes")
        .expect_err("the deleted target is not found");
    assert!(
        matches!(error, AuthError::NotFound(ref message) if message == "User not found"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_patch_that_waits_on_a_save_sees_the_new_rules_and_refuses() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let _admin = insert_user(
        &db,
        "admin",
        true,
        "admin",
        true,
        &[],
        false,
        Identity::None,
    )
    .await;
    let fed = insert_user(
        &db,
        "fed",
        false,
        "read",
        false,
        &[],
        false,
        Identity::Known(&["team"]),
    )
    .await;
    let tx = db.connection().begin().await.expect("a transaction");
    tx.execute_unprepared("SELECT pg_advisory_xact_lock(726300004)")
        .await
        .expect("the mapping lock is held");
    let connection = db.connection().clone();
    let task = tokio::spawn(async move {
        flakeradar_db::auth::update_user(
            &connection,
            fed,
            &UserPatch {
                access_level: Some(AccessLevel::Write),
                all_repos: Some(true),
                repos: None,
            },
            &Caller::cli(),
            None,
            now,
        )
        .await
    });
    wait_for_lock_wait(&db, "pg_advisory_xact_lock_shared").await;
    tx.execute_unprepared(
        "INSERT INTO group_mappings \
         (group_name, access_level, all_repos, created_at, updated_at) \
         VALUES ('team', 'read', true, now(), now())",
    )
    .await
    .expect("the save adds a rule");
    tx.commit().await.expect("the save commits");
    let error = task
        .await
        .expect("the task finishes")
        .expect_err("the patch sees the new rules");
    assert!(
        matches!(
            error,
            AuthError::Conflict(ref message)
                if message == "This User's access is set by the Group mapping"
        ),
        "{error:?}"
    );
    assert_eq!(
        user_access(&db, fed).await,
        ("read".to_owned(), false, Vec::new())
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers convert, delete and disable while the save waits on a row"
)]
async fn admin_changes_while_a_save_waits_on_a_row_are_not_overwritten() {
    let now = FIXTURE_INSTANT.fixed_offset();
    for (name, change) in [
        ("convert", "convert"),
        ("delete", "delete"),
        ("disable", "disable"),
    ] {
        let db = TestDb::new().await.expect("a test database");
        let _admin = insert_user(
            &db,
            "admin",
            true,
            "admin",
            true,
            &[],
            false,
            Identity::None,
        )
        .await;
        let _other = insert_user(
            &db,
            "other",
            false,
            "read",
            false,
            &[],
            false,
            Identity::Known(&["team"]),
        )
        .await;
        let target = insert_user(
            &db,
            "target",
            false,
            "read",
            false,
            &[],
            false,
            Identity::Known(&["team"]),
        )
        .await;
        let rules = [rule("team", AccessLevel::Write, false, &["acme/x"])];
        let preview = preview_rules(db.connection(), &rules, None)
            .await
            .expect("preview");
        assert_eq!(preview.gain, 2, "{name}");
        let tx = db.connection().begin().await.expect("a transaction");
        tx.execute_unprepared(&format!(
            "SELECT id FROM users WHERE id = {target} FOR UPDATE"
        ))
        .await
        .expect("the target row is locked");
        let connection = db.connection().clone();
        let save_rules = rules.to_vec();
        let save = tokio::spawn(async move {
            replace_rules(
                &connection,
                &save_rules,
                &preview,
                &[],
                &Caller::cli(),
                None,
                now,
            )
            .await
        });
        wait_for_lock_wait(&db, "FOR UPDATE OF u").await;
        let change_sql = match change {
            "convert" => format!(
                "DELETE FROM user_identities WHERE user_id = {target}; \
                 UPDATE users SET password_hash = '$argon2id$local' WHERE id = {target}"
            ),
            "delete" => format!("DELETE FROM users WHERE id = {target}"),
            _ => format!("UPDATE users SET disabled_at = now() WHERE id = {target}"),
        };
        tx.execute_unprepared(&change_sql)
            .await
            .expect("the admin change runs");
        tx.commit().await.expect("the admin change commits");
        let result = save.await.expect("the save task finishes");
        if change == "disable" {
            result.expect("the save updates the disabled row");
            assert_eq!(
                user_access(&db, target).await,
                ("write".to_owned(), false, vec!["acme/x".to_owned()]),
                "{name}"
            );
        } else {
            let error = result.expect_err("the preview changed under the save");
            assert!(
                matches!(error, AuthError::Conflict(ref message) if message.contains("Users changed")),
                "{name}: {error:?}"
            );
            assert_eq!(
                preview_rules(db.connection(), &rules, None)
                    .await
                    .expect("preview after")
                    .gain,
                1,
                "{name}"
            );
            if change == "delete" {
                assert_eq!(
                    count(&db, &format!("users WHERE id = {target}")).await,
                    0,
                    "{name}"
                );
            } else {
                assert_eq!(
                    user_access(&db, target).await,
                    ("read".to_owned(), false, Vec::new()),
                    "{name}"
                );
                assert_eq!(
                    count(
                        &db,
                        &format!("users WHERE id = {target} AND password_hash IS NOT NULL")
                    )
                    .await,
                    1,
                    "{name}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_patch_racing_a_link_conversion_is_refused() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    db.connection()
        .execute_unprepared(
            "INSERT INTO group_mappings \
             (group_name, access_level, all_repos, created_at, updated_at) \
             VALUES ('team', 'write', true, now(), now())",
        )
        .await
        .expect("a rule exists");
    let user = insert_user(&db, "u", true, "read", true, &[], false, Identity::None).await;
    let holder = db.connection().begin().await.expect("a transaction");
    holder
        .execute_unprepared(&format!(
            "SELECT id FROM users WHERE id = {user} FOR UPDATE"
        ))
        .await
        .expect("the conversion holds the row");
    let connection = db.connection().clone();
    let patch = tokio::spawn(async move {
        flakeradar_db::auth::update_user(
            &connection,
            user,
            &UserPatch {
                access_level: Some(AccessLevel::Write),
                all_repos: Some(true),
                repos: None,
            },
            &Caller::cli(),
            None,
            now,
        )
        .await
    });
    wait_for_lock_wait(&db, "SELECT password_hash IS NOT NULL AS local FROM users").await;
    holder
        .execute_unprepared(&format!(
            "UPDATE users SET password_hash = NULL, access_level = 'write', all_repos = false \
             WHERE id = {user}"
        ))
        .await
        .expect("the conversion clears the password");
    holder
        .execute_unprepared(&format!(
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             VALUES ({user}, 'https://issuer.example', 'u', '[\"team\"]'::jsonb, now(), now())"
        ))
        .await
        .expect("the identity");
    holder
        .execute_unprepared(&format!(
            "INSERT INTO user_repos (user_id, repo_name) VALUES ({user}, 'acme/x')"
        ))
        .await
        .expect("the mapped Repo");
    holder.commit().await.expect("the conversion commits");
    let error = patch
        .await
        .expect("the task finishes")
        .expect_err("the PATCH is refused under rules");
    assert!(
        matches!(error, AuthError::Conflict(ref message) if message == "This User's access is set by the Group mapping"),
        "{error:?}"
    );
    assert_eq!(
        user_access(&db, user).await,
        ("write".to_owned(), false, vec!["acme/x".to_owned()]),
        "the mapped access and Scope stay"
    );
}
