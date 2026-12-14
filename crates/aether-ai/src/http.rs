//! Minimal HTTPS GET over WinHTTP with short timeouts.
//!
//! Redirects and cookies are disabled so bearer tokens never leave the requested host.
//! Error messages carry only static text and status codes.

use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

/// `GET url` with headers, returning the body of a 200 response.
pub(crate) type HttpGet = fn(&str, &[(&str, &str)]) -> Result<Vec<u8>, String>;

/// `POST url` with headers and body, returning the body of a 200 response.
pub(crate) type HttpPost = fn(&str, &[(&str, &str)], &[u8]) -> Result<Vec<u8>, String>;

const TIMEOUT_MS: i32 = 8_000;
const TOTAL_BUDGET: Duration = Duration::from_secs(15);
const MAX_BODY: usize = 2 * 1024 * 1024;

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self, String> {
        if raw.is_null() {
            Err("Cannot initialize HTTPS request".to_string())
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is non-null, owned by this wrapper and closed exactly once.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

#[derive(Debug, PartialEq)]
struct Target {
    host: String,
    port: u16,
    path: String,
}

fn parse_url(url: &str) -> Result<Target, String> {
    let invalid = || "Invalid URL".to_string();
    let (scheme, rest) = url.trim().split_once("://").ok_or_else(invalid)?;
    if !scheme.eq_ignore_ascii_case("https") {
        return Err("Only HTTPS URLs are supported".to_string());
    }
    let rest = rest.split('#').next().unwrap_or_default();
    let split = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split);
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| invalid())?),
        None => (authority, 443),
    };
    let host_ok = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if !host_ok || port == 0 || tail.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(invalid());
    }
    let path = if tail.starts_with('/') {
        tail.to_string()
    } else {
        format!("/{tail}")
    };
    Ok(Target {
        host: host.to_string(),
        port,
        path,
    })
}

/// HTTPS-only `GET` (8 s per operation, 15 s total, 2 MiB cap, no redirects or cookies) returning a 200 body.
pub fn get(url: &str, headers: &[(&str, &str)]) -> Result<Vec<u8>, String> {
    send(w!("GET"), url, headers, None)
}

/// HTTPS-only `POST` with explicit headers and payload (used for OAuth token refresh).
pub(crate) fn post(url: &str, headers: &[(&str, &str)], payload: &[u8]) -> Result<Vec<u8>, String> {
    send(w!("POST"), url, headers, Some(payload))
}

fn send(method: PCWSTR, url: &str, headers: &[(&str, &str)], payload: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let target = parse_url(url)?;
    let deadline = Instant::now() + TOTAL_BUDGET;
    let host = HSTRING::from(target.host.as_str());
    let path = HSTRING::from(target.path.as_str());
    let has_accept = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept"));
    let header_text: String = (!has_accept)
        .then_some(("Accept", "application/json"))
        .into_iter()
        .chain(headers.iter().copied())
        .map(|(k, v)| format!("{k}: {v}\r\n"))
        .collect();
    let header_wide: Vec<u16> = header_text.encode_utf16().collect();
    let offline = |_| "Request failed or timed out".to_string();

    // SAFETY: all handles are checked and outlive their use (dropped in reverse order), and all
    // buffers passed to WinHTTP are live, correctly sized locals for synchronous calls.
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("AetherShell/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS)
            .map_err(|_| "Cannot configure HTTPS timeouts".to_string())?;
        let connection = Handle::new(WinHttpConnect(session.0, &host, target.port, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            connection.0,
            method,
            &path,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let disabled = (WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES).to_ne_bytes();
        WinHttpSetOption(
            Some(request.0.cast_const()),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disabled),
        )
        .map_err(|_| "Cannot configure HTTPS request".to_string())?;
        let (opt_ptr, opt_len) = match payload {
            Some(b) if !b.is_empty() => (Some(b.as_ptr().cast()), b.len() as u32),
            _ => (None, 0),
        };
        WinHttpSendRequest(request.0, Some(&header_wide), opt_ptr, opt_len, opt_len, 0).map_err(offline)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(offline)?;

        let mut status = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(offline)?;
        match status {
            200 => {}
            401 | 403 => return Err(format!("Access denied (HTTP {status}); sign in again")),
            429 => return Err("Rate limited (HTTP 429)".to_string()),
            _ => return Err(format!("HTTP {status}")),
        }

        let mut body = Vec::new();
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            if Instant::now() >= deadline {
                return Err("Request timed out".to_string());
            }
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut read,
            )
            .map_err(offline)?;
            if read == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() > MAX_BODY {
                return Err("Response too large".to_string());
            }
        }
    }
}

/// Percent-encodes `s` for a URL query value (RFC 3986 unreserved bytes kept, space = `%20`).
pub fn url_encode(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_encode_is_rfc3986_query_safe() {
        assert_eq!(url_encode("a b&c=d/é~"), "a%20b%26c%3Dd%2F%C3%A9~");
        assert_eq!(url_encode("こんにちは"), "%E3%81%93%E3%82%93%E3%81%AB%E3%81%A1%E3%81%AF");
        assert_eq!(url_encode(""), "");
    }

    #[test]
    fn url_parsing() {
        let t = parse_url("HTTPS://example.com:8443/a?b=c#frag").unwrap();
        assert_eq!(
            t,
            Target {
                host: "example.com".into(),
                port: 8443,
                path: "/a?b=c".into()
            }
        );
        assert_eq!(parse_url("https://example.com?x=1").unwrap().path, "/?x=1");
        assert_eq!(parse_url("https://example.com").unwrap().path, "/");
        for bad in [
            "http://example.com",
            "https://",
            "https://u:p@h/",
            "https://h:99999/",
            "https://h/a b",
            "x",
        ] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
    }
}
