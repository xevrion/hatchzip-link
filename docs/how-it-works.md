# How it works

This document describes what `hatchzip-link` does between receiving a URL and handing an archive to `hatchzip-core`, and why each step happens in that order. Read it before changing `src/http.rs`, `src/download.rs`, `src/record.rs` or `src/extract.rs`.

## The space problem

Fetching an archive and then extracting it needs room for both at once: the archive and a full copy of its contents. `hatchzip-link` checks that before downloading anything large, and then lets HatchZip's engine give the archive's space back as the files come out, so the disk holds little more than the output. How that part works is in [HatchZip's documentation](https://github.com/xevrion/hatchzip/blob/main/docs/how-it-works.md).

## Probe

The URL is probed with `HEAD` and a ranged `GET` of the first bytes. The two must agree on the size. The probe also learns whether the server supports `Range`, and whether it gives a strong `ETag` (or a `Last-Modified`) to guard a resume with.

- Redirects are followed by hand, up to 10. A redirect from `https` to `http` is refused, and the bearer token (if any) is dropped on a redirect to another host.
- A response with any `Content-Encoding` is refused, since a compressed transfer changes the length and breaks ranges.
- The file name comes from the URL as typed, then from the URL the redirects end at, and is reduced to one safe name. `Content-Disposition` is never used.

The format is told from the file's first bytes, not from the URL or the `Content-Type`.

## Fit check

`--check` stops after the probe and, for ZIP, the index read. It compares what the archive needs with the free space where the output goes and prints the result. Download mode runs the same check before it writes anything. The figures are an upper bound for now: HatchZip's planner checks the space again with exact numbers before it extracts anything, and stops if it does not fit.

## Index reads over Range

A ZIP keeps its entry list in the central directory at the end of the file. `src/zipdir.rs` finds the end record (and the ZIP64 one) with a ranged read from the end, then reads the central directory, so the extracted size is known without downloading the archive.

`src/remote.rs` does every ranged read within a budget of 300 requests and 256 MiB. Past it, the extracted size is reported as unknown rather than guessed. Every response's range and length are checked before its bytes are used.

Other formats report only the download size for now.

## Download

The archive downloads to `<name>.hatchzip-download` in the output folder, which is on the same disk as the extraction. Every 256 MiB it is flushed to disk and the record is moved forward, so a crash loses at most that much.

A dropped connection resumes with `Range` and `If-Range`, guarded by the strong `ETag`. If the file on the server changed, the server sends the whole new file, and `hatchzip-link` starts over only when you confirm with `--yes`. If its size changed too, the download stops and keeps its progress until `--forget`, so the next run checks the new size first.

More bytes than a response promised stop the download. Fewer mean the connection dropped, and it resumes.

## The record in the profile folder

Progress records live only in the profile folder, never next to the download, so anyone who can write to the output folder cannot make a file look like one of ours. A record holds the URL as typed (it is matched on that, and never printed), the expected size, the validator, how much is flushed and its identity: the device and inode, or the Windows volume and file ID.

- A partial download with no record on this computer is refused, not continued.
- The file is reopened without following links. A link, a file with a second name or a file with another identity is refused before anything is written to it.
- The record is saved before the final rename, so a crash at that point leaves a record that accepts either name.

## SHA-256 always

Every download is hashed as it streams in (a resume hashes the kept part again first), and the digest is saved in the record. With `--sha256`, it is also compared with your value.

Before `hatchzip-core` starts on the archive, in the same run or a later one, the file is read once more and must have the same identity, the same length and the same digest as the record says. An edit in place, or a different file put under the same name, is refused. A record without a digest is refused.

File numbers can be reused by the operating system after a deletion, so the identity check cannot tell a deleted and recreated file from the original. The digest covers that case.

Without `--sha256`, the digest is of whatever the server sent. A server that sends different bytes under the same length and `ETag` is not detected until an archive checksum fails. `--sha256` makes the check mean "this is the file I expected".

## Hand-off to hatchzip-core

When the download is complete, the byte count is checked against the length the server gave, the file is renamed to `<name>`, and `src/extract.rs` hands it to `hatchzip-core`, which runs a normal in-place extraction with its own journal, crash safety and checks. From then on its record takes over. `hatchzip-core` is pinned to an exact version, since its API changes between 0.1.x releases.

The steps between flushing and extraction have named crash points (`checkpoint`, `record`, `renamed`, `handoff`) so that tests can stop the program at each and check that the next run continues correctly. See [CONTRIBUTING.md](../CONTRIBUTING.md#test-knobs).

## What is not done yet

- **Streaming.** Extracting while the download is still running is planned, not built. Today the whole archive is on disk, and verified, before extraction starts.
- **Fit checks for formats other than ZIP.** Only the download size is known for 7z, tar and RAR.
- **End to end tests for formats other than ZIP.** Core extracts them, but this repository only tests ZIP.
