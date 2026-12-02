//! The HTTP side: one blocking client, redirects followed by hand so the
//! rules about schemes and the token are ours, and the facts a download
//! and a check need about the file behind a URL.

use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use ureq::http::{HeaderMap, StatusCode, Uri};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::{Agent, Body};

const MAX_REDIRECTS: usize = 10;

/// The bytes read from the start of the file to tell its format.
pub const SNIFF_LEN: u64 = 4096;

pub struct Client {
    agent: Agent,
    /// The bearer token and the URL whose host it belongs to.
    token: Option<(String, Uri)>,
    allow_http: bool,
}

pub struct Reply {
    pub status: StatusCode,
    /// The URL that answered, after redirects.
    pub url: Uri,
    pub headers: HeaderMap,
    pub body: Body,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// Compressed transfer changes the length and breaks byte ranges, so a
    /// response with any encoding but identity is refused, whatever was asked.
    pub fn refuse_encoding(&self) -> Result<()> {
        match self.header("content-encoding") {
            Some(e) if !e.trim().eq_ignore_ascii_case("identity") && !e.trim().is_empty() => {
                bail!(
                    "the server sent the file with Content-Encoding: {e}, which changes its \
                     length and breaks resuming. hatchzip-link asks for the bytes as they are \
                     and cannot use this server. Nothing was written"
                )
            }
            _ => Ok(()),
        }
    }

    pub fn content_length(&self) -> Option<u64> {
        self.header("content-length")?.trim().parse().ok()
    }

    /// `Content-Range: bytes <start>-<end>/<total>` as `(start, end, total)`.
    pub fn content_range(&self) -> Option<(u64, u64, Option<u64>)> {
        let v = self.header("content-range")?.trim();
        let v = v.strip_prefix("bytes ")?;
        let (range, total) = v.split_once('/')?;
        let (start, end) = range.split_once('-')?;
        let total = if total == "*" {
            None
        } else {
            Some(total.parse().ok()?)
        };
        Some((start.parse().ok()?, end.parse().ok()?, total))
    }

    pub fn etag(&self) -> Option<String> {
        self.header("etag").map(|s| s.trim().to_string())
    }

    pub fn last_modified(&self) -> Option<String> {
        self.header("last-modified").map(|s| s.trim().to_string())
    }
}

/// A URL for messages and records: without the query, which for a signed
/// download link holds the signature.
pub fn shown(u: &Uri) -> String {
    let scheme = u.scheme_str().unwrap_or("https");
    let authority = u.authority().map(|a| a.as_str()).unwrap_or_default();
    let query = if u.query().is_some() { "?..." } else { "" };
    format!("{scheme}://{authority}{}{query}", u.path())
}

/// A strong ETag can guard a ranged request; a weak one (`W/"..."`) cannot.
pub fn strong(etag: &str) -> bool {
    !etag.starts_with("W/")
}

impl Client {
    /// `token` is for `url`'s host only. The URL is checked before anything
    /// connects.
    pub fn new(url: &str, token: Option<String>, allow_http: bool) -> Result<(Self, Uri)> {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            // The operating system's roots, so a corporate proxy with its own
            // root certificate works the way it does in the browser.
            .root_certs(RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        let agent: Agent = Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .user_agent(format!("hatchzip-link/{}", env!("CARGO_PKG_VERSION")))
            .accept_encoding("identity")
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_per_read(Some(Duration::from_secs(60)))
            .build()
            .into();
        let mut client = Self {
            agent,
            token: None,
            allow_http,
        };
        let uri: Uri = url
            .parse()
            .with_context(|| format!("{url} is not a valid URL"))?;
        client.check_scheme(&uri, None)?;
        if uri.authority().is_some_and(|a| a.as_str().contains('@')) {
            bail!(
                "the URL has a user name or password in it, which would be sent to every host \
                 it redirects to. Put a bearer token in an environment variable and pass \
                 --token-env NAME instead"
            );
        }
        client.token = token.map(|t| (t, uri.clone()));
        Ok((client, uri))
    }

    fn check_scheme(&self, uri: &Uri, from: Option<&Uri>) -> Result<()> {
        match uri.scheme_str() {
            Some("https") => Ok::<(), anyhow::Error>(()),
            Some("http") if from.is_some_and(|f| f.scheme_str() == Some("https")) => bail!(
                "{} redirected from https to plain http ({}), which is refused",
                from.map(shown).unwrap_or_default(),
                shown(uri)
            ),
            Some("http") if self.allow_http => Ok(()),
            Some("http") => bail!(
                "{} is plain http, which anyone on the way can change. Use https, or pass \
                 --allow-http (and --sha256) if this server has no https",
                shown(uri)
            ),
            _ => bail!("{}: only https URLs are supported", shown(uri)),
        }?;
        if uri.host().is_none() {
            bail!("{} has no host", shown(uri));
        }
        Ok(())
    }

    /// Sends `GET` or `HEAD`, following up to ten redirects. The token goes
    /// only to the host the person named and is dropped on a redirect
    /// anywhere else, as curl does.
    pub fn send(&self, head: bool, url: &Uri, headers: &[(&str, String)]) -> Result<Reply> {
        let mut current = url.clone();
        for _ in 0..=MAX_REDIRECTS {
            let mut req = if head {
                self.agent.head(current.clone())
            } else {
                self.agent.get(current.clone())
            };
            for (k, v) in headers {
                req = req.header(*k, v);
            }
            if let Some((t, home)) = &self.token
                && same_origin(&current, home)
            {
                req = req.header("authorization", format!("Bearer {t}"));
            }
            let resp = req.call().map_err(|e| describe(e, &current))?;
            let status = resp.status();
            if status.is_redirection() && status != StatusCode::NOT_MODIFIED {
                let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                    bail!(
                        "{} answered {status} without saying where to",
                        shown(&current)
                    );
                };
                let next = resolve(&current, loc)?;
                self.check_scheme(&next, Some(&current))?;
                current = next;
                continue;
            }
            let (parts, body) = resp.into_parts();
            return Ok(Reply {
                status,
                url: current,
                headers: parts.headers,
                body,
            });
        }
        bail!("{} redirected more than {MAX_REDIRECTS} times", shown(url));
    }
}

fn describe(e: ureq::Error, url: &Uri) -> anyhow::Error {
    let host = url.host().unwrap_or("the server");
    anyhow::Error::new(e).context(format!(
        "could not reach {host}. Check the URL and your connection, or the HTTPS_PROXY \
         setting if you use a proxy"
    ))
}

fn origin(u: &Uri) -> (Option<&str>, Option<&str>, Option<u16>) {
    let port = u.port_u16().or(match u.scheme_str() {
        Some("https") => Some(443),
        Some("http") => Some(80),
        _ => None,
    });
    (u.scheme_str(), u.host(), port)
}

fn same_origin(a: &Uri, b: &Uri) -> bool {
    let (sa, ha, pa) = origin(a);
    let (sb, hb, pb) = origin(b);
    sa == sb && pa == pb && ha.map(str::to_ascii_lowercase) == hb.map(str::to_ascii_lowercase)
}

/// A `Location` header against the URL that sent it.
fn resolve(base: &Uri, loc: &str) -> Result<Uri> {
    let loc = loc.trim();
    let scheme = base.scheme_str().unwrap_or("https");
    let authority = base.authority().map(|a| a.as_str()).unwrap_or_default();
    let joined = if loc.contains("://") {
        loc.to_string()
    } else if let Some(rest) = loc.strip_prefix("//") {
        format!("{scheme}://{rest}")
    } else if loc.starts_with('/') {
        format!("{scheme}://{authority}{loc}")
    } else {
        let path = base.path();
        let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
        let dir = if dir.is_empty() { "/" } else { dir };
        format!("{scheme}://{authority}{dir}{loc}")
    };
    joined
        .parse()
        .with_context(|| format!("the server redirected to an invalid URL: {loc}"))
}

/// What the server says about the file before anything large is read.
pub struct Facts {
    /// The URL that answered, after redirects.
    pub url: Uri,
    pub len: u64,
    /// The server answered a ranged request with the range.
    pub ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// The first bytes, up to [`SNIFF_LEN`], for telling the format.
    pub head: Vec<u8>,
}

impl Facts {
    pub fn strong_etag(&self) -> Option<&str> {
        self.etag.as_deref().filter(|e| strong(e))
    }

    /// The validator for `If-Range`: a strong ETag, else `Last-Modified`.
    pub fn validator(&self) -> Option<&str> {
        self.strong_etag().or(self.last_modified.as_deref())
    }
}

/// `HEAD`, then a ranged `GET` of the first bytes. Some servers refuse
/// `HEAD` or answer it differently from `GET`, so the `GET` decides, and
/// the two must agree on the size when both give one.
pub fn probe(client: &Client, url: &Uri) -> Result<Facts> {
    let identity = ("accept-encoding", "identity".to_string());
    // A server that hangs up on HEAD is treated like one that refuses it:
    // the ranged GET decides.
    let head_len = match client.send(true, url, std::slice::from_ref(&identity)) {
        Ok(head) if head.status.is_success() => {
            head.refuse_encoding()?;
            head.content_length()
        }
        _ => None,
    };

    let range = ("range", format!("bytes=0-{}", SNIFF_LEN - 1));
    let reply = client.send(false, url, &[identity, range])?;
    reply.refuse_encoding()?;
    let (len, ranges) = match reply.status {
        StatusCode::PARTIAL_CONTENT => {
            let Some((0, _, Some(total))) = reply.content_range() else {
                bail!(
                    "{} answered a ranged request without a usable Content-Range header",
                    shown(&reply.url)
                );
            };
            (total, true)
        }
        StatusCode::OK => {
            let Some(len) = reply.content_length() else {
                bail!(
                    "{} does not say how large the file is (no Content-Length), so the download \
                     could not be checked. hatchzip-link needs a server that sends one",
                    shown(&reply.url)
                );
            };
            (len, false)
        }
        // An empty file has no byte 0 to send.
        StatusCode::RANGE_NOT_SATISFIABLE => bail!("{} is an empty file", shown(&reply.url)),
        s => bail!("{} answered {s}", shown(&reply.url)),
    };
    if let Some(h) = head_len
        && h != len
    {
        bail!(
            "{} gives two sizes for the file ({h} bytes to HEAD, {len} to GET), so its length \
             cannot be trusted",
            shown(&reply.url)
        );
    }
    let etag = reply.etag();
    let last_modified = reply.last_modified();
    let final_url = reply.url.clone();
    let mut first = Vec::new();
    reply
        .body
        .into_reader()
        .take(SNIFF_LEN)
        .read_to_end(&mut first)
        .with_context(|| format!("reading the start of {}", shown(&final_url)))?;
    Ok(Facts {
        url: final_url,
        len,
        ranges,
        etag,
        last_modified,
        head: first,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_locations() {
        let base: Uri = "https://a.example/x/y/file.zip?sig=1".parse().unwrap();
        let r = |l| resolve(&base, l).unwrap().to_string();
        assert_eq!(r("https://b.example/z"), "https://b.example/z");
        assert_eq!(r("//c.example/z"), "https://c.example/z");
        assert_eq!(r("/root.zip"), "https://a.example/root.zip");
        assert_eq!(r("other.zip"), "https://a.example/x/y/other.zip");
    }

    #[test]
    fn checks_schemes() {
        let (c, u) = Client::new("https://a.example/x.zip", None, true).unwrap();
        let down: Uri = "http://a.example/x.zip".parse().unwrap();
        assert!(c.check_scheme(&down, Some(&u)).is_err(), "https to http");
        assert!(Client::new("ftp://a.example/x", None, true).is_err());
        assert!(Client::new("file:///etc/passwd", None, true).is_err());
        assert!(Client::new("http://a.example/x", None, false).is_err());
        assert!(Client::new("http://a.example/x", None, true).is_ok());
        assert!(Client::new("https://user:pw@a.example/x", None, false).is_err());
    }

    #[test]
    fn origins() {
        let a: Uri = "https://a.example/x".parse().unwrap();
        let b: Uri = "https://A.example:443/y".parse().unwrap();
        let c: Uri = "https://a.example:8443/y".parse().unwrap();
        let d: Uri = "https://cdn.example/y".parse().unwrap();
        assert!(same_origin(&a, &b));
        assert!(!same_origin(&a, &c));
        assert!(!same_origin(&a, &d));
    }
}
