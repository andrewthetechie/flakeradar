// Rust guideline compliant 2026-07-21

//! Kani proof harnesses for the numeric argument ranges in `args`.

use super::{
    PAGE_MAX, RangeRefusal, executions_limit, listing_limit, new_within_days, page, page_size,
};
use flakeradar_core::limits::{LIST_LIMIT_MAX, NEW_WITHIN_DAYS_MAX};
use flakeradar_db::reads::MAX_EXECUTIONS_LIMIT;

fn refusal(field: &'static str, value: i64, min: i64, max: i64) -> Result<(), RangeRefusal> {
    Err(RangeRefusal {
        field,
        value,
        min,
        max,
    })
}

#[kani::proof]
#[kani::unwind(20)]
fn page_accepts_exactly_its_range() {
    assert_eq!(PAGE_MAX, i64::MAX / LIST_LIMIT_MAX);
    let value: i64 = kani::any();
    let expected = if (1..=PAGE_MAX).contains(&value) {
        Ok(())
    } else {
        refusal("page", value, 1, PAGE_MAX)
    };
    assert_eq!(page(value), expected);
    kani::cover!(page(value).is_ok());
    kani::cover!(value == PAGE_MAX);
    kani::cover!(page(value).is_err());
}

#[kani::proof]
#[kani::unwind(20)]
fn page_size_accepts_exactly_its_range() {
    let value: i64 = kani::any();
    let expected = if (1..=LIST_LIMIT_MAX).contains(&value) {
        Ok(())
    } else {
        refusal("page_size", value, 1, LIST_LIMIT_MAX)
    };
    assert_eq!(page_size(value), expected);
    kani::cover!(value == LIST_LIMIT_MAX);
    kani::cover!(page_size(value).is_err());
}

#[kani::proof]
#[kani::unwind(20)]
fn listing_limit_accepts_exactly_its_range() {
    let value: i64 = kani::any();
    let expected = if (1..=LIST_LIMIT_MAX).contains(&value) {
        Ok(())
    } else {
        refusal("limit", value, 1, LIST_LIMIT_MAX)
    };
    assert_eq!(listing_limit(value), expected);
    kani::cover!(value == LIST_LIMIT_MAX);
    kani::cover!(listing_limit(value).is_err());
}

#[kani::proof]
#[kani::unwind(20)]
fn executions_limit_accepts_exactly_its_range() {
    let value: i64 = kani::any();
    let expected = if (1..=MAX_EXECUTIONS_LIMIT).contains(&value) {
        Ok(())
    } else {
        refusal("limit", value, 1, MAX_EXECUTIONS_LIMIT)
    };
    assert_eq!(executions_limit(value), expected);
    kani::cover!(value == MAX_EXECUTIONS_LIMIT);
    kani::cover!(executions_limit(value).is_err());
}

#[kani::proof]
#[kani::unwind(20)]
fn new_within_days_accepts_exactly_its_range() {
    let value: i64 = kani::any();
    let expected = if (1..=NEW_WITHIN_DAYS_MAX).contains(&value) {
        Ok(())
    } else {
        refusal("new_within_days", value, 1, NEW_WITHIN_DAYS_MAX)
    };
    assert_eq!(new_within_days(value), expected);
    kani::cover!(value == NEW_WITHIN_DAYS_MAX);
    kani::cover!(new_within_days(value).is_err());
}

/// The row offset a page and size compute never overflows an `i64` when both
/// arguments passed their own rules.
#[kani::proof]
#[kani::unwind(20)]
fn an_accepted_page_and_size_cannot_overflow_the_offset() {
    let p: i64 = kani::any();
    let s: i64 = kani::any();
    kani::assume(page(p).is_ok());
    kani::assume(page_size(s).is_ok());
    let offset = (p - 1).checked_mul(s);
    assert!(
        offset.is_some(),
        "the accepted page and page size must not overflow (page - 1) * size"
    );
    kani::cover!(p == PAGE_MAX && s == LIST_LIMIT_MAX);
}
