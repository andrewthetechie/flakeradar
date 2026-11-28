---
status: accepted
---

# Binds stay positional, and a piece of SQL renumbers itself when it is embedded

PostgreSQL numbers a bind by its position, so the text of a statement and the values
sent with it have to agree on one numbering. This crate keeps that numbering positional,
and keeps the statement a caller reads in the source the statement that goes on the wire:
`Binds` and the plain strings around it are the text PostgreSQL receives, with nothing
substituted afterwards. What was missing was how two such texts combine. A piece of SQL
that carries its own binds used to be told its placeholder as text, and a statement that
nestled another added up the inner binds by hand — `Binds::after(1 + runs.values().len())`
and `live_condition(alias, placeholder)` are both that arithmetic.

A piece of SQL with its own binds is now a `Fragment`: its text, the placeholders that text
has spent, and the values the last of them name. Embedding is the operation that joins one
to a bigger statement. `sql::renumber(sql, offset)` moves every dollar sign that a run of
ASCII digits follows up by `offset`, saturating, and copies every other dollar sign
unchanged; `Fragment::embed` and `Binds::embed` call it with the number of placeholders the
outer statement already spent, reserved numbers included, append the inner values, and
answer the moved text. `Binds::condition` embeds a fragment and adds the answered text as a
condition, and `Binds::into_fragment` turns a builder into a fragment so that a built
suffix can itself be embedded, carrying the reservation with it. Neither side counts
placeholders any more: each numbers from one and the embed fixes the numbering.

Renumbering is exact only because a dollar sign in this crate's statements always means a
placeholder. It does not in two shapes of legal SQL: a dollar-quoted body, where a body of
text sits between two dollar signs with a tag that is not a number, and a single-quoted
string, where a dollar sign is literal text. Moving the digits in either would change what
the statement says rather than what it binds, and `renumber` cannot tell them apart from a
placeholder without a SQL parser. The crate therefore forbids both shapes: no statement in
`crates/flakeradar-db/src/` dollar-quotes a body or spells a placeholder inside a
single-quoted string, and `no_statement_dollar_quotes_or_spells_a_placeholder_in_a_string`
in `crates/flakeradar-db/tests/sql.rs` reads every source file of this crate and fails on
either. That is a narrow rule over hand-written SQL, in exchange for a rewrite that needs
no parser.

## Considered Options

- **Named binds, spelled `:name`**: rejected. Every hand-written statement in the crate
  would change, and the SQL in the source would stop reading as the text PostgreSQL
  receives: the wire protocol has no names, so a name is a client-side substitution layered
  between the statement you read and the one that is sent. The pieces would still need
  distinct names, and a nesting statement that embeds two pieces with the same name would
  have to rename them — the same problem, one level up, and invisible in the text.
- **Telling each piece its placeholder, as the crate did**: rejected. It is why
  `live_condition` takes a placeholder string and why `reads.rs` computes
  `Binds::after(1 + runs.values().len())`: every caller that nests a piece has to know how
  many binds the piece holds and what came before it. That arithmetic is what this replaces.
- **Renumbering once, when the statement is complete**: rejected. By then the assembled text
  no longer says which `$n` came from which piece, so a single pass cannot tell an embedded
  placeholder from a number a caller spelled deliberately, and a condition built by
  `raw` would be rewritten along with the pieces. Offsets are known at the moment a piece is
  embedded, which is where the renumbering happens.
- **Inlining values as literals instead of binding them**: rejected. The crate already does
  this in one place, where a `Binds` would shift the placeholders of a statement that shares
  them. It costs quoting done by hand, and it makes a statement whose shape depends on a
  value: an embedding piece would then carry no binds of its own only because nothing is
  bound. `Fragment` removes the reason, so the inlining goes in the follow-up.

## Consequences

- `Fragment`, `Binds::embed`, `Binds::condition` and `Binds::into_fragment` are the way a
  piece of SQL with binds joins a larger one; `renumber` is public and pure because both
  embeds share it and it can be tested without a database.
- Callers still count binds by hand: `Binds::after` is how a statement reserves the
  placeholders it spells itself, `live_condition` still takes a placeholder as text, and the
  inlined date in `reads.rs` is still inlined. This decision changes no caller; the next
  children of the same Split (`sql-dates`, `sql-fragments`) move them, and each keeps the
  numbering this one defines.
- The offset counts spent numbers, reserved included, for a `Binds` and a `Fragment` alike:
  a fragment carries how many placeholders its text spent, which for a fragment that bound
  its own binds is the number of values it holds. `Binds::into_fragment` carries the
  builder's reservation into the fragment, so a fragment whose text names `$5` while it
  holds one value stays correct when something is embedded into it, and an embed past it
  takes `$6`. Such a fragment joins only the statement that reserved the numbers, because
  `renumber` moves numbers up only, and both embeds assert it rather than answer text with
  more placeholders than the statement has values; it joins that statement through `sql` and
  `into_parts`, which is what the `Binds::after` sites in `reads.rs` will do when the
  follow-up children move them.
- A dollar-quoted body is now impossible in a statement this crate builds, and so is a
  placeholder number inside a single-quoted string. The test names the file, the line and
  the line; the fix is to reword the statement — carry the body as a bind, or compare
  against a bound literal — never to exempt the file. Should a statement genuinely need a
  dollar-quoted body, this ADR is where that gets revisited: the piece would have to join
  the statement after the last embed, outside any renumbered text.
- `renumber` saturates a placeholder number that will not fit a `usize` rather than
  overflowing, so the worst a mistaken offset can do is answer a wrong number instead of
  aborting the process on a read path.
