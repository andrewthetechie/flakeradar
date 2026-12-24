//! Group mapping evaluation: turns a Rule list and provider groups into access.
//!
//! Rules match provider group names exactly. When several rules match, only the
//! highest Access level counts, and the Scopes of those rules combine. The module
//! is pure logic with no storage or network.

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;

use crate::auth::{AccessLevel, Scope};
use crate::federated::Groups;

/// One Group mapping rule: a provider group name and what it grants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappingRule {
    /// The provider group name, matched exactly and case-sensitively.
    pub group: String,
    /// The Access level the rule grants.
    pub access_level: AccessLevel,
    /// The Scope the rule grants; always [`Scope::All`] for an admin rule.
    pub scope: Scope,
}

/// The access a mapping grants to one User.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedAccess {
    /// The Access level.
    pub access_level: AccessLevel,
    /// The Scope.
    pub scope: Scope,
}

impl MappedAccess {
    /// Builds mapped access from a stored User row.
    ///
    /// An admin or `all_repos` User covers every Repo, as `user_out` reads it.
    #[must_use]
    pub fn from_row(
        access_level: AccessLevel,
        all_repos: bool,
        repos: impl IntoIterator<Item = String>,
    ) -> Self {
        let scope = if all_repos || access_level.is_admin() {
            Scope::All
        } else {
            Scope::Repos(repos.into_iter().collect())
        };
        Self {
            access_level,
            scope,
        }
    }
}

/// What the Group mapping decides for a login or a save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MappingDecision {
    /// No rules exist; the Group mapping has no opinion.
    NoRules,
    /// The matching rules grant this access.
    Access(MappedAccess),
    /// Rules exist, groups are known, and no rule matches.
    NoMatch,
    /// Rules exist and the provider did not send a known group list.
    UnknownGroups,
}

/// How a User's mapped access changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessChange {
    /// The User gains access or a broader Scope and level.
    Gain,
    /// The User loses all access.
    Lose,
    /// The User keeps some access but gets less or different access.
    Change,
    /// The User's access is the same.
    Unchanged,
}

/// Evaluates `rules` against `groups`.
///
/// Empty rules answer [`MappingDecision::NoRules`]. Unknown groups answer
/// [`MappingDecision::UnknownGroups`] when rules exist. Only the matching rules
/// at the highest Access level count; an admin result always covers every Repo.
#[must_use]
pub fn evaluate(rules: &[MappingRule], groups: &Groups) -> MappingDecision {
    if rules.is_empty() {
        return MappingDecision::NoRules;
    }
    let Groups::Known(groups) = groups else {
        return MappingDecision::UnknownGroups;
    };
    let matching: Vec<&MappingRule> = rules
        .iter()
        .filter(|rule| groups.iter().any(|group| group == &rule.group))
        .collect();
    let Some(highest) = matching.iter().map(|rule| rule.access_level).max() else {
        return MappingDecision::NoMatch;
    };
    if highest.is_admin() {
        return MappingDecision::Access(MappedAccess {
            access_level: AccessLevel::Admin,
            scope: Scope::All,
        });
    }
    let mut all = false;
    let mut repos = BTreeSet::new();
    for rule in matching
        .into_iter()
        .filter(|rule| rule.access_level == highest)
    {
        match &rule.scope {
            Scope::All => all = true,
            Scope::Repos(names) => repos.extend(names.iter().cloned()),
        }
    }
    let scope = if all { Scope::All } else { Scope::Repos(repos) };
    MappingDecision::Access(MappedAccess {
        access_level: highest,
        scope,
    })
}

/// Classifies the change from `current` access to `next` mapped access.
///
/// No access at all is [`AccessChange::Lose`]. A strictly broader level and
/// Scope is [`AccessChange::Gain`]. Any other difference, including getting
/// less access while keeping some, is [`AccessChange::Change`].
#[must_use]
pub fn classify_change(current: &MappedAccess, next: Option<&MappedAccess>) -> AccessChange {
    let Some(next) = next else {
        return AccessChange::Lose;
    };
    if current == next {
        return AccessChange::Unchanged;
    }
    if next.access_level >= current.access_level && next.scope.covers(&current.scope) {
        return AccessChange::Gain;
    }
    AccessChange::Change
}
