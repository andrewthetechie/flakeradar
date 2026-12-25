//! Provider-login age and access reads on MCP access tokens and refresh tokens.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the stale check refuses or consumes wrongly"
)]

use chrono::Duration;
use flakeradar_core::auth::{AccessLevel, Caller, Scope};
use flakeradar_db::auth::{self as db_auth, UserPatch, hash_secret};
use flakeradar_db::oauth::{self, Refresh, Refusal};
use flakeradar_db::{DbSettings, connect_session};
use flakeradar_test_support::{FIXTURE_INSTANT, TestDb, database_name, wait_until};
use sea_orm::{ConnectionTrait, DatabaseConnection, Statement, Value};

const RESOURCE: &str = "https://flake.example/mcp/";

async fn count(db: &TestDb, sql: &str) -> i64 {
    db.connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            format!("SELECT count(*) AS total FROM {sql}"),
        ))
        .await
        .expect("count runs")
        .expect("one row")
        .try_get("", "total")
        .expect("a total")
}

/// A one-connection session whose `application_name` is `name`.
async fn session_named(db: &TestDb, name: &str) -> DatabaseConnection {
    let session = connect_session(db.url(), DbSettings::default())
        .await
        .expect("a session opens");
    session
        .query_one_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT set_config('application_name', $1, false) AS name",
            [Value::from(name)],
        ))
        .await
        .expect("the application name sets")
        .expect("set_config answers a row");
    session
}

/// Takes session advisory lock `key` on a connection of its own.
async fn hold_advisory(db: &TestDb, key: i64) -> DatabaseConnection {
    let session = connect_session(db.url(), DbSettings::default())
        .await
        .expect("a holder session opens");
    session
        .execute_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT pg_advisory_lock($1)",
            [Value::from(key)],
        ))
        .await
        .expect("the holder takes the advisory lock");
    session
}

/// Releases `key` and closes the holder session.
async fn release_advisory(session: DatabaseConnection, key: i64) {
    session
        .query_one_raw(Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT pg_advisory_unlock($1) AS released",
            [Value::from(key)],
        ))
        .await
        .expect("the holder releases the advisory lock")
        .expect("pg_advisory_unlock answers a row");
    session.close().await.expect("the holder session closes");
}

/// Waits until the session named `app` waits on advisory lock `key`.
async fn wait_named_advisory(db: &TestDb, app: &str, key: i64) {
    let connection = db.connection().clone();
    let app = app.to_owned();
    wait_until(
        "the named session waits on the staged advisory lock",
        || {
            let connection = connection.clone();
            let app = app.clone();
            async move {
                let row = connection
                    .query_one_raw(Statement::from_sql_and_values(
                        sea_orm::DbBackend::Postgres,
                        "SELECT count(*)::bigint AS n \
                       FROM pg_stat_activity a JOIN pg_locks l ON l.pid = a.pid \
                      WHERE a.datname = current_database() \
                        AND a.application_name = $1 \
                        AND a.wait_event_type = 'Lock' \
                        AND l.locktype = 'advisory' AND NOT l.granted \
                        AND l.classid = 0 AND l.objid::bigint = $2 AND l.objsubid = 1",
                        [Value::from(app), Value::from(key)],
                    ))
                    .await
                    .expect("the lock wait query runs")
                    .expect("the lock wait query answers");
                row.try_get::<i64>("", "n").expect("a count") > 0
            }
        },
    )
    .await;
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one test covers the federated access, refresh and login-again rules"
)]
async fn a_federated_user_access_and_refresh_stop_at_the_provider_login_age() {
    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let later = now + Duration::hours(25);
    let access = "access-secret";
    let refresh_token = "refresh-secret";
    db.connection()
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, \
              created_by_name, last_provider_login_at) \
             VALUES ('fed', 'fed', NULL, 'read', true, now(), 'test', to_timestamp(1600000000))",
        )
        .await
        .expect("federated User");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO oauth_grants \
             (user_id, client_id, client_name, resource, read_only, created_at) \
             SELECT id, 'client-1', 'Client', '{RESOURCE}', false, now() FROM users LIMIT 1"
        ))
        .await
        .expect("grant");
    for (secret, kind, expires) in [
        (access, "access", "to_timestamp(1600000000 + 86400 * 30)"),
        (
            refresh_token,
            "refresh",
            "to_timestamp(1600000000 + 86400 * 30)",
        ),
    ] {
        db.connection()
            .execute_unprepared(&format!(
                "INSERT INTO oauth_tokens \
                 (secret_hash, grant_id, kind, read_only, expires_at) \
                 SELECT '{}', id, '{kind}', false, {expires} FROM oauth_grants LIMIT 1",
                hash_secret(secret)
            ))
            .await
            .expect("token");
    }

    let found = oauth::authenticate(db.connection(), access, RESOURCE, now, Duration::hours(24))
        .await
        .expect("auth")
        .expect("token");
    assert!(!found.provider_login_stale);
    let stale = oauth::authenticate(
        db.connection(),
        access,
        RESOURCE,
        later,
        Duration::hours(24),
    )
    .await
    .expect("auth")
    .expect("token");
    assert!(stale.provider_login_stale);

    let refused = oauth::refresh(
        db.connection(),
        Refresh {
            token: refresh_token,
            client_id: "client-1",
            write: None,
            resource: RESOURCE,
            ip: None,
        },
        later,
        Duration::hours(24),
    )
    .await
    .expect("refresh");
    assert!(
        matches!(refused, Err(Refusal::ProviderLoginStale)),
        "{refused:?}"
    );
    assert_eq!(
        count(
            &db,
            "oauth_tokens WHERE secret_hash = 'bad' OR (used_at IS NOT NULL)"
        )
        .await,
        0,
        "a stale refresh consumes nothing"
    );
    assert_eq!(count(&db, "oauth_grants").await, 1);
    let audit = count(
        &db,
        "audit_events WHERE detail ->> 'reason' = 'refresh_reuse'",
    )
    .await;
    assert_eq!(audit, 0, "a stale refresh is not token reuse");

    db.connection()
        .execute_unprepared(
            "UPDATE users SET last_provider_login_at = to_timestamp(1600000000 + 25 * 3600)",
        )
        .await
        .expect("fresh provider login");
    let works = oauth::refresh(
        db.connection(),
        Refresh {
            token: refresh_token,
            client_id: "client-1",
            write: None,
            resource: RESOURCE,
            ip: None,
        },
        later,
        Duration::hours(24),
    )
    .await
    .expect("refresh");
    assert!(works.is_ok(), "{works:?}");
}

/// An OAuth request does not combine one Access state with another state's Repos.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the scenario stages the Access change between the reads and checks the resolved Access"
)]
async fn oauth_authentication_reads_access_and_repos_atomically() {
    const KEY: i64 = 726_320_031;
    const ACCESS: &str = "access-secret";

    let db = TestDb::new().await.expect("a test database");
    let now = FIXTURE_INSTANT.fixed_offset();
    let user_id = db
        .connection()
        .query_one_raw(Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, \
              created_by_name) \
             VALUES ('ada', 'ada', '$argon2id$placeholder', 'write', false, now(), 'test') \
             RETURNING id"
                .to_owned(),
        ))
        .await
        .expect("the User inserts")
        .expect("one id row")
        .try_get("", "id")
        .expect("an id");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO user_repos (user_id, repo_name) VALUES ({user_id}, 'acme/one')"
        ))
        .await
        .expect("the first Repo inserts");
    db.connection()
        .execute_unprepared(&format!(
            "INSERT INTO oauth_grants \
             (user_id, client_id, client_name, resource, read_only, created_at) \
             VALUES ({user_id}, 'client-1', 'Client', '{RESOURCE}', false, now()); \
             INSERT INTO oauth_tokens \
             (secret_hash, grant_id, kind, read_only, expires_at) \
             SELECT '{}', id, 'access', false, now() + interval '30 days' \
               FROM oauth_grants WHERE user_id = {user_id} LIMIT 1",
            hash_secret(ACCESS)
        ))
        .await
        .expect("the grant and access token insert");

    db.connection()
        .execute_unprepared(&format!(
            "CREATE FUNCTION pause_oauth_access() RETURNS boolean LANGUAGE plpgsql AS $$ \
             BEGIN \
               IF current_setting('application_name', true) = 'oauth-auth' THEN \
                 PERFORM pg_advisory_xact_lock({KEY}); \
               END IF; \
               RETURN true; \
             END $$; \
             ALTER TABLE users ENABLE ROW LEVEL SECURITY; \
             ALTER TABLE users FORCE ROW LEVEL SECURITY; \
             CREATE POLICY pause_oauth_users ON users FOR ALL \
             USING (pause_oauth_access()) WITH CHECK (true)"
        ))
        .await
        .expect("the access pause policy installs");
    let role = format!("pause_role_{}", database_name(&db).await);
    db.connection()
        .execute_unprepared(&format!(
            "CREATE ROLE {role} NOLOGIN NOSUPERUSER NOBYPASSRLS; \
             GRANT USAGE ON SCHEMA public TO {role}; \
             GRANT ALL PRIVILEGES ON ALL TABLES IN SCHEMA public TO {role}; \
             GRANT ALL PRIVILEGES ON ALL SEQUENCES IN SCHEMA public TO {role}; \
             GRANT EXECUTE ON FUNCTION pause_oauth_access() TO {role}"
        ))
        .await
        .expect("the limited role installs");
    let holder = hold_advisory(&db, KEY).await;
    let oauth_session = session_named(&db, "oauth-auth").await;
    oauth_session
        .execute_unprepared(&format!("SET ROLE {role}"))
        .await
        .expect("the OAuth session takes the limited role");
    let oauth_task = tokio::spawn(async move {
        let answer =
            oauth::authenticate(&oauth_session, ACCESS, RESOURCE, now, Duration::hours(24)).await;
        (answer, oauth_session)
    });
    wait_named_advisory(&db, "oauth-auth", KEY).await;

    let patch = UserPatch {
        access_level: Some(AccessLevel::Read),
        all_repos: None,
        repos: Some(vec!["acme/one".to_owned(), "acme/two".to_owned()]),
    };
    let updated = db_auth::update_user(db.connection(), user_id, &patch, &Caller::cli(), None, now)
        .await
        .expect("the Access change commits");
    assert_eq!(updated.access_level, AccessLevel::Read);
    assert_eq!(
        updated.repos,
        vec!["acme/one".to_owned(), "acme/two".to_owned()]
    );

    release_advisory(holder, KEY).await;
    let (answer, oauth_session) = oauth_task.await.expect("the OAuth task finishes");
    oauth_session
        .close()
        .await
        .expect("the OAuth session closes");
    db.connection()
        .execute_unprepared(&format!("DROP OWNED BY {role}; DROP ROLE {role}"))
        .await
        .expect("the limited role drops");

    let found = answer.expect("auth runs").expect("the token resolves");
    assert_eq!(found.level, AccessLevel::Write);
    assert!(
        matches!(&found.scope, Scope::Repos(repos) if repos.contains("acme/one") && !repos.contains("acme/two")),
        "the Access level and Repo list come from one committed state, got {:?}",
        found.scope
    );
}
