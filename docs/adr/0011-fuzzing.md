# 0011. Fuzz the code that reads untrusted input

Date: 2026-12-19
Status: Accepted
Pull request: #331

## The problem

preload reads bytes it did not write itself: trace files that a user records
or is handed and then replays, blobs from a state database that a crash or a
disk error can damage, and `/proc` entries written by other processes. Our
tests check the inputs we thought of. Mutation testing (ADR 0003) tells us
whether those tests notice a change in the code, but not whether some input
we never wrote down breaks it.

## What we decided

- **Fuzz each reader of outside bytes with cargo-fuzz.** cargo-fuzz drives
  libFuzzer, which runs a target millions of times with inputs it mutates
  and keeps each input that reaches new code. We start with two targets:
  - `trace_reader` reads any bytes as a trace. Each observation that reads
    must also write and read back unchanged, so a replay never sees events
    that no scan could produce.
  - `touched_blocks` decodes any bytes as a saved bitmap. A bitmap that
    decodes must give ranges inside its map and round trip.
- **Treat a hang or a large allocation as a crash.** Each run must finish in
  10 seconds and stay under 2 GiB. Reading a file must not cost more than
  the file justifies.
- **Keep the targets in `fuzz/`, a workspace of their own.** They need a
  nightly compiler and libFuzzer, which the main build and tests should not.
- **Run them in CI**: one minute per target on every pull request, fifteen
  minutes every night. The inputs found are kept in the Actions cache, so
  each run starts where the last one stopped.
- **Write down the order of tools** in `AGENTS.md`: fuzzing, property and
  state-machine tests, and mutation testing first; loom or deterministic
  simulation only for thread and task interleavings the rest cannot reach.

## Consequences

The first minutes of fuzzing found two bugs in the trace reader, both now
fixed and kept as named tests:

- It accepted touched blocks for a map the process does not map. The writer
  refuses to record that, so the reader now refuses it too.
- A 400-byte trace that claimed a map of 16 EiB made the reader loop and try
  to allocate a bitmap of terabytes. The scanner never samples a map longer
  than 64 GiB (its page budget, with 64 KiB pages), so the reader now refuses
  a touched map longer than that. A compile-time check keeps the scanner's
  budget within the limit.

After the fixes, each target ran for two and a half minutes without a
failure (3.4 million traces and 11 million bitmaps).

- Fuzzing needs a nightly toolchain, installed by `rustup`. cargo-fuzz itself
  is pinned in `mise.lock`.
- Each pull request takes a few more minutes of CI, spent in parallel with
  the other jobs.
- A fuzzer can find a failure on a pull request that did not cause it. The
  failing input is uploaded with the run, so it can be fixed either way.

## Other options

- **Only property tests.** proptest generates inputs from a strategy we
  write, so it explores the shapes we expect. libFuzzer starts from bytes and
  follows the code's branches. It found the unmapped touched map by shuffling
  a few bytes of a path in the seed trace.
- **bolero**, which runs the same target as a plain test on stable or under
  a fuzzer on nightly. cargo-fuzz is the more established tool, and proptest
  already covers generated input on stable.
- **Fuzz the config parser.** Only root can write preload's config, and
  toml_edit does the parsing. We may add a target if config merging grows.
