//! Verus proof for the access-change rule in group_mapping.rs.
//!
//! Model choices: `AccessLevel` is a ranked `u8` (Read < Write < Admin), so
//! Verus's built-in integer ordering models the privilege order; `Scope` is an
//! `All` marker or a 64-bit set of Repo bits, with `covers` as the subset test.
//! The executable `classify_change` body is the same token sequence as the
//! source function.

// Rust guideline compliant 2026-07-21

use vstd::prelude::*;

verus! {

/// The access level, as a ranked integer: Read=0, Write=1, Admin=2.
pub type AccessLevel = u8;

/// The Repos an access covers: all of them, or a bit set of at most 64 Repos.
#[derive(Clone, Copy, PartialEq, Eq, Structural)]
pub enum Scope {
    /// Every Repo.
    All,
    /// The Repos whose bit is set.
    Repos(u64),
}

impl Scope {
    /// Whether `self` covers every Repo in `other`.
    ///
    /// This is a definition, not a proof target: the executable `covers` below
    /// is the same mask expression, and Verus proves no more than that here
    /// (it does not prove the identity with `(b & !a) == 0`). The theorem about
    /// `classify_change` uses only the `ensures` of `covers`, so it holds for
    /// any relation put in its place.
    pub open spec fn covers_spec(&self, other: &Self) -> bool {
        match (self, other) {
            (Scope::All, _) => true,
            (Scope::Repos(_), Scope::All) => false,
            (Scope::Repos(a), Scope::Repos(b)) => (*b & *a) == *b,
        }
    }

    /// Whether `self` covers every Repo in `other`.
    pub fn covers(&self, other: &Self) -> (r: bool)
        ensures
            r == self.covers_spec(other),
    {
        match (self, other) {
            (Scope::All, _) => true,
            (Scope::Repos(_), Scope::All) => false,
            (Scope::Repos(a), Scope::Repos(b)) => (*b & *a) == *b,
        }
    }
}

/// One mapped access: an Access level and a Scope.
#[derive(Clone, Copy, PartialEq, Eq, Structural)]
pub struct MappedAccess {
    /// The Access level.
    pub access_level: AccessLevel,
    /// The Scope.
    pub scope: Scope,
}

/// How a User's mapped access changes.
#[derive(Clone, Copy, PartialEq, Eq, Structural)]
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

/// The classification rule for a current access and an optional next access.
///
/// No access is Lose. Identical access is Unchanged. A next access that is at
/// least the current level and whose Scope covers the current Scope is Gain.
/// Any other difference is Change.
pub open spec fn classify_rule(
    current: &MappedAccess,
    next: Option<&MappedAccess>,
    r: AccessChange,
) -> bool {
    match next {
        None => r == AccessChange::Lose,
        Some(n) => {
            &&& (n.access_level == current.access_level && n.scope == current.scope)
                <==> r == AccessChange::Unchanged
            &&& (r == AccessChange::Gain) <==> (n.access_level >= current.access_level
                && n.scope.covers_spec(&current.scope)
                && !(n.access_level == current.access_level && n.scope == current.scope))
            &&& (r == AccessChange::Change) <==> !(n.access_level >= current.access_level
                && n.scope.covers_spec(&current.scope))
                && !(n.access_level == current.access_level && n.scope == current.scope)
        },
    }
}

/// Classifies the change from `current` access to `next` mapped access.
pub fn classify_change(current: &MappedAccess, next: Option<&MappedAccess>) -> (r: AccessChange)
    ensures
        classify_rule(current, next, r),
{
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

} // verus!
