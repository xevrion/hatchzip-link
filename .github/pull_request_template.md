## What this changes

<!-- One or two sentences. Link the issue if there is one. -->

## Why

<!-- What problem it solves. -->

## Verification

<!--
How you know it works, and on what machine.
If it changes what the program sends or trusts, say what a hostile server
could do before and after.
-->

- [ ] `cargo fmt --all --check` and `cargo clippy --all-targets -- -D warnings` pass
- [ ] `cargo test` passes (the tests use only the local test server)
- [ ] Any change to the download, the record or the hand-off to `hatchzip-core` was run against the crash points
- [ ] Any number in the README this changes was re-measured
- [ ] No `cfg(target_os)` or `cfg(windows)` outside `src/platform.rs`
