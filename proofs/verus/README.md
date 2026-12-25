# Verus proofs

These proofs are outside the Cargo workspace. Nothing in `crates/` or the root
`Cargo.toml` references them.

## Run

Install the official Verus release `0.2026.12.20.7c69201` (x86 Linux zip) and
the Rust toolchain it asks for, `1.100.1-x86_64-unknown-linux-gnu` (the same
version as `rust-toolchain.toml`). Then:

```sh
VERUS=/path/to/verus proofs/verus/check.sh
```

`VERUS` defaults to `verus` on `PATH`. The script fails if the version is not
the pinned one, runs `check_copies.py`, and verifies the seven proof files.
One run takes about 15 seconds and ends with `81 verified declarations, 0 errors`.

## What `check_copies.py` checks

- Every copied function body against the source function it copies, after
  the proof-only constructs are removed and the listed rewrites are applied.
  A function missing on either side gives a `NOT FOUND` message.
- The `is_failing` and `as_i64`/`as_f64` helper bodies, the `ExecutionStatus`
  variants, `FULL_CONFIDENCE_SAMPLES`, and the copied string constants.
- The `requires` clauses of every proven function against an allow-list. A
  precondition that is not listed fails the check, because a false
  precondition makes every postcondition provable.

A rewrite is a hand-written claim that a proof-side expression stands for the
source expression. The list of rewrites is the part a reviewer must read.

## What is proved

- `scoring.rs`: `clean_streak` and `fail_streak` for slices of any length;
  `next_flaky_since` over an integer score, with the clause that the state
  moves only at a threshold crossing; `count_proven_flakes` (the map after
  each prefix and an upper bound, not the exact count);
  `relevant_statuses` (the counting bounds of `flip_score`) and `flip_score`
  (zero case only); `count_as_f64`.
- `text.rs`: `cap` over character sequences, exactly, including the case
  where the result exceeds a limit shorter than the marker; `cap_fits` with
  the intended rule for a limit that holds the marker.
- `auth.rs`: `Scope::covers` and `Scope::contains`.
- `group_mapping.rs`: `classify_change`. The `Scope` in it is a model.
- `app.rs`: `percent_decode`, `hex_digit`, `is_inside_root`, `leaves_origin`,
  and the redirect rule: for a request target without tab, line feed or
  carriage feed, a browser resolves it to another host exactly when
  `leaves_origin` refuses it.
- `multipart.rs`: `is_token`, `split_once_byte`, `starts_or_closes`,
  `opening`, and `next_end`/`next_part` with the rule that a part ends at
  the first boundary after it and never runs past it.
- `caller.rs`: the `client_ip` scan over parsed `(address, is_trusted)` pairs. Header parsing, UTF-8 checks and `forwarded_address` are not proven.

The trusted parts and the limits of each proof are listed in
`docs/formal-verification.md`. `blocked/` holds the f64 refusal records and is
not run.
