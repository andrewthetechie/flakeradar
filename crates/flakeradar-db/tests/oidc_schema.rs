//! The identity schema: optional passwords, identities, links and the trigger
//! that refuses a User with both a password and an identity.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when the schema refuses or accepts the wrong row"
)]

use flakeradar_test_support::TestDb;
use sea_orm::ConnectionTrait;

#[tokio::test]
async fn password_and_identity_are_mutually_exclusive_in_both_directions() {
    let db = TestDb::new().await.expect("a migrated test database");
    let connection = db.connection();

    connection
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
             VALUES ('pending', 'pending', NULL, 'read', true, now(), 'test'), \
                    ('local', 'local', '$argon2id$placeholder', 'read', true, now(), 'test')",
        )
        .await
        .expect("a password-less and a local User are valid");

    connection
        .execute_unprepared(
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             SELECT id, 'https://issuer.example', 'subject-1', '[]'::jsonb, now(), now() \
               FROM users WHERE username_key = 'pending'",
        )
        .await
        .expect("a federated User has an identity and no password");

    let refused = connection
        .execute_unprepared(
            "UPDATE users SET password_hash = '$argon2id$new' WHERE username_key = 'pending'",
        )
        .await
        .expect_err("a federated User cannot also get a password");
    assert!(
        refused
            .to_string()
            .contains("password and a provider identity"),
        "{refused}"
    );

    let refused = connection
        .execute_unprepared(
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             SELECT id, 'https://issuer.example', 'subject-2', NULL, now(), now() \
               FROM users WHERE username_key = 'local'",
        )
        .await
        .expect_err("a local User cannot also get an identity");
    assert!(
        refused
            .to_string()
            .contains("password and a provider identity"),
        "{refused}"
    );

    connection
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
             VALUES ('other', 'other', NULL, 'read', true, now(), 'test')",
        )
        .await
        .expect("a second pending User");
    let refused = connection
        .execute_unprepared(
            "INSERT INTO user_identities \
             (user_id, issuer, subject, groups, created_at, updated_at) \
             SELECT id, 'https://issuer.example', 'subject-1', NULL, now(), now() \
               FROM users WHERE username_key = 'other'",
        )
        .await
        .expect_err("issuer and subject identify one identity");
    assert!(refused.to_string().contains("duplicate key"), "{refused}");
}

#[tokio::test]
async fn a_user_holds_one_unused_link_and_a_used_link_is_kept() {
    let db = TestDb::new().await.expect("a migrated test database");
    let connection = db.connection();
    connection
        .execute_unprepared(
            "INSERT INTO users \
             (username, username_key, password_hash, access_level, all_repos, created_at, created_by_name) \
             VALUES ('pending', 'pending', NULL, 'read', true, now(), 'test')",
        )
        .await
        .expect("a pending User");
    connection
        .execute_unprepared(
            "INSERT INTO user_login_links (user_id, secret_hash, created_at, expires_at) \
             SELECT id, repeat('a', 64), now(), now() + interval '7 days' FROM users",
        )
        .await
        .expect("the first link is stored");
    let refused = connection
        .execute_unprepared(
            "INSERT INTO user_login_links (user_id, secret_hash, created_at, expires_at) \
             SELECT id, repeat('b', 64), now(), now() + interval '7 days' FROM users",
        )
        .await
        .expect_err("one unused link per User");
    assert!(refused.to_string().contains("duplicate key"), "{refused}");
    connection
        .execute_unprepared(
            "UPDATE user_login_links SET used_at = now() WHERE secret_hash = repeat('a', 64)",
        )
        .await
        .expect("spend the link");
    connection
        .execute_unprepared(
            "INSERT INTO user_login_links (user_id, secret_hash, created_at, expires_at) \
             SELECT id, repeat('b', 64), now(), now() + interval '7 days' FROM users",
        )
        .await
        .expect("a spent link no longer holds the slot");
}
