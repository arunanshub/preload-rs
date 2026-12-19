# AGENTS.md

Guidance for AI coding agents, and for anyone writing tests in preload-rs.
[DEVELOPING.md](DEVELOPING.md) describes the crates, the engine pipeline, the
traits and the commands to format, lint and test. Read it first.

## Testing

Tests are where a human or an agent sees how a unit works and how it fails.
Write each one to be read.

### Which kind of test

Reach for these first. They try inputs no one thought to write down, and
they keep the code honest about what it claims:

1. **Fuzzing** for code that reads input preload does not control: a file,
   a saved blob, another process's `/proc` entries. See
   [Fuzzing](#fuzzing).
2. **Property tests**, and **state-machine tests** for code with state (a
   sequence of generated operations checked against a simple model of what
   should happen). See [Property tests](#property-tests).
3. **Mutation testing** judges the tests above and every other test. See
   [Mutation testing](#mutation-testing).

Write an example test for a case worth naming: a bug that happened, a
boundary, or a failure that a fuzzer or proptest found.

Use [loom](https://github.com/tokio-rs/loom) or deterministic simulation
only for what the rest cannot reach, such as the order in which threads or
tasks interleave.

### Setup

- `mise install` installs cargo-nextest, cargo-mutants and cargo-fuzz at the
  versions in `mise.lock`. Fuzzing also needs a nightly toolchain
  (`rustup toolchain install nightly`).
- Run the tests you changed first (`cargo nextest run -p <crate> <test name>`),
  then the workspace:

  ```bash
  cargo nextest run --workspace --all-features
  cargo test --doc --workspace --all-features   # nextest does not run doctests
  ```

- CI runs proptests with `PROPTEST_CASES=10000`. Run a property you changed
  with that count before you push.
- Tests need Linux: some read the real `/proc` (`procfs_integration.rs`) or
  call `posix_fadvise` on real files.
- Do not assume a test failure or a lint finding is pre-existing. Reproduce it
  on `master` before you call it flaky or legacy, and open an issue for it.

### What a test checks

- Every test guards a behaviour that a regression could break, or a bug that
  already happened. Test through the entry point a caller uses
  (`PreloadEngine::tick`, or a trait such as `ModelUpdater::update`,
  `PrefetchPlanner::plan` or `Prefetcher::execute`) and assert outcomes, not
  the calls made inside.
- A test that restates the implementation proves nothing: it passes when the
  code is wrong in the same way. Assert what a caller sees: the plan, the
  prefetch report, the contents of the stores, the saved snapshot.
- A smoke test (it runs, it returns no error) is not a test unless a real
  failure showed that the path can break. Run a one-off check instead of
  committing it.
- Do not add a test only to raise coverage. Codecov (`codecov.yml`) fails a
  pull request when less than 80% of its changed lines run under the tests,
  or when project coverage falls by more than 1%. A line that no meaningful
  test reaches is better left uncovered and explained in the pull request.
- One test per behaviour. Before you add a test, check that no existing test
  covers the behaviour. Extend the existing test before you create a new one.
- A new test must fail when you remove the code it guards. Check that once
  before you commit.
- Fake a dependency at its port: a small implementation of the trait the code
  depends on (`Scanner`, `Clock`, `Prefetcher`, `StateRepository`), as
  `engine_pipeline.rs` does. Use real files from `tempfile` for code that opens
  files. A fake that hands back fixed values for every call proves nothing
  about the code under test.

### How a test reads

- The name states the behaviour as a sentence:
  `learned_transitions_survive_a_night`, not `test_update_2`.
- A reader sees the input, the action and the expected outcome without opening
  another file. Prefer explicit setup and arguments over a local helper that
  hides the inputs only to save lines.
- A short comment above the test says why the behaviour matters: what breaks
  for a user without it.
- Give each `assert!` and `assert_eq!` a message that names what went wrong
  when the values alone do not say it.

### Property tests

Use them where a fixed example would miss the input that breaks the code.
Choose with judgement, not by habit.

- `proptest` checks a property over generated input: a round trip (a snapshot
  saved and loaded), an invariant ("pruning leaves no dangling ID in any
  store"), the same result as a simple oracle, or a rule that holds for any
  input (`willneed_chunks` tiles the range it is given).
- Assert the property, not a copy of the code. A property that calls the
  function under test to compute its own expectation proves nothing.
- proptest saves each failing seed under `proptest-regressions/`. Commit that
  file, and add the case as a named example test so it stays readable.

### Fuzzing

cargo-fuzz runs a target over and over with inputs that libFuzzer mutates,
keeping each input that reaches new code. The targets live in `fuzz/`, a
workspace of its own, and build only with nightly:

```bash
cargo +nightly fuzz run trace_reader fuzz/corpus/trace_reader fuzz/seeds/trace_reader \
  -- -max_total_time=120 -timeout=10 -rss_limit_mb=2048
```

- Add a target for each piece of code that reads bytes from outside: a trace
  file, a blob from the state database. `trace_reader` and `touched_blocks`
  show the shape.
- A target asserts a property, as a property test does: what reads back
  writes back unchanged, or a decoded value stays inside its bounds. "It does
  not panic" is the least a target checks, not the most.
- A target must not hang or allocate more than its input justifies. The
  `-timeout` and `-rss_limit_mb` flags turn either into a failure.
- Put small valid inputs under `fuzz/seeds/<target>/` and commit them: they
  lead the fuzzer into the deep parts of a format. `fuzz/corpus/` is what the
  fuzzer finds; CI keeps it in its cache, and git ignores it.
- When a target fails, cargo-fuzz writes the input under `fuzz/artifacts/`.
  Fix the code, then add the input as a named example test next to the code's
  other tests, with a comment that says a fuzzer found it.
- CI fuzzes each target for a minute on every pull request and for a quarter
  of an hour every night (`.github/workflows/fuzz.yml`).

### Mutation testing

cargo-mutants changes the code one mutation at a time (a function returns a
default value, `<` becomes `>`, a match arm is deleted) and runs the tests
against each change. `.cargo/mutants.toml` holds its settings. Run it on the
lines you changed before you report the work as done:

```bash
git diff origin/master... > /tmp/changes.diff
cargo mutants --in-diff /tmp/changes.diff
```

- In a stacked pull request, diff against the base branch instead of
  `origin/master`.
- To test one file, use `cargo mutants -f <path>`. The whole workspace has
  about 370 mutants and takes about 20 minutes on 4 cores with `-j 3`. Run it
  in the background.
- Each mutant is `caught` (a test failed), `missed` (every test passed),
  `timeout` or `unviable` (it does not compile). `mutants.out/missed.txt`
  lists the missed ones, and `mutants.out/diff/` holds each mutation.
- CI runs the same check on every pull request (`.github/workflows/mutants.yml`)
  and fails on a missed mutant or a timeout. Its `mutants.out` is uploaded as
  an artifact.

A change has high-quality tests when:

1. A test catches each missed mutant on a changed line, or `exclude_re` skips
   it with a comment that says why no test can catch it:
   - it is equivalent: the mutated code behaves the same, such as `>` and
     `>=` on a bound that a margin already covers, or
   - it needs a real kernel and not a unit test, such as how much a
     `posix_fadvise` call reads.
2. A timeout is investigated. A mutant that makes a loop run forever is
   caught, but a test that hangs on correct code is a bug.
3. A test asserts each value that the change writes: each field of a plan, a
   report, a store entry or a saved row. cargo-mutants never drops an
   assignment and deletes a struct field only when the literal has a base
   (`..Default::default()`), so a suite that catches every mutant can still
   miss a value that the code loses. Check that a test fails when you drop
   each one.
4. Each test also meets the rules above. Test efficacy is a signal, not a
   target: do not add a test that asserts the mutated operator only to raise
   it.

To skip a mutant that no test can catch, add a regex to `exclude_re` in
`.cargo/mutants.toml` with a comment that says why. Match the one mutant, not a
whole function, so that a new mutant in the same code still shows up.
