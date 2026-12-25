//! Verus proof for the forwarded-address scan in caller.rs `client_ip`.
//!
//! The model takes a peer and a sequence of `(address, is_trusted)` pairs
//! instead of `IpAddr`, `HeaderMap` and `IpNet`. It proves the scan rule over
//! that sequence: a None peer gives None; an untrusted peer returns the peer
//! and ignores the header; a trusted peer returns the first untrusted entry
//! from the right, or the peer when every entry is trusted. Header parsing,
//! the UTF-8 checks that fall back to the peer on an unreadable line or entry,
//! `IpAddr::to_canonical` and `forwarded_address` are not part of this proof.

// Rust guideline compliant 2026-07-21

use vstd::prelude::*;

verus! {

pub open spec fn scan_from_right(entries: Seq<(u64, bool)>, count: nat) -> Option<u64>
    decreases count,
{
    if count == 0 {
        None
    } else if !entries[count - 1].1 {
        Some(entries[count - 1].0)
    } else {
        scan_from_right(entries, (count - 1) as nat)
    }
}

pub open spec fn expected_after_count(peer: Option<(u64, bool)>, entries: Seq<(u64, bool)>, count: nat) -> Option<u64> {
    match peer {
        None => None,
        Some((address, trusted)) => {
            if !trusted {
                Some(address)
            } else {
                match scan_from_right(entries, count) {
                    Some(found) => Some(found),
                    None => Some(address),
                }
            }
        }
    }
}

pub open spec fn expected(peer: Option<(u64, bool)>, entries: Seq<(u64, bool)>) -> Option<u64> {
    expected_after_count(peer, entries, entries.len())
}

proof fn lemma_all_trusted(entries: Seq<(u64, bool)>, count: nat)
    requires
        count <= entries.len(),
        forall|j: int| 0 <= j < count ==> entries[j].1,
    ensures
        scan_from_right(entries, count) is None,
    decreases count,
{
    if count > 0 {
        lemma_all_trusted(entries, (count - 1) as nat);
    }
}

pub fn client_ip(peer: Option<(u64, bool)>, forwarded: &[(u64, bool)]) -> (r: Option<u64>)
    ensures
        r == expected(peer, forwarded@),
{
    let Some(current_peer) = peer else {
        return None;
    };
    if !current_peer.1 {
        return Some(current_peer.0);
    }
    proof {
        assert(peer == Some(current_peer));
    }
    for entry in iter: forwarded.iter().rev()
        invariant
            iter.index() <= forwarded@.len(),
            peer == Some(current_peer),
            current_peer.1,
            forall|j: int|
                forwarded@.len() - iter.index() <= j < forwarded@.len() ==> forwarded@[j].1,
            expected(Some(current_peer), forwarded@) == expected_after_count(
                Some(current_peer),
                forwarded@,
                (forwarded@.len() - iter.index()) as nat,
            ),
        ensures
            forall|j: int| 0 <= j < forwarded@.len() ==> forwarded@[j].1,
    {
        proof {
            let i = forwarded@.len() - iter.index();
            assert(0 < i <= forwarded@.len());
            assert(iter.seq()[iter.index() as int] == forwarded@[i - 1]);
            assert(*entry == forwarded@[i - 1]);
        }
        if !entry.1 {
            proof {
                assert(scan_from_right(
                    forwarded@,
                    (forwarded@.len() - iter.index()) as nat,
                ) == Some(entry.0));
            }
            return Some(entry.0);
        }
    }
    proof {
        lemma_all_trusted(forwarded@, forwarded@.len());
        assert(expected(Some(current_peer), forwarded@) == Some(current_peer.0));
    }
    Some(current_peer.0)
}

} // verus!
