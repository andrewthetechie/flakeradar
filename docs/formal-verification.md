# Formal verification

FlakeRadar checks a small part of its code with formal methods. A test tries
the inputs you chose. These tools try every input inside a stated limit, or
prove a rule for inputs of any size. This page is for contributors who know
Rust and do not know formal methods. [What is proven](formal-verification-results.md)
lists each rule.

The work is an experiment from
[issue 437](https://github.com/andrewthetechie/flakeradar/issues/437).
FlakeRadar does not need this level of assurance. No pull request waits for a
proof.

## The three tools

| Tool | Question it answers | What you write | Result means |
|---|---|---|---|
| [Kani](https://github.com/model-checking/kani) | Can this Rust function break this rule for any input inside these bounds? | A harness, which looks like a test | Proven for every input inside the bounds, under the assumptions of the harness |
| [Verus](https://github.com/verus-lang/verus) | Does this function meet its contract for inputs of any size? | A copy of the function with preconditions, postconditions and loop invariants | Proven for the copy, under its trusted parts |
| [TLA+](https://github.com/tlaplus/tlaplus) with the TLC checker | Can some order of concurrent steps break this property? | A model of the protocol, written by hand | Checked for every order, for the small sizes in the configuration |

Kani runs on the product code. Verus runs on a copy, and a script compares the
copy with the source. A TLA+ model is not code. Nothing checks that it still
matches the code.

A TLA+ result is not a proof. A model that passes with two servers and three
Reports says nothing about three servers or four Reports.

## How a proof can mislead

A green result can hide each of these problems. All the examples come from this
work. A last review of these pages also found 14 sentences that said more than
their proofs. A claim needs review as much as a proof does.

### A property that cannot fail

An OAuth model stated that a revoked access token stays revoked. The model gave
each new token a number that it never used before, so no step could bring a
token back. Two of the three API token properties were also true by the way the
model defined them. A review found these properties.

The same problem exists in code. A false precondition makes every Verus
postcondition provable. Verus accepted `requires false` on `clean_streak`
without a warning. The check script now refuses a precondition that is not on
its list.

**Rule:** break the code or the model, and see the check fail. Use
`kani::cover!` to show that the harness reaches the interesting cases.

### A bound that is too small

Kani unrolls each loop a fixed number of times. With its default checks, a
loop that needs more turns fails the run. The `--no-unwinding-checks` flag
turns that failure off, and a proof can then pass without looking at the later
turns. No committed harness uses that flag or any other `--no-*-checks` flag.

### A harness with no free input

One group of Kani harnesses checked fixed values, such as each enum variant
converted to text and back. Kani reported them as verified, but each was a unit
test that took longer to run. A review removed 18 of the 28 harnesses in that
group.

A review also found two weaker problems. One access rule appeared only inside
`kani::cover!`, which asserts nothing, so a change that stopped read access
passed. A cover that no input can satisfy does not fail a harness, so two
harnesses passed without reaching the case they named.

### A copy that drifts from the source

The Verus check script compared the copied functions, but not the helpers they
call. A change to `is_failing` in the product code, on which all streak proofs
rest, passed the check. A review found this, and the script now compares the
helpers, the enum variants and the constants.

### A contract that says less than you think

Verus accepted these changes to the copies, because no postcondition covered
them:

- `flip_score` with every weight doubled.
- `count_proven_flakes` counting each commit that has a pass, in place of each
  commit that has a pass and a failure.

Read the postconditions, not the function name.

### A stub that carries the difficult part

A Kani stub replaces a function with a simpler one that you describe. The proof
then holds only if the real function matches the description. The first scoring
harnesses replaced all three functions that they were about: `flip_score`,
`round4` and the Proven flake count. They proved only the few lines that join
the results. The final harnesses run the real `flip_score` and replace `powf`,
and they still replace the other two.

### A model that is not the code

- A digest model said that each claimed time slot is posted, and TLC agreed.
  The code posts nothing for an empty digest. The model had no such step.

- A filing model let a person replace an Issue link without the `replace`
  option. It reported a duplicate that the server prevents.
- A queue model assumed that a standby server takes over the processor lock
  again. The code gives no such promise. The model header now states the
  assumption.
- A login link model described an admin who issues a new link. No step of the
  model did that.

## Cost and value

| Part | Size | Time of one run |
|---|---|---|
| Kani | 62 harnesses in 3 crates, about 1,600 lines | About 7 minutes on an idle computer and more than 15 on a busy one, measured with 58 harnesses. The last four add about 35 seconds |
| Verus | About 1,800 lines of proof and 800 lines of copy check, for about 240 lines of product code. 81 verified declarations | About 15 seconds |
| TLA+ | 12 models and 83 configurations | About 70 seconds, four configurations side by side |

The tools found these problems in pure functions. Current callers cannot reach
the first two:

- `combined_score` has an `expect` that can panic for a negative score decay.
  The server settings refuse a negative decay.
- `cap` can return more characters than its limit when the limit is shorter
  than the truncation marker. Callers pass 2000 and 16384.
- The largest accepted page number is one lower than necessary. This has no
  effect on users.

The TLA+ models found problems in concurrent behavior. They are the
[known limits](formal-verification-results.md#known-limits).

### Would property tests have done as well?

For the pure rules, mostly yes. A throwaway loop called the real functions over
hand-picked values. The loop and an early set of Kani harnesses ran on three
broken versions of the code. The breaks were in a tier rule, an access rule and
the score range. The loop caught all three, in 1.7 to 6.5 seconds each. Kani took 6.8 to
12.1 seconds each, and it needs its own toolchain.

The difference is coverage. The loop checks only the values that someone chose.
Kani checks every value inside its bounds, for example every `f64` threshold
and every `i64` streak. This comparison used a loop over fixed values, not a
property testing library, and no such comparison exists for the Verus proofs.

Some harnesses add little. A few use fixed inputs at a limit, such as a chunk
of 1000 items, and give the same confidence as a unit test.

For the concurrent protocols, the answer is different. The models explore each
order of the steps. Tests run one order, unless someone already knows which
order to stage. Random testing of these protocols was not tried.

## Anneal

[Anneal](https://github.com/google/anneal) lets you write proofs in Lean 4.
Its README calls it alpha quality, and its main subject is `unsafe` code.
FlakeRadar did not try it. The rules here are safe Rust, so there is no reason
to depend on it now.

## Run the proofs

```sh
scripts/proofs.sh kani      # every crate that has a harness
scripts/proofs.sh verus
scripts/proofs.sh tla
scripts/proofs.sh all
```

A full Kani run takes several minutes, and the server crate takes most of
them. Kani runs one harness at a time. Two of the path harnesses together need more
than 4 GB of memory.

The script downloads nothing. When a tool is missing, it prints the install
commands and exits with code 2. A failed proof gives code 1.

| Tool | Version | How the script finds it |
|---|---|---|
| Kani | 0.69.0, with its own Rust toolchain | `cargo kani` |
| Verus | 0.2026.12.20.7c69201, with its own Rust 1.100.1 toolchain | `VERUS` or `PATH` |
| TLA+ tools | tlaplus 1.7.4 `tla2tools.jar`, Java 21 | `TLA2TOOLS_JAR` and `JAVA` |

Verus needs its own Rust 1.100.1 toolchain, separate from the workspace
`rust-toolchain.toml`. The TLA+ pin is 1.7.4 because the 1.8.0 release replaces
its jar under the same tag. Check a downloaded tool against its checksum in
`proofs.yml`.

Kani does not change the Rust toolchain of the repository. The harnesses are
behind `#[cfg(kani)]`, so a normal build does not compile them.

The `proofs.yml` workflow runs the three tools each Monday and on request. It
does not run on pull requests.

## Change code that has a proof

1. Search for the function name in `proofs/` and in the `proofs.rs` files under
   `crates/`.
2. Kani: run `scripts/proofs.sh kani`. If the rule changed, change the harness
   in the same pull request. If a stub describes the function you changed, read
   the description again. Kani does not check it.
3. Verus: run `scripts/proofs.sh verus`. A `COPY MISMATCH`, `HELPER MISMATCH`,
   `ENUM MISMATCH` or `CONST MISMATCH` message means that the copy is old.
   Change the copy, then make the proof pass.
4. TLA+: nothing fails by itself. Each module names the file and function
   behind each step. Change the step, then run `scripts/proofs.sh tla`.
5. If you fix a known limit, change the `EXPECT` line of its configuration to
   `pass` and move the model to the fixed behavior.

A proof that no longer matches the code is worse than no proof. Remove it if
you cannot keep it correct.

## Add a proof

### Kani harness

1. Add `#[cfg(kani)] mod proofs;` to the module, and write `proofs.rs` in the
   directory of the module.
2. Put `#[kani::proof]` and `#[kani::unwind(n)]` on the harness. Get inputs
   from `kani::any()`, and limit them with `kani::assume`.
3. State the rule in your own words. Do not repeat the body of the function.
4. Add `kani::cover!` for the cases that matter, and check that each one is
   satisfied.
5. Break the function, see the harness fail, and restore it. A harness with no
   `kani::any()` input is a unit test. Write a unit test instead, unless fixed
   values at a limit are the point.
6. If the crate has its first harness, add it to the matrix in
   `.github/workflows/proofs.yml`. The job fails until you do.

Start with numbers, enums and small structs. Strings, maps and formatting often
do not finish.

### Verus proof

1. Copy the function into a file under `proofs/verus/`, and write its contract.
2. Add the function to `TARGETS` in `check_copies.py`. Add each precondition to
   `REQUIRES_ALLOWLIST`, and show that real callers meet it.
3. If the file is new, add it to `check.sh`.
4. Break the copy, see Verus refuse it, and restore it.

### TLA+ model

1. Write the module under `proofs/tla/`. Name the function and file behind each
   step, and list what the model leaves out.
2. Add a configuration under `proofs/tla/cfg/`. Its first line states the
   expected answer: `\* EXPECT pass` or `\* EXPECT violation PropertyName`.
3. For each property, add a `broken-*` configuration that removes one guard and
   must fail.
