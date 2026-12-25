// Rust guideline compliant 2026-07-21

//! Kani proof harnesses for the access rules in `auth`.
//!
//! The Caller proofs hold `Scope::All` so the result depends only on kind and
//! access; the Scope proofs use `All` and the empty Repo set, because Kani
//! does not finish a `BTreeSet<String>` with a name in it within the run cap.
//! The `normalize_repo` stub models a name that is already normalized; no
//! committed harness reaches it with a Repos Scope that holds a name.

use std::collections::BTreeSet;

use super::{AccessLevel, Caller, CallerKind, Scope};
use crate::identity::IdentityError;

/// Any access level.
fn any_access() -> AccessLevel {
    match kani::any::<u8>() {
        0 => AccessLevel::Read,
        1 => AccessLevel::Write,
        _ => AccessLevel::Admin,
    }
}

/// Any Caller kind.
fn any_kind() -> CallerKind {
    match kani::any::<u8>() {
        0 => CallerKind::User,
        1 => CallerKind::ApiToken,
        2 => CallerKind::Cli,
        3 => CallerKind::System,
        _ => CallerKind::Anonymous,
    }
}

/// A Caller with arbitrary kind, access and the given Scope. The fields the
/// rules do not read keep fixed empty values.
fn any_caller(scope: Scope) -> Caller {
    Caller {
        kind: any_kind(),
        id: None,
        name: String::new(),
        access: any_access(),
        scope,
        client_name: None,
        secret_id: None,
    }
}

/// Model of `normalize_repo` for inputs that are already a valid lowercase
/// Repo name: the real function would return the input unchanged. The regex
/// implementation hits a Kani 0.69.0 ICE (`regex_automata` thread-local anon
/// const), so this stub is a recorded assumption. Existing unit tests cover
/// normalization itself.
fn normalize_repo_model(raw: &str) -> Result<String, IdentityError> {
    Ok(raw.to_owned())
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(crate::identity::normalize_repo, normalize_repo_model)]
fn caller_with_read_access_cannot_write() {
    let mut caller = any_caller(Scope::All);
    caller.access = AccessLevel::Read;
    for repo in ["acme/app", "beta/app"] {
        assert!(
            !caller.can_write(repo),
            "a Caller with read access never can write"
        );
        assert!(
            caller.can_read(repo),
            "every access level reads the Repos of its Scope, whatever the kind"
        );
        kani::cover!(caller.can_read(repo) && !caller.can_write(repo));
    }
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(crate::identity::normalize_repo, normalize_repo_model)]
fn caller_write_includes_read() {
    let caller = any_caller(Scope::All);
    for repo in ["acme/app", "beta/app"] {
        if caller.can_write(repo) {
            assert!(
                caller.can_read(repo),
                "a Caller that can write a Repo can also read it"
            );
        }
        kani::cover!(caller.can_write(repo));
        kani::cover!(!caller.can_write(repo));
    }
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(crate::identity::normalize_repo, normalize_repo_model)]
fn access_level_write_includes_read() {
    let level = any_access();
    if level.can_write() {
        assert!(level.can_read(), "write access includes read access");
    }
    assert!(level.can_read(), "every access level can read");
    kani::cover!(level == AccessLevel::Read);
    kani::cover!(level == AccessLevel::Admin);
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(crate::identity::normalize_repo, normalize_repo_model)]
fn caller_human_write_holds_only_for_a_user() {
    let caller = any_caller(Scope::All);
    if caller.can_make_human_write() {
        assert_eq!(
            caller.kind,
            CallerKind::User,
            "only a User may make a human-only write"
        );
        assert!(
            caller.access.can_write(),
            "human-only write needs write access"
        );
    }
    if caller.kind != CallerKind::User || !caller.access.can_write() {
        assert!(!caller.can_make_human_write());
    }
    kani::cover!(caller.can_make_human_write());
    kani::cover!(caller.kind == CallerKind::User && !caller.can_make_human_write());
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(crate::identity::normalize_repo, normalize_repo_model)]
fn caller_admin_session_holds_only_for_an_admin_user() {
    let caller = any_caller(Scope::All);
    assert_eq!(
        caller.is_admin_session(),
        caller.kind == CallerKind::User && caller.access == AccessLevel::Admin,
        "an admin session is an admin User and nothing else"
    );
    if caller.is_admin_session() {
        assert_eq!(caller.kind, CallerKind::User);
        assert_eq!(caller.access, AccessLevel::Admin);
    }
    kani::cover!(caller.is_admin_session());
    kani::cover!(!caller.is_admin_session() && caller.access == AccessLevel::Admin);
}

#[kani::proof]
#[kani::unwind(3)]
#[kani::stub(crate::identity::normalize_repo, normalize_repo_model)]
fn built_in_admin_callers_are_not_admin_sessions() {
    for caller in [Caller::cli(), Caller::system()] {
        assert!(caller.access.is_admin(), "internal Callers hold Admin");
        assert_ne!(
            caller.kind,
            CallerKind::User,
            "internal Callers are not User sessions"
        );
        assert!(
            !caller.is_admin_session(),
            "an internal Caller is not an admin User session"
        );
        assert!(
            !caller.can_make_human_write(),
            "an internal Caller cannot make a human-only write"
        );
    }
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(crate::identity::normalize_repo, normalize_repo_model)]
fn an_api_token_can_hold_admin_access_but_is_not_an_admin_session() {
    let token = Caller::api_token(1, "t", AccessLevel::Admin, Scope::all(), 2);
    assert!(token.access.is_admin());
    assert!(token.can_write("acme/app"));
    assert!(!token.is_admin_session());
    assert!(!token.can_make_human_write());
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(crate::identity::normalize_repo, normalize_repo_model)]
fn scope_all_covers_every_scope_and_contains_its_names() {
    let all = Scope::All;
    let empty = Scope::Repos(BTreeSet::new());
    assert!(all.covers(&all), "All covers All");
    assert!(all.covers(&empty), "All covers the empty Repo set");
    assert!(all.contains("acme/app"), "All contains a Repo name");
    assert!(
        !empty.contains("acme/app"),
        "the empty set contains nothing"
    );
    assert!(empty.covers(&empty), "covers is reflexive on the empty set");
    kani::cover!(all.covers(&empty));
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(crate::identity::normalize_repo, normalize_repo_model)]
fn scope_repos_empty_never_covers_all() {
    let empty = Scope::Repos(BTreeSet::new());
    assert!(!empty.covers(&Scope::all()), "a Repo list never covers All");
}

#[kani::proof]
#[kani::unwind(2)]
#[kani::stub(crate::identity::normalize_repo, normalize_repo_model)]
fn caller_write_requires_scope_containing_the_repo() {
    let empty = Scope::Repos(BTreeSet::new());
    let writer = Caller::user(1, "writer", AccessLevel::Write, empty);
    assert!(
        !writer.can_write("acme/app"),
        "an empty Scope cannot write any Repo"
    );
    assert!(!writer.can_read("acme/app"));
    kani::cover!(!writer.can_write("acme/app"));
}
