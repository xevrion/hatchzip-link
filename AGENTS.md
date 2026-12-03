# Project coding standards

`hatchzip-link` checks whether an archive at a URL fits, downloads it with resume and hands it to `hatchzip-core` (crates.io, exact pin) to extract in place. HatchZip's own repository stays network-free; all network code lives here.

- Test knobs (debug builds only): `HATCHZIP_LINK_CRASH_AT`, `HATCHZIP_LINK_FLUSH_EVERY`, `HATCHZIP_LINK_STATE_DIR`, `HATCHZIP_LINK_SKIP_EARLY_CHECK`; see CONTRIBUTING.md.
- `src/http.rs`: the client, redirects by hand, the probe. `src/remote.rs`: ranged reads within a budget. `src/zipdir.rs`: ZIP end records and central directory. `src/check.rs`: `--check`. `src/download.rs`: download mode. `src/record.rs`: the progress record in the profile folder. `src/extract.rs`: the hand-off to core. `src/platform.rs`: everything that differs per OS.

## Rules

- Contributor-facing details are in [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/how-it-works.md](docs/how-it-works.md). Keep them and the README consistent with any change to behavior.
- Commits and PRs carry no AI or tool attribution. Titles are conventional commits (a workflow checks them).
- No `cfg(target_os)`, `cfg(windows)` or `cfg!(windows)` outside `src/platform.rs`. `cfg(debug_assertions)` for test knobs is fine.
- A partial download is continued only when this computer's record names it. Files next to it prove nothing.
- Never use a server-provided name as a path. Never follow a link when creating the download.
- Every response's length and range are checked before its bytes are written. `Content-Encoding` is refused.
- The token goes only to the typed URL's origin. URLs are printed without their query, and messages say "the same URL" instead of echoing the typed one. Only the record in the profile folder keeps the typed URL whole, since records are matched on it.
- A download or archive is reopened through `platform::open_no_follow` and checked against the file identity in the record, never by path alone.
- One HTTP client (ureq), rustls with ring, the OS certificate store. `deny.toml` enforces it; a new network crate needs a reason there.
- No change here may require a network dependency in `hatchzip-core`. Anything core needs is pure parsing or planning, proposed in HatchZip's repository.
- Tests talk only to the in-process server in `tests/server`, never to the internet.

## Rust

- Rust 1.95, pinned in `rust-toolchain.toml`. `cargo clippy --all-targets -- -D warnings` clean, `cargo fmt --all` formatted.
- `anyhow` for errors. Errors tell the user what to do next.
- Comments explain why, not what.

## Copy

- README and docs are clear, neutral English, sentence case headings, no first person.
- No em dashes and no unicode arrows anywhere: code, comments, commits, docs, CLI output.
- No "first", "the only" or "never touches your disk" claims. Every number in the README is measured.

## Commands

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all
cargo deny --locked check
```
