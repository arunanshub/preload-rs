# 0003. Judge tests with mutation testing

Date: 2026-12-19
Status: Accepted
Pull requests: #314, #315, #316, #317

## The problem

Line coverage tells you which code ran during the tests, not whether any test
would notice if that code were wrong. preload-rs had about 90% coverage, yet
no test checked the numbers the Markov model and the predictor compute. You
could have changed that arithmetic and every test would still pass.

Coverage also caused the opposite problem. Codecov had no settings, so a pull
request failed if project coverage dropped at all, even by one line that a
property test happened not to reach that run.

## What we decided

- Use **cargo-mutants**. It makes one small change to the code at a time (a
  `<` becomes `>`, a function returns a default value) and runs the tests. If
  every test still passes, that change is "missed": no test guards that line.
  mise installs it at the version in `mise.lock`, and `.cargo/mutants.toml`
  holds its settings.
- Run every test in the workspace against each change. The crates test each
  other, so a change in one crate is often caught by another crate's tests.
- Skip only changes that no test can catch, and write the reason next to
  each: code that behaves the same after the change (such as `>` and `>=` on
  a value that can't be equal), or behaviour only a real kernel shows.
- In CI, test the changes that touch the lines a pull request changed, and
  fail on a missed change or a timeout.
- Run the tests under a nextest profile that stops at the first failure,
  ending the tests still running, and stops any test after 10 seconds. Some
  changes make a loop run forever. Without this profile, the run waited for
  the stuck test until cargo-mutants gave up and reported a timeout, even
  though another test had already failed.
- Relax Codecov: project coverage may drop by up to 1%, and at least 80% of
  the lines a pull request changes must run under the tests.
- AGENTS.md describes what a good test checks and how to read the results.

## Consequences

- The first run found real gaps: the Markov statistics, the prediction
  arithmetic, and the running-time accounting had no test that checked their
  values. #315 added those tests.
- A pull request now shows, line by line, which changed code no test guards.
- The whole workspace has about 370 changes to try and takes about 20 minutes
  on 4 cores, so CI tests only the changes on lines a pull request touched.
- Catching every change is not proof of good tests. cargo-mutants doesn't
  remove assignments, so AGENTS.md also asks that a test check each value a
  change writes.

## Other options

- **Raise the coverage target.** It would reward tests that run code without
  checking its result.
- **Run the full mutation test on every pull request.** It takes too long for
  the little it adds over testing the changed lines.
