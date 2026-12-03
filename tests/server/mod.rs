//! A small HTTP/1.1 server on 127.0.0.1 for the tests, with the faults a
//! real server can have: no ranges, a changed ETag, two different lengths,
//! a dropped connection, a compressed transfer, a redirect, a refused or
//! dropped HEAD, a range claiming fewer bytes than it sends.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    #[allow(dead_code)]
    pub path: String,
    pub headers: HashMap<String, String>,
}

pub struct State {
    pub body: Vec<u8>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub ranges: bool,
    pub content_encoding: Option<String>,
    /// Content-Length to send to HEAD instead of the real one.
    pub head_len: Option<u64>,
    /// Content-Length to send to a whole-file GET instead of the real one.
    pub get_len: Option<u64>,
    /// Each entry drops one open-ended GET after that many body bytes.
    pub drops: Vec<u64>,
    /// `path` answers 302 with this Location.
    pub redirects: HashMap<String, String>,
    /// HEAD answers this status with no body.
    pub head_status: Option<u16>,
    /// HEAD gets no answer: the connection is closed.
    pub head_hangup: bool,
    /// A ranged reply's Content-Range ends this many bytes early, while the
    /// body and Content-Length still carry the whole range.
    pub range_short: u64,
    pub seen: Vec<Seen>,
}

impl State {
    fn new(body: Vec<u8>) -> Self {
        Self {
            body,
            etag: Some("\"v1\"".into()),
            last_modified: Some("Wed, 02 Dec 2026 10:00:00 GMT".into()),
            ranges: true,
            content_encoding: None,
            head_len: None,
            get_len: None,
            drops: Vec::new(),
            redirects: HashMap::new(),
            head_status: None,
            head_hangup: false,
            range_short: 0,
            seen: Vec::new(),
        }
    }
}

pub struct Server {
    pub port: u16,
    pub state: Arc<Mutex<State>>,
}

impl Server {
    pub fn start(body: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::new(Mutex::new(State::new(body)));
        let s = state.clone();
        thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let s = s.clone();
                thread::spawn(move || {
                    let _ = serve(conn, &s);
                });
            }
        });
        Self { port, state }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.with(|s| s.seen.clone())
    }

    /// The GETs after the probe, the ones that download.
    pub fn downloads(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|r| r.method == "GET")
            .filter(|r| r.headers.get("range").is_none_or(|v| v.ends_with('-')))
            .collect()
    }
}

fn serve(conn: TcpStream, state: &Mutex<State>) -> std::io::Result<()> {
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h == "\r\n" {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let mut s = state.lock().unwrap();
    s.seen.push(Seen {
        method: method.clone(),
        path: path.clone(),
        headers: headers.clone(),
    });
    let mut out = conn;
    if let Some(to) = s.redirects.get(&path) {
        let resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        out.write_all(resp.as_bytes())?;
        return Ok(());
    }
    if method == "HEAD" && s.head_hangup {
        out.shutdown(Shutdown::Both)?;
        return Ok(());
    }
    if method == "HEAD"
        && let Some(code) = s.head_status
    {
        let resp =
            format!("HTTP/1.1 {code} Refused\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        out.write_all(resp.as_bytes())?;
        return Ok(());
    }

    let total = s.body.len() as u64;
    let mut range = headers
        .get("range")
        .filter(|_| s.ranges)
        .and_then(|r| r.strip_prefix("bytes="))
        .and_then(|r| r.split_once('-'))
        .map(|(a, b)| {
            let a: u64 = a.parse().unwrap();
            let b: u64 = if b.is_empty() {
                total - 1
            } else {
                b.parse::<u64>().unwrap().min(total - 1)
            };
            (a, b)
        });
    if let Some(ir) = headers.get("if-range")
        && Some(ir) != s.etag.as_ref()
        && Some(ir) != s.last_modified.as_ref()
    {
        range = None;
    }
    let open_ended = headers.get("range").is_none_or(|v| v.ends_with('-'));
    let mut head = String::new();
    let (start, end) = match range {
        Some((a, b)) => {
            head.push_str("HTTP/1.1 206 Partial Content\r\n");
            let claimed = if open_ended {
                b.saturating_sub(s.range_short).max(a)
            } else {
                b
            };
            head.push_str(&format!("Content-Range: bytes {a}-{claimed}/{total}\r\n"));
            (a, b + 1)
        }
        None => {
            head.push_str("HTTP/1.1 200 OK\r\n");
            (0, total)
        }
    };
    let mut len = end - start;
    if method == "HEAD"
        && let Some(l) = s.head_len
    {
        len = l;
    }
    if method == "GET"
        && range.is_none()
        && let Some(l) = s.get_len
    {
        len = l;
    }
    head.push_str(&format!("Content-Length: {len}\r\n"));
    if s.ranges {
        head.push_str("Accept-Ranges: bytes\r\n");
    }
    if let Some(e) = &s.etag {
        head.push_str(&format!("ETag: {e}\r\n"));
    }
    if let Some(l) = &s.last_modified {
        head.push_str(&format!("Last-Modified: {l}\r\n"));
    }
    if let Some(c) = &s.content_encoding {
        head.push_str(&format!("Content-Encoding: {c}\r\n"));
    }
    head.push_str("Connection: close\r\n\r\n");
    out.write_all(head.as_bytes())?;
    if method == "HEAD" {
        return Ok(());
    }
    let body = s.body[start as usize..(start + len.min(end - start)) as usize].to_vec();
    let drop_at = if open_ended && !s.drops.is_empty() {
        Some(s.drops.remove(0))
    } else {
        None
    };
    drop(s);
    match drop_at {
        Some(n) => {
            out.write_all(&body[..(n as usize).min(body.len())])?;
            out.flush()?;
            out.shutdown(Shutdown::Both)?;
        }
        None => out.write_all(&body)?,
    }
    Ok(())
}
