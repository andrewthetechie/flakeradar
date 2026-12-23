//! Group mapping evaluation, change classification and DTO shapes.

// Rust guideline compliant 2026-07-21

#![expect(
    clippy::expect_used,
    reason = "a test fails loudly when a fixture or JSON value is wrong"
)]

use flakeradar_core::account::{
    GroupMappingPreviewOut, GroupMappingRuleIn, GroupMappingRuleOut, GroupMappingUpdateIn,
};
use flakeradar_core::auth::{AccessLevel, Scope};
use flakeradar_core::federated::Groups;
use flakeradar_core::group_mapping::{
    AccessChange, MappedAccess, MappingDecision, MappingRule, classify_change, evaluate,
};

fn rule(group: &str, level: AccessLevel, all: bool, repos: &[&str]) -> MappingRule {
    let scope = if all {
        Scope::All
    } else {
        Scope::from_repos(repos.iter().map(|repo| (*repo).to_owned()))
            .expect("valid test Repo names")
    };
    MappingRule {
        group: group.to_owned(),
        access_level: level,
        scope,
    }
}

fn access(level: AccessLevel, scope: Scope) -> MappingDecision {
    MappingDecision::Access(MappedAccess {
        access_level: level,
        scope,
    })
}

fn repos(names: &[&str]) -> Scope {
    Scope::from_repos(names.iter().map(|name| (*name).to_owned())).expect("valid test Repo names")
}

fn known(groups: &[&str]) -> Groups {
    Groups::Known(groups.iter().map(|g| (*g).to_owned()).collect())
}

#[test]
fn empty_rules_answer_no_rules_for_every_group_kind() {
    assert_eq!(evaluate(&[], &known(&["team-a"])), MappingDecision::NoRules);
    assert_eq!(evaluate(&[], &known(&[])), MappingDecision::NoRules);
    assert_eq!(evaluate(&[], &Groups::Unknown), MappingDecision::NoRules);
}

#[test]
fn unknown_groups_answer_unknown_groups_when_rules_exist() {
    let rules = [rule("team-a", AccessLevel::Read, true, &[])];
    assert_eq!(
        evaluate(&rules, &Groups::Unknown),
        MappingDecision::UnknownGroups
    );
}

#[test]
fn known_empty_groups_answer_no_match() {
    let rules = [rule("team-a", AccessLevel::Read, true, &[])];
    assert_eq!(evaluate(&rules, &known(&[])), MappingDecision::NoMatch);
    assert_eq!(
        evaluate(&rules, &known(&["team-b"])),
        MappingDecision::NoMatch
    );
}

#[test]
fn matching_is_exact_and_case_sensitive() {
    let rules = [rule("Team-A", AccessLevel::Write, true, &[])];
    assert_eq!(
        evaluate(&rules, &known(&["team-a"])),
        MappingDecision::NoMatch
    );
    assert_eq!(
        evaluate(&rules, &known(&["Team-A"])),
        access(AccessLevel::Write, Scope::All)
    );
}

#[test]
fn the_prd_examples_use_only_the_highest_level_and_combine_repos() {
    let write_x = rule("x", AccessLevel::Write, false, &["acme/x"]);
    let read_all = rule("r", AccessLevel::Read, true, &[]);
    assert_eq!(
        evaluate(&[write_x.clone(), read_all.clone()], &known(&["x", "r"])),
        access(AccessLevel::Write, repos(&["acme/x"])),
        "write on X and read on all Repos gives write on X only"
    );

    let write_y = rule("y", AccessLevel::Write, false, &["acme/y"]);
    assert_eq!(
        evaluate(&[write_x.clone(), write_y], &known(&["x", "y"])),
        access(AccessLevel::Write, repos(&["acme/x", "acme/y"])),
        "write on X and write on Y gives write on both"
    );

    let admin = rule("boss", AccessLevel::Admin, true, &[]);
    assert_eq!(
        evaluate(
            &[admin, write_x.clone(), read_all],
            &known(&["boss", "x", "r"])
        ),
        access(AccessLevel::Admin, Scope::All),
        "admin and read on X gives admin on all Repos"
    );
}

#[test]
fn lower_level_rules_are_ignored_even_with_a_broader_scope() {
    let write_x = rule("x", AccessLevel::Write, false, &["acme/x"]);
    let read_all = rule("r", AccessLevel::Read, true, &[]);
    assert_eq!(
        evaluate(&[read_all, write_x], &known(&["x", "r"])),
        access(AccessLevel::Write, repos(&["acme/x"]))
    );
}

#[test]
fn read_rules_combine_and_any_all_scope_wins() {
    let read_x = rule("x", AccessLevel::Read, false, &["acme/x"]);
    let read_y = rule("y", AccessLevel::Read, false, &["acme/y"]);
    let read_all = rule("all", AccessLevel::Read, true, &[]);
    assert_eq!(
        evaluate(&[read_x.clone(), read_y.clone()], &known(&["x", "y"])),
        access(AccessLevel::Read, repos(&["acme/x", "acme/y"]))
    );
    assert_eq!(
        evaluate(&[read_x, read_y, read_all], &known(&["x", "y", "all"])),
        access(AccessLevel::Read, Scope::All)
    );
}

#[test]
fn admin_rules_always_cover_every_repo() {
    let rule = rule("boss", AccessLevel::Admin, false, &["acme/x"]);
    assert_eq!(
        evaluate(&[rule], &known(&["boss"])),
        access(AccessLevel::Admin, Scope::All)
    );
}

#[test]
fn scope_covers_compares_lists_and_all() {
    assert!(Scope::All.covers(&Scope::All));
    assert!(Scope::All.covers(&repos(&["acme/x"])));
    assert!(!repos(&["acme/x"]).covers(&Scope::All));
    assert!(repos(&["acme/x", "acme/y"]).covers(&repos(&["acme/x"])));
    assert!(repos(&["acme/x"]).covers(&repos(&["acme/x"])));
    assert!(!repos(&["acme/x"]).covers(&repos(&["acme/y"])));
    assert!(!repos(&["acme/x"]).covers(&repos(&["acme/x", "acme/y"])));
}

#[test]
fn classify_change_separates_no_access_from_less_or_different_access() {
    let current = MappedAccess::from_row(
        AccessLevel::Write,
        false,
        ["acme/x".to_owned(), "acme/y".to_owned()],
    );
    assert_eq!(
        classify_change(&current, None),
        AccessChange::Lose,
        "no mapped access is Lose"
    );
    assert_eq!(
        classify_change(&current, Some(&current)),
        AccessChange::Unchanged
    );
    let broader = MappedAccess::from_row(AccessLevel::Admin, true, Vec::new());
    assert_eq!(
        classify_change(&current, Some(&broader)),
        AccessChange::Gain
    );
    let read_x = MappedAccess::from_row(AccessLevel::Read, false, ["acme/x".to_owned()]);
    assert_eq!(
        classify_change(&current, Some(&read_x)),
        AccessChange::Change,
        "a User who keeps some access but less is Change"
    );
    let write_z = MappedAccess::from_row(AccessLevel::Write, false, ["acme/z".to_owned()]);
    assert_eq!(
        classify_change(&current, Some(&write_z)),
        AccessChange::Change,
        "incomparable access is Change"
    );
    let write_x = MappedAccess::from_row(AccessLevel::Write, false, ["acme/x".to_owned()]);
    assert_eq!(
        classify_change(&current, Some(&write_x)),
        AccessChange::Change,
        "dropping one Repo is Change"
    );
    let same_level_all = MappedAccess::from_row(AccessLevel::Write, true, Vec::new());
    assert_eq!(
        classify_change(&current, Some(&same_level_all)),
        AccessChange::Gain
    );
}

#[test]
fn from_row_forces_all_repos_for_an_admin() {
    let admin = MappedAccess::from_row(AccessLevel::Admin, false, ["acme/x".to_owned()]);
    assert_eq!(admin.scope, Scope::All);
    let limited = MappedAccess::from_row(AccessLevel::Read, true, ["acme/x".to_owned()]);
    assert_eq!(limited.scope, Scope::All);
    let read = MappedAccess::from_row(AccessLevel::Read, false, ["acme/x".to_owned()]);
    assert_eq!(read.scope, repos(&["acme/x"]));
}

#[test]
fn group_mapping_dtos_round_trip_and_require_expected_fields() {
    let preview = GroupMappingPreviewOut {
        gain: 1,
        lose: 2,
        change: 3,
        unknown_groups: 4,
        admins_local: 2,
        admins_after: 5,
        admins_unknown_groups: 6,
        actor_loses_access: true,
    };
    let body = GroupMappingUpdateIn {
        rules: vec![GroupMappingRuleIn {
            group: "team-a".to_owned(),
            access_level: AccessLevel::Write,
            all_repos: false,
            repos: vec!["acme/x".to_owned()],
        }],
        expected: preview,
        expected_before: vec![GroupMappingRuleOut {
            group: "old".to_owned(),
            access_level: AccessLevel::Read,
            all_repos: true,
            repos: Vec::new(),
        }],
    };
    let json = serde_json::to_value(&body).expect("the body serializes");
    assert_eq!(json["expected"]["admins_after"], 5);
    assert_eq!(json["expected"]["actor_loses_access"], true);
    let parsed: GroupMappingUpdateIn = serde_json::from_value(json).expect("the body parses");
    assert_eq!(parsed, body);

    let missing: Result<GroupMappingUpdateIn, _> = serde_json::from_str(
        r#"{"rules":[],"expected_before":[],"expected":{"gain":0,"lose":0,"change":0,"unknown_groups":0,"admins_after":0,"admins_unknown_groups":0,"actor_loses_access":false}}"#,
    );
    assert!(missing.is_err(), "expected must carry every counter");
}
