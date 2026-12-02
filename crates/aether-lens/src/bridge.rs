//! One-shot loopback HTTP bridge serving the self-submitting upload page to the default browser.
//!
//! `127.0.0.1:0` + a 128-bit random path token, `Host` pinned to `127.0.0.1:<port>` (blocks DNS
//! rebinding), GET only, headers <= 8 KiB with a 2 s read timeout, at most 3 page serves
//! (`/favicon.ico` 404s without counting) and a 30 s hard stop. Opened through the `http`
//! protocol association, so it always lands in the default browser rather than an `.html` editor.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};

pub const MAX_SERVES: usize = 3;
pub const HARD_STOP: Duration = Duration::from_secs(30);
pub const MAX_HEADER_BYTES: usize = 8 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(2);
pub const CSP: &str =
    "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; form-action https:";

/// 16 bytes from the system-preferred RNG, hex encoded.
pub fn random_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    // SAFETY: writes exactly `bytes.len()` bytes into a live local buffer.
    let st = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if st.is_err() {
        return Err("BCryptGenRandom failed".into());
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Page,
    /// Browser favicon probe: 404 that does not count as a serve.
    Favicon,
    NotFound,
}

/// Classifies a raw request head (request line + headers).
pub fn route(head: &str, port: u16, token: &str) -> Route {
    if head.len() > MAX_HEADER_BYTES {
        return Route::NotFound;
    }
    let mut lines = head.split("\r\n");
    let mut parts = lines.next().unwrap_or_default().split(' ');
    let (method, path, version) = (parts.next(), parts.next(), parts.next());
    if method != Some("GET") || !version.is_some_and(|v| v.starts_with("HTTP/1.")) {
        return Route::NotFound;
    }
    let Some(path) = path else { return Route::NotFound };
    if path == "/favicon.ico" {
        return Route::Favicon;
    }
    let want_host = format!("127.0.0.1:{port}");
    let host_ok = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("host"))
        .is_some_and(|(_, v)| v.trim() == want_host);
    let path_ok = !token.is_empty() && path.strip_prefix('/') == Some(token);
    if host_ok && path_ok { Route::Page } else { Route::NotFound }
}

/// `200` with the no-store / no-referrer / nosniff / CSP header set and an exact `Content-Length`.
pub fn page_response(body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: {CSP}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut out = Vec::with_capacity(head.len() + body.len());
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(body);
    out
}

pub fn not_found_response() -> &'static [u8] {
    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
}

/// Reads up to the blank line; `None` on timeout, EOF or more than [`MAX_HEADER_BYTES`].
fn read_head(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let deadline = Instant::now() + READ_TIMEOUT;
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        if buf.len() > MAX_HEADER_BYTES || Instant::now() >= deadline {
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    String::from_utf8(buf).ok()
}

/// Bound loopback listener + token, ready to serve one page.
pub struct Bridge {
    listener: TcpListener,
    port: u16,
    token: String,
}

impl Bridge {
    /// Binds `127.0.0.1:0` before anything is opened in the browser.
    pub fn bind() -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("Bridge bind: {e}"))?;
        let port = listener.local_addr().map_err(|e| format!("Bridge addr: {e}"))?.port();
        Ok(Self { listener, port, token: random_token()? })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/{}", self.port, self.token)
    }

    /// Serves `page` on a background thread; the receiver gets one message per page serve.
    pub fn spawn(self, page: Vec<u8>) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("aether-lens-bridge".into())
            .spawn(move || self.serve(&page_response(&page), &tx));
        rx
    }

    fn serve(self, response: &[u8], tx: &mpsc::Sender<()>) {
        if self.listener.set_nonblocking(true).is_err() {
            return;
        }
        let deadline = Instant::now() + HARD_STOP;
        let mut served = 0;
        while served < MAX_SERVES && Instant::now() < deadline {
            let mut stream = match self.listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(15));
                    continue;
                }
                Err(_) => break,
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let route = read_head(&mut stream).map_or(Route::NotFound, |h| route(&h, self.port, &self.token));
            let body: &[u8] = if route == Route::Page { response } else { not_found_response() };
            if stream.write_all(body).is_ok() && route == Route::Page {
                served += 1;
                let _ = tx.send(());
            }
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "00112233445566778899aabbccddeeff";

    fn req(line: &str, host: &str) -> String {
        format!("{line}\r\nHost: {host}\r\nUser-Agent: test\r\n\r\n")
    }

    #[test]
    fn token_is_128_bit_hex_and_unique() {
        let (a, b) = (random_token().unwrap(), random_token().unwrap());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn routes_only_exact_token_get_with_pinned_host() {
        let good = req(&format!("GET /{TOKEN} HTTP/1.1"), "127.0.0.1:5000");
        assert_eq!(route(&good, 5000, TOKEN), Route::Page);
        assert_eq!(route(&req(&format!("GET /{TOKEN} HTTP/1.1"), "evil.test:5000"), 5000, TOKEN), Route::NotFound);
        assert_eq!(route(&req(&format!("GET /{TOKEN} HTTP/1.1"), "127.0.0.1:5001"), 5000, TOKEN), Route::NotFound);
        assert_eq!(route(&req("GET /wrongtoken HTTP/1.1", "127.0.0.1:5000"), 5000, TOKEN), Route::NotFound);
        assert_eq!(route(&req(&format!("GET /{TOKEN}x HTTP/1.1"), "127.0.0.1:5000"), 5000, TOKEN), Route::NotFound);
        assert_eq!(route(&req("GET / HTTP/1.1", "127.0.0.1:5000"), 5000, ""), Route::NotFound);
        assert_eq!(route(&req(&format!("POST /{TOKEN} HTTP/1.1"), "127.0.0.1:5000"), 5000, TOKEN), Route::NotFound);
        assert_eq!(route(&format!("GET /{TOKEN} HTTP/1.1\r\n\r\n"), 5000, TOKEN), Route::NotFound);
        assert_eq!(route(&req("GET /favicon.ico HTTP/1.1", "127.0.0.1:5000"), 5000, TOKEN), Route::Favicon);
        let huge = format!("GET /{TOKEN} HTTP/1.1\r\nHost: 127.0.0.1:5000\r\nX: {}\r\n\r\n", "a".repeat(9000));
        assert_eq!(route(&huge, 5000, TOKEN), Route::NotFound);
    }

    #[test]
    fn response_carries_security_headers_and_length() {
        let r = String::from_utf8(page_response(b"<p>hi</p>")).unwrap();
        for h in [
            "Content-Type: text/html; charset=utf-8",
            "Content-Length: 9\r\n",
            "Cache-Control: no-store",
            "Referrer-Policy: no-referrer",
            "X-Content-Type-Options: nosniff",
            "Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; form-action https:",
            "Connection: close",
        ] {
            assert!(r.contains(h), "{h}");
        }
        assert!(r.ends_with("\r\n\r\n<p>hi</p>"));
    }

    #[test]
    fn serves_page_three_times_and_ignores_favicon() {
        let bridge = Bridge::bind().unwrap();
        let (port, url) = (bridge.port, bridge.url());
        let path = url.rsplit('/').next().unwrap().to_string();
        let rx = bridge.spawn(b"PAGE".to_vec());
        let get = |p: &str, host: &str| {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(req(&format!("GET /{p} HTTP/1.1"), host).as_bytes()).unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            out
        };
        let host = format!("127.0.0.1:{port}");
        assert!(get("favicon.ico", &host).starts_with("HTTP/1.1 404"));
        assert!(get(&path, "localhost").starts_with("HTTP/1.1 404"));
        for _ in 0..MAX_SERVES {
            let page = get(&path, &host);
            assert!(page.starts_with("HTTP/1.1 200") && page.ends_with("PAGE"), "{page}");
        }
        assert_eq!(rx.try_iter().count(), MAX_SERVES);
    }
}
