//! Verus proof for the `Scope` access rules in auth.rs.
//!
//! Model choices: `RepoName` is `u64` instead of `String`, so the standard
//! library's ordering laws for the set key are available; `BTreeSet::is_subset`
//! has a specification matching its documented subset relation; and
//! `normalize_repo` is an external body whose result is an uninterpreted
//! deterministic function of the input. The proof uses only that determinism.
//! The `contains` precondition is the standard library well-formedness fact
//! `btree_set_inv`, which every `BTreeSet` built by safe operations satisfies.

#![feature(allocator_ext)]

// Rust guideline compliant 2026-07-21

use std::collections::BTreeSet;
use vstd::prelude::*;
use vstd::std_specs::btree::*;

verus! {

broadcast use {
    vstd::laws_cmp::group_laws_cmp,
    vstd::laws_eq::group_laws_eq,
    vstd::std_specs::btree::group_btree_axioms,
};

// The standard library's subset test on a BTreeSet is exactly subset_of on views.
pub assume_specification<T: Ord, A: std::alloc::AllocatorClone>[ BTreeSet::<T, A>::is_subset ](
    self_: &BTreeSet<T, A>,
    other: &BTreeSet<T, A>,
) -> (r: bool)
    ensures
        r <==> self_@.subset_of(other@);

/// Why a Repo name was refused.
#[derive(Clone, PartialEq, Eq, Structural)]
pub struct IdentityError;

/// A normalized Repo name; an arbitrary hashable, ordered key for the proof.
pub type RepoName = u64;

/// The uninterpreted deterministic normalizer.
pub uninterp spec fn normalized(raw: &str) -> Result<RepoName, IdentityError>;

/// The normalizer, treated as a black box with a deterministic result.
#[verifier::external_body]
pub fn normalize_repo(raw: &str) -> (r: Result<RepoName, IdentityError>)
    ensures
        r == normalized(raw),
{
    unimplemented!()
}

/// The Repos a Caller can see and act on: all of them, or a set of names.
pub enum Scope {
    /// Every Repo.
    All,
    /// Only the named Repos.
    Repos(BTreeSet<RepoName>),
}

/// The well-formedness assumption on a `Scope`.
pub open spec fn scope_inv(s: &Scope) -> bool {
    match s {
        Scope::All => true,
        Scope::Repos(names) => btree_set_inv(names),
    }
}

/// Whether `a` covers every Repo in `b`.
pub open spec fn covers_spec(a: &Scope, b: &Scope) -> bool {
    match (a, b) {
        (Scope::All, _) => true,
        (Scope::Repos(_), Scope::All) => false,
        (Scope::Repos(x), Scope::Repos(y)) => y@.subset_of(x@),
    }
}

/// Whether `repo` is inside `s`.
pub open spec fn contains_spec(s: &Scope, repo: &str) -> bool {
    match s {
        Scope::All => true,
        Scope::Repos(names) => match normalized(repo) {
            Ok(name) => names@.contains(name),
            Err(_) => false,
        },
    }
}

impl Scope {
    /// Whether this Scope covers every Repo in `other`.
    pub fn covers(&self, other: &Self) -> (r: bool)
        ensures
            r == covers_spec(self, other),
    {
        match (self, other) {
            (Self::All, _) => true,
            (Self::Repos(_), Self::All) => false,
            (Self::Repos(names), Self::Repos(other)) => other.is_subset(names),
        }
    }

    /// Whether `repo` is inside this Scope.
    pub fn contains(&self, repo: &str) -> (r: bool)
        requires
            scope_inv(self),
        ensures
            r == contains_spec(self, repo),
    {
        match self {
            Self::All => true,
            Self::Repos(names) => normalize_repo(repo).is_ok_and(|name| -> (in_scope: bool)
                ensures in_scope == names@.contains(name)
            { names.contains(&name) }),
        }
    }
}

/// Covers is reflexive.
proof fn covers_reflexive(s: &Scope)
    ensures
        covers_spec(s, s),
{
    match s {
        Scope::All => {}
        Scope::Repos(names) => {
            assert(names@.subset_of(names@));
        }
    }
}

/// Covers is transitive.
proof fn covers_transitive(a: &Scope, b: &Scope, c: &Scope)
    requires
        covers_spec(a, b),
        covers_spec(b, c),
    ensures
        covers_spec(a, c),
{
    match (a, b, c) {
        (Scope::All, _, _) => {}
        (Scope::Repos(_), Scope::All, _) => {}
        (Scope::Repos(_), Scope::Repos(_), Scope::All) => {}
        (Scope::Repos(an), Scope::Repos(bn), Scope::Repos(cn)) => {
            assert(cn@.subset_of(bn@));
            assert(bn@.subset_of(an@));
            assert(cn@.subset_of(an@));
        }
    }
}

/// If `a` covers `b` and `b` contains a Repo, then `a` contains it too.
proof fn covers_contains(a: &Scope, b: &Scope, repo: &str)
    requires
        covers_spec(a, b),
        contains_spec(b, repo),
    ensures
        contains_spec(a, repo),
{
    match (a, b) {
        (Scope::All, _) => {}
        (Scope::Repos(_), Scope::All) => {}
        (Scope::Repos(an), Scope::Repos(bn)) => {
            match normalized(repo) {
                Ok(name) => {
                    assert(bn@.contains(name));
                    assert(bn@.subset_of(an@));
                    assert(an@.contains(name));
                }
                Err(_) => {}
            }
        }
    }
}

} // verus!
