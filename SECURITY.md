# Security policy

## Supported versions

Security fixes go into the latest release, and into `main` until the next one. Older releases are not patched.

## Reporting a vulnerability

Report vulnerabilities privately through GitHub's [private vulnerability reporting](https://github.com/xevrion/hatchzip-link/security/advisories/new) (the Security tab, then "Report a vulnerability"). Do not open a public issue.

You can expect an initial response within seven days. Once the issue is confirmed, a fix is prepared privately and published together with an advisory. Reporters are credited unless they prefer otherwise.

A problem in extraction itself (paths, links, journals, truncation) is usually in `hatchzip-core`; report those to [HatchZip](https://github.com/xevrion/hatchzip/security/advisories/new). Either repository is fine when in doubt.

## What hatchzip-link does and does not do

- It connects to the URL it is given, to the hosts that URL redirects to, and to a proxy you configure (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`). Nothing else.
- It has no telemetry and no accounts, and it never checks for updates. It collects nothing and sends nothing about you; the User-Agent is `hatchzip-link/<version>`.
- It sends a bearer token only when you name an environment variable with `--token-env`, only to the host in the URL you typed, and never after a redirect to another host. The token is never printed or saved.
- It takes the file name from the URL you typed; if that has none, from the last segment of the URL the redirects end at, reduced to one safe file name. `Content-Disposition` is never used, and no name is ever used as a path.
- It trusts only its own records in your profile folder about a partial download, never files found next to it. It reopens a download without following links and refuses one that is a link, a hard link or another file than the one it created.
- It hashes every download with SHA-256 while it streams in and checks the archive against that digest right before extraction, so a change made to the file after the download is refused. `--sha256` adds a comparison with the hash you expect.
- Once downloaded, the archive is extracted by `hatchzip-core` with every check HatchZip makes before it touches anything.

## Threats in scope

The threat model is HatchZip's plus a hostile or broken server: lying lengths, ignored or wrong ranges, a file that changes during the download, compressed transfer encodings, redirects to plain http or to other hosts, and slow or stalled connections. Reports that show one of these leading to a wrong file being extracted, a file written outside the output folder, or a token sent where it should not go are in scope.

Findings from automated scanners are accepted only when they have been confirmed to be real and reachable in hatchzip-link.
