# Contributing to HatchZip Link

Thank you for your interest in contributing. `hatchzip-link` downloads files from servers it does not control and hands them to an extractor that deletes the archive as it works, so every change is judged first on whether it can extract the wrong file or send something where it should not go, and only then on whether it is faster or nicer.

## Table of contents

- [Before you start](#before-you-start)
- [Contribution terms](#contribution-terms)
- [Development setup](#development-setup)
- [Project structure](#project-structure)
- [Test knobs](#test-knobs)
- [Engineering standards](#engineering-standards)
- [Documentation style](#documentation-style)
- [Pull requests](#pull-requests)
- [Reporting bugs](#reporting-bugs)
- [Code of conduct](#code-of-conduct)

## Before you start

- **Small, self-evident fixes** (typos, obvious bugs) can be submitted directly as a pull request.
- **Changes to what the program connects to, to how a partial download is trusted, or to the checks before extraction** start with an issue describing the approach.
- **Extraction itself** (paths, links, journals, truncation, formats) lives in [HatchZip](https://github.com/xevrion/hatchzip). Propose those changes there. Nothing here may require a network dependency in `hatchzip-core`.
- **Testing against real servers and networks** is as valuable as code: proxies, servers that ignore ranges, signed links that expire, unusual redirect chains. Describe what you saw without secrets.

## Contribution terms

HatchZip Link is dual licensed under [MIT](LICENSE) or [Apache-2.0](LICENSE-APACHE), at the user's option. Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

## Development setup

You need [Rust](https://rustup.rs). The version is pinned in `rust-toolchain.toml` and installs itself on the first build.

```sh
git clone https://github.com/xevrion/hatchzip-link.git
cd hatchzip-link
```

| Command | Description |
|---|---|
| `cargo run -- --check <url>` | Report the size and whether it fits; downloads nothing large |
| `cargo run -- <url> -o <dir>` | Download and extract. **Extraction removes the archive.** Use a scratch folder. |
| `cargo test` | Run all tests |
| `cargo clippy --all-targets -- -D warnings` | Lint; warnings are errors |
| `cargo fmt --all` | Format |
| `cargo deny --locked check`, and again with `--features rar` | Advisories, licenses, sources and the HTTP stack allow list in `deny.toml`, as CI runs them. Needs [cargo-deny](https://github.com/EmbarkStudios/cargo-deny). |

### The local test server

The tests never touch the internet. `tests/server/mod.rs` is a small HTTP/1.1 server on 127.0.0.1 that each test starts for itself. It can behave like a broken or hostile server: no ranges, a changed `ETag`, two different lengths, a dropped connection, a compressed transfer, a redirect, a refused or dropped `HEAD`, a range that claims fewer bytes than it sends. A new check against a server fault gets a new switch there and a test in `tests/link.rs`. A test that needs a real network is not accepted.

## Project structure

| Path | Contents |
|---|---|
| `src/http.rs` | The client, redirects done by hand, the probe |
| `src/remote.rs` | Ranged reads within a request and byte budget |
| `src/zipdir.rs` | ZIP end records and central directory |
| `src/check.rs` | `--check` |
| `src/download.rs` | Download mode: resume, flushing, verification |
| `src/record.rs` | The progress record in the profile folder |
| `src/extract.rs` | The hand-off to `hatchzip-core` |
| `src/name.rs` | Reducing a URL to one safe file name |
| `src/platform.rs` | Everything that differs per operating system |
| `tests/link.rs`, `tests/server/` | End to end tests against the local server |
| `docs/` | [How it works](docs/how-it-works.md) |

## Test knobs

Debug builds read these environment variables. Release builds ignore them.

| Variable | Effect |
|---|---|
| `HATCHZIP_LINK_CRASH_AT=<step>` | Exit with status 86 at a named durable step, as a crash would. Steps: `checkpoint` (after a flush and record update during the download), `record` (the record is saved, before the rename), `renamed` (after the rename), `handoff` (before `hatchzip-core` starts). The next run must pick up from there. |
| `HATCHZIP_LINK_FLUSH_EVERY=<bytes>` | Flush and record progress every `<bytes>` instead of 256 MiB, so a small test file has a checkpoint in it |
| `HATCHZIP_LINK_STATE_DIR=<path>` | Keep the progress records there instead of in the profile folder |
| `HATCHZIP_LINK_SKIP_EARLY_CHECK=1` | Let a run past the early fit check, so a test can still reach `hatchzip-core`'s own refusal after a download |

`HATCHZIP_STATE_DIR` and the other knobs of `hatchzip-core` apply to the extraction step. See [HatchZip's contributing guide](https://github.com/xevrion/hatchzip/blob/main/CONTRIBUTING.md#test-knobs).

## Engineering standards

### Never extract the wrong file

- A partial download is continued only when this computer's record names it. Files next to it prove nothing.
- Every response's length and range are checked before its bytes are written. `Content-Encoding` is refused.
- The archive is reopened through `platform::open_no_follow` and checked against the identity and SHA-256 in the record before core starts.
- A change that touches download, resume, the record or the hand-off must keep the crash-point tests passing and add a crash point if it introduces a new durable step.
- Anything that can be refused should be refused before bytes are written or the archive is touched.

### Secrets

- The token goes only to the origin of the URL you typed. URLs are printed without their query. Messages say "the same URL" instead of echoing it.
- One HTTP client (ureq), rustls with ring, the operating system's certificate store. A new network crate needs a reason in `deny.toml`.

### Measured claims

Every figure in the README and docs was measured, with the date. Changes that affect speed or what is reported must include before and after numbers in the pull request. "Not measured" is an acceptable entry; an estimate is not.

### Operating systems

- Everything that differs between systems lives in `src/platform.rs`. No `cfg(target_os)`, `cfg(windows)` or `cfg!(windows)` outside it. `cfg(debug_assertions)` for test knobs is fine.
- CI runs the full test suite on Linux, macOS and Windows.

### Rust

- `cargo clippy --all-targets -- -D warnings` clean and `cargo fmt --all` formatted.
- `anyhow` for errors. Error messages tell the user what happened and what to do next.
- Comments explain why, not what.

## Documentation style

- Clear, neutral English, sentence case headings, no first person in the README and docs.
- No em dashes and no unicode arrows anywhere: code, comments, commit messages, docs.

## Pull requests

- Commit messages and pull request titles follow [Conventional Commits](https://www.conventionalcommits.org): `fix(download): ...`, `feat: ...`, `docs: ...`. Pull requests are squash merged, so the title becomes the commit on `main`. A workflow checks the title.
- One logical change per pull request, reviewed by the maintainer before it is merged.
- Fill in the pull request template, including how the change was verified.
- Commits carry no AI or tool attribution: no `Co-Authored-By` lines for tools, no "generated with" notes in commits, pull requests or comments. You are responsible for every line you submit, however it was written.

## Reporting bugs

Use the [bug report form](https://github.com/xevrion/hatchzip-link/issues/new/choose). It asks for the kind of URL (without its query or any token), your operating system, the version and the output of `--check`. If a download stopped partway, leave the partial `.hatchzip-download` file where it is: running the same command continues it.

Report vulnerabilities privately, as described in [SECURITY.md](SECURITY.md).

## Code of conduct

This project follows its [Code of Conduct](CODE_OF_CONDUCT.md).
