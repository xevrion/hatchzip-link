<h1 align="center">HatchZip Link</h1>

<p align="center">
  Extract an archive from a URL without room for both the archive and its contents.<br>
  Part of <a href="https://hatchzip.dev">HatchZip</a>.
</p>

<h4 align="center">
  <a href="https://hatchzip.dev">hatchzip.dev</a> |
  <a href="#install">Install</a> |
  <a href="#usage">Usage</a> |
  <a href="docs/how-it-works.md">How it works</a> |
  <a href="#security">Security</a> |
  <a href="CONTRIBUTING.md">Contributing</a>
</h4>

<p align="center">
  <a href="https://github.com/xevrion/hatchzip-link/actions/workflows/ci.yml"><img src="https://github.com/xevrion/hatchzip-link/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/xevrion/hatchzip-link/releases"><img src="https://img.shields.io/github/v/release/xevrion/hatchzip-link" alt="Latest release" /></a>
  <a href="https://crates.io/crates/hatchzip-link"><img src="https://img.shields.io/crates/v/hatchzip-link.svg" alt="hatchzip-link on crates.io" /></a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/xevrion/hatchzip-link"><img src="https://api.scorecard.dev/projects/github.com/xevrion/hatchzip-link/badge" alt="OpenSSF Scorecard" /></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="MIT or Apache-2.0 licensed" /></a>
</p>

`hatchzip-link` extracts an archive from a URL without needing room for both the archive and its contents. It checks whether the result fits before it downloads anything large, downloads with resume, verifies what it downloaded, and then hands the archive to [HatchZip](https://github.com/xevrion/hatchzip)'s engine, which extracts it in place: the archive shrinks as the files come out.

`hatchzip-link` is part of [HatchZip](https://hatchzip.dev), a free, open-source archive extractor. This tool is the network side of it, so HatchZip itself can stay free of networking code.

Status: early. Download mode hands the archive to `hatchzip-core`, so it takes every format core extracts in this build (RAR needs `--features rar`); so far only ZIP is tested end to end. `--check` reads the full listing of a remote ZIP. Streaming (extracting while downloading) is planned, not built.

## Contents

- [How it differs from HatchZip](#how-it-differs-from-hatchzip)
- [Install](#install)
- [Usage](#usage)
- [What `--check` can tell before downloading](#what---check-can-tell-before-downloading)
- [Download mode](#download-mode)
- [Network behavior](#network-behavior)
- [Security](#security)
- [Building](#building)
- [Contributing](#contributing)
- [Prior art](#prior-art)
- [License](#license)

## How it differs from HatchZip

HatchZip makes no network connections. It has no networking code and no networking library, and its CI fails if one enters its dependency tree. That promise stays true because the network code lives here, in a separate program with its own repository, its own dependency policy and its own releases. `hatchzip-link` depends on the published [`hatchzip-core`](https://crates.io/crates/hatchzip-core) crate, pinned to an exact version, and adds one HTTP client on top.

If you already have the archive on disk, use `hatchzip`. If it is still on a server, `hatchzip-link` saves you from needing space for the archive and a full copy of its contents at the same time.

## Install

From crates.io, with a Rust toolchain:

```sh
cargo install hatchzip-link
```

Or download a build from the [releases page](https://github.com/xevrion/hatchzip-link/releases): `hatchzip-link-x86_64-linux.tar.gz`, `hatchzip-link-aarch64-linux.tar.gz`, `hatchzip-link-x86_64-macos.tar.gz`, `hatchzip-link-aarch64-macos.tar.gz` or `hatchzip-link-x86_64-windows.zip`. Each has a `.sha256` file next to it. Check the download before unpacking it:

```sh
sha256sum -c hatchzip-link-aarch64-macos.tar.gz.sha256   # shasum -a 256 -c on macOS
gh attestation verify hatchzip-link-aarch64-macos.tar.gz --repo xevrion/hatchzip-link
```

The attestation shows the file was built by this repository's release workflow. The macOS binaries are not signed or notarized. A binary fetched with `curl` or `gh release download`, or built by `cargo install`, is not quarantined and runs as it is. One downloaded in a browser may need `xattr -d com.apple.quarantine hatchzip-link` first. The release builds have RAR support off.

## Usage

```sh
# Report the size and whether it fits; downloads nothing large
hatchzip-link --check https://example.org/data.zip -o ~/data

# Download, verify, extract in place (the archive is removed as it goes)
hatchzip-link https://example.org/data.zip -o ~/data --sha256 9f86d08...

# Keep the downloaded archive
hatchzip-link https://example.org/data.zip -o ~/data --keep-archive

# Drop a partial download and this computer's record of it
hatchzip-link --forget https://example.org/data.zip -o ~/data
```

`--check` on a ZIP release asset hosted on GitHub (run on 3 Dec 2026):

```
hatchzip-x86_64-windows.zip  ZIP, 6 entries (6 files), 2.8 MB to download, 6.6 MB extracted
Destination /Users/me/out has 653.4 GB free.
  Download, then extract in place:     fits: needs about 9.4 MB plus 2.0 GB kept free
  Download, then keep the archive:     fits: needs about 9.4 MB plus 2.0 GB kept free
Server supports resuming (Range, strong ETag).
Final URL: https://release-assets.githubusercontent.com/github-production-release-asset/...?...
```

The space figures from `--check` are an upper bound for now. Before it extracts anything, HatchZip's own planner checks the space again with its exact numbers and stops if it doesn't fit.

| Option | Meaning |
|---|---|
| `-o, --output DIR` | Where to extract. The archive is downloaded there too, so it is on the same disk |
| `--check` | Report only. `--list` adds the entries when the archive's index can be read |
| `--keep-archive` | Keep the downloaded archive |
| `--sha256 HEX` | The SHA-256 you expect. Every download is hashed and verified before extraction; this also checks it against your value |
| `-y, --yes` | Confirm removing the archive during extraction, and starting over when the file on the server changed |
| `--name NAME` | The local file name, instead of the last part of the URL |
| `--token-env VAR` | Send the bearer token in environment variable `VAR` |
| `--allow-http` | Allow plain `http://` URLs |
| `--keep-free SIZE` | Space to leave free during extraction (default `2GB`) |
| `--retries N` | Reconnects after a dropped connection before giving up (default 5) |

Exit status: 0 done (or fits, with `--check`), 3 not enough space, 4 damaged archive, 5 password needed, 130 stopped with progress saved, 1 any other error.

## What `--check` can tell before downloading

| Format | What is known |
|---|---|
| ZIP, ZIP64 | Every entry and the extracted size, from the central directory, read with a few ranged requests |
| 7z, tar, `.tar.gz`, `.tar.bz2`, `.tar.xz`, `.tar.zst`, RAR | The download size only, for now |

The format is told from the file's first bytes, never from the URL or `Content-Type`. Reading the index is capped at 300 requests and 256 MiB; past that the extracted size is reported as unknown.

## Download mode

1. The URL is probed with `HEAD` and a ranged `GET` of the first bytes. The two must agree on the size.
2. The file name comes from the last part of the URL you typed. If that has none, it comes from the last part of the URL the redirects end at. Either way it is reduced to one safe file name. `Content-Disposition` is never used.
3. Unless `--keep-archive` or `--yes` is given, you are asked before the download starts whether the archive may be removed as it is extracted. Without a terminal, only `--yes` answers.
4. The archive downloads to `<name>.hatchzip-download` in the output folder. Every 256 MiB it is flushed to disk and progress is recorded.
5. A dropped connection resumes with `Range` and `If-Range`, guarded by the server's strong `ETag` (or `Last-Modified`). If the file on the server changed, the server sends the whole new file, and `hatchzip-link` starts over only when you confirm (`--yes`). If its size changed too, the download stops and keeps its progress until you `--forget` it, so the next run checks the new size first. Stopping with Ctrl+C or losing the connection for good keeps the progress; run the same command to continue.
6. When complete, the byte count is checked against the length the server gave, and, with `--sha256`, the SHA-256 computed while the file downloaded is compared with yours. Then the file is renamed to `<name>` and handed to `hatchzip-core`, which runs a normal in-place extraction with its own journal, crash safety and checks. The record is saved before the rename, so a crash at that point leaves a record that accepts either name. Every download is hashed with SHA-256 as it streams in (a resume hashes the kept part again first), and the digest is saved in the record. Before core starts on the archive, in the same run or a later one, it is read once more and must be the same file, the same length and the same digest, so an edit in place or a file put under the same name is refused ("Checking the download"). A record without a digest is refused. Once core has its own journal, its record takes over.

### Where progress is kept

Progress records live only in your profile folder, never next to the download:

- Windows: `%LOCALAPPDATA%\HatchZip\link\`
- macOS: `~/Library/Application Support/HatchZip/link/`
- Linux: `$XDG_STATE_HOME/hatchzip/link/` (default `~/.local/state/hatchzip/link/`)

A partial download in the output folder that this computer has no record of is refused, not continued: anyone who could write to that folder could have put it there. The record also holds the file's identity (device and inode, or the Windows volume and file ID), taken when the download was created. The download is reopened without following links, and a file that is a link, has a second name (a hard link) or has another identity is refused before anything is written to it. Operating systems may give a deleted file's number to the next file created, so the identity stops a swap made by renaming another file over the download but cannot tell a file deleted and recreated with the same number; the SHA-256 check before extraction covers that, along with in-place edits.

The record holds the URL as you typed it, query included, since it is matched on that. It is never printed.

### Integrity, and what it can't promise

- Responses with any `Content-Encoding` are refused, since a compressed transfer changes the length and breaks ranges. `Accept-Encoding: identity` is always sent.
- More bytes than a response promised stop the download; fewer means the connection dropped, and it resumes.
- After extraction starts, the archive's own checks run as always (CRC-32 per ZIP entry, xz and zstd checksums, gzip CRC and length, 7z CRCs).
- Every download is verified with SHA-256 before extraction, which catches changes made to the file on this computer after the download. Without `--sha256`, the digest is of whatever the server sent, so a server that sends different bytes under the same length and `ETag` is not detected until an archive checksum fails. Pass `--sha256` when the publisher gives one: it makes the check mean "this is the file I expected".

## Network behavior

- `https://` only, unless `--allow-http` is given. A redirect from `https` to `http` is refused. Up to 10 redirects are followed.
- TLS is [rustls](https://github.com/rustls/rustls) with the operating system's certificate store, so a proxy that uses its own root certificate works as it does in the browser.
- `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY` and `NO_PROXY` are honored.
- The bearer token from `--token-env` is sent only to the host in the URL you typed and dropped on a redirect to any other host, as curl does. It is never written to the progress record or printed. URLs with a user name or password in them are refused.
- Printed URLs have their query string replaced with `?...`, since signed download links carry their signature there. Messages that need the URL again say "the same URL" rather than repeating it.
- The User-Agent is `hatchzip-link/<version>`.
- No cookies, no custom headers, no file-host link resolvers: a direct link to the archive's bytes, or nothing.


## Security

[SECURITY.md](SECURITY.md) lists what the program connects to and what it never does, and how to report a vulnerability privately. [How it works](docs/how-it-works.md) describes the checks between the download and the extraction.

## Building

```sh
cargo build --release
```

Rust 1.95 (pinned in `rust-toolchain.toml`). RAR support is off by default: `--features rar` compiles UnRAR's C++ source, which is under its own license. A build with that feature must ship UnRAR's license text with it; HatchZip's repository has it as `LICENSE-UNRAR`.

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) covers building, the tests (which use a local test server, never the internet), the crash-point test knobs and commit style. The project follows its [Code of Conduct](CODE_OF_CONDUCT.md); [GOVERNANCE.md](GOVERNANCE.md) says how decisions are made and [SPONSORS.md](SPONSORS.md) how the project family is funded.

## Prior art

Other tools already work with archives over HTTP, and this one learned from them:

- [peel](https://github.com/agouin/peel): downloads with parallel ranges and extracts archives (tar, zstd, xz, gzip, bzip2, ZIP, 7z, RAR) while they transfer, resumable, with hole punching to keep disk use flat. The closest to this tool.
- [ripunzip](https://github.com/GoogleChrome/ripunzip): parallel unzip, including over HTTP ranges.
- [unzip-http](https://github.com/saulpw/unzip-http): extracts single files from a remote ZIP over HTTP ranges.
- [remotezip](https://github.com/gtsystem/python-remotezip): reads remote ZIP files over HTTP ranges from Python.
- `curl -L URL | tar -xf -`: streams a tar archive straight into files, with no resume, and ships with every Unix and with Windows 10 and 11.

## License

MIT OR Apache-2.0, at your option: [LICENSE](LICENSE) (MIT) and [LICENSE-APACHE](LICENSE-APACHE).
