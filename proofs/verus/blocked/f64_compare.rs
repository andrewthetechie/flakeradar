//! Records how Verus treats f64 comparisons: they are uninterpreted in spec
//! code, so even reflexivity does not prove. check.sh does not run this file.

// Rust guideline compliant 2026-07-21

use vstd::prelude::*;

verus! {

proof fn reflexivity(a: f64)
    ensures
        a >= a,
{}

proof fn totality(a: f64, b: f64)
    ensures
        a >= b || a < b,
{}

} // verus!
