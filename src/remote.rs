//! Ranged reads of a remote file, within a fixed budget, for `--check`.

use std::io::Read;

use anyhow::{Context, Result, bail};
use ureq::http::{StatusCode, Uri};

use crate::http::{Client, Facts, shown};
use crate::zipdir::ReadAt;

/// Past either limit `--check` says "unknown" rather than keep asking.
const MAX_REQUESTS: u32 = 300;
const MAX_BYTES: u64 = 256 << 20;
/// One request reads at most this much, so a slow server shows progress
/// and a dropped connection costs little.
const MAX_PER_REQUEST: u64 = 16 << 20;

pub struct Remote<'a> {
    client: &'a Client,
    url: Uri,
    len: u64,
    validator: Option<String>,
    pub requests: u32,
    pub bytes: u64,
}

impl<'a> Remote<'a> {
    pub fn new(client: &'a Client, facts: &Facts) -> Self {
        Self {
            client,
            url: facts.url.clone(),
            len: facts.len,
            validator: facts.validator().map(str::to_string),
            requests: 0,
            bytes: 0,
        }
    }

    fn fetch(&mut self, off: u64, len: u64, out: &mut Vec<u8>) -> Result<()> {
        if self.requests >= MAX_REQUESTS || self.bytes + len > MAX_BYTES {
            bail!(
                "reading the archive's index would take more than {MAX_REQUESTS} requests or \
                 {} MiB",
                MAX_BYTES >> 20
            );
        }
        self.requests += 1;
        let last = off + len - 1;
        let mut headers = vec![
            ("accept-encoding", "identity".to_string()),
            ("range", format!("bytes={off}-{last}")),
        ];
        // The whole file instead of the range if it changed since the probe,
        // which the status check below then refuses.
        if let Some(v) = &self.validator {
            headers.push(("if-range", v.clone()));
        }
        let reply = self.client.send(false, &self.url, &headers)?;
        reply.refuse_encoding()?;
        if reply.status != StatusCode::PARTIAL_CONTENT {
            bail!(
                "{} answered {} to a ranged request, so the file changed or the server stopped \
                 honoring ranges",
                shown(&reply.url),
                reply.status
            );
        }
        match reply.content_range() {
            Some((s, e, t)) if s == off && e == last && t.is_none_or(|t| t == self.len) => {}
            _ => bail!(
                "{} sent a different range than asked for (Content-Range: {})",
                shown(&reply.url),
                reply.header("content-range").unwrap_or("none")
            ),
        }
        let start = out.len();
        reply
            .body
            .into_reader()
            .take(len)
            .read_to_end(out)
            .with_context(|| format!("reading bytes {off}-{last} of {}", shown(&self.url)))?;
        let got = (out.len() - start) as u64;
        self.bytes += got;
        if got != len {
            bail!(
                "the connection to {} dropped after {got} of {len} bytes",
                self.url.host().unwrap_or("the server")
            );
        }
        Ok(())
    }
}

impl ReadAt for Remote<'_> {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&mut self, off: u64, len: usize) -> Result<Vec<u8>> {
        let len = len as u64;
        if len == 0 {
            return Ok(Vec::new());
        }
        if off.checked_add(len).is_none_or(|e| e > self.len) {
            bail!("the archive points past its own end; it is damaged");
        }
        let mut out = Vec::with_capacity(len as usize);
        let mut at = off;
        while at < off + len {
            let n = (off + len - at).min(MAX_PER_REQUEST);
            self.fetch(at, n, &mut out)?;
            at += n;
        }
        Ok(out)
    }
}
