//! Blocking HTTP(S) GET via WinHTTP for ICS feeds.

use std::ffi::c_void;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

/// Hard cap on downloaded feed size.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Rewrite `webcal://` / `webcals://` to `https://`.
pub fn normalize_url(url: &str) -> String {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["webcals://", "webcal://"] {
        if lower.starts_with(prefix) {
            return format!("https://{}", &trimmed[prefix.len()..]);
        }
    }
    trimmed.to_string()
}

/// Whether `source` looks like a remote feed URL.
pub fn is_remote(source: &str) -> bool {
    let lower = source.trim().to_ascii_lowercase();
    ["http://", "https://", "webcal://", "webcals://"].iter().any(|p| lower.starts_with(p))
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let lower = url.to_ascii_lowercase();
    let (https, rest) = if lower.starts_with("https://") {
        (true, &url[8..])
    } else if lower.starts_with("http://") {
        (false, &url[7..])
    } else {
        return Err("unsupported URL scheme".into());
    };
    let rest = rest.split('#').next().unwrap_or_default();
    let split = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(split);
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let path = match path {
        "" => "/".to_string(),
        p if p.starts_with('?') => format!("/{p}"),
        p => p.to_string(),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !authority.ends_with(']') => {
            (h.to_string(), p.parse::<u16>().map_err(|_| "invalid port".to_string())?)
        }
        _ => (authority.to_string(), if https { 443 } else { 80 }),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']').to_string();
    if host.is_empty() {
        return Err("missing host".into());
    }
    Ok(ParsedUrl { https, host, port, path })
}

struct Handle(*mut c_void);

impl Handle {
    fn checked(ptr: *mut c_void, what: &str) -> Result<Self, String> {
        if ptr.is_null() {
            Err(format!("{what} failed: {}", windows::core::Error::from_win32().message()))
        } else {
            Ok(Self(ptr))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: handle was returned by WinHTTP and is closed exactly once.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Download `url` (http/https/webcal) and return the body as UTF-8 text.
///
/// Error messages never include the URL, since private ICS links embed secrets.
pub fn http_get(url: &str) -> Result<String, String> {
    let url = normalize_url(url);
    let parsed = parse_url(&url)?;
    let agent = HSTRING::from("AetherShell-Schedule/0.1");
    let host = HSTRING::from(parsed.host.as_str());
    let path = HSTRING::from(parsed.path.as_str());
    let verb = HSTRING::from("GET");
    let headers: Vec<u16> = "Accept: text/calendar, text/plain;q=0.9, */*;q=0.5\r\n".encode_utf16().collect();

    // SAFETY: all pointers passed to WinHTTP outlive the calls; handles are RAII-closed.
    unsafe {
        let mut raw = WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if raw.is_null() {
            raw = WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        }
        let session = Handle::checked(raw, "WinHttpOpen")?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000).map_err(|e| e.message())?;
        let connect = Handle::checked(WinHttpConnect(session.0, &host, parsed.port, 0), "WinHttpConnect")?;
        let flags = if parsed.https { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = Handle::checked(
            WinHttpOpenRequest(connect.0, &verb, &path, PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags),
            "WinHttpOpenRequest",
        )?;
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)
            .map_err(|e| format!("request failed: {}", e.message()))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("no response: {}", e.message()))?;

        let mut status: u32 = 0;
        let mut len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("status query failed: {}", e.message()))?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }

        let mut body: Vec<u8> = Vec::new();
        loop {
            let mut available: u32 = 0;
            WinHttpQueryDataAvailable(request.0, &mut available).map_err(|e| format!("read failed: {}", e.message()))?;
            if available == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + available as usize, 0);
            let mut read: u32 = 0;
            WinHttpReadData(request.0, body[start..].as_mut_ptr() as *mut c_void, available, &mut read)
                .map_err(|e| format!("read failed: {}", e.message()))?;
            body.truncate(start + read as usize);
            if read == 0 {
                break;
            }
            if body.len() > MAX_BODY_BYTES {
                return Err("feed too large".into());
            }
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        if !text.contains("BEGIN:VCALENDAR") {
            return Err("response is not an iCalendar feed".into());
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_handling() {
        assert_eq!(normalize_url("webcal://example.com/a.ics"), "https://example.com/a.ics");
        assert!(is_remote("WEBCAL://x") && is_remote("https://x") && !is_remote(r"C:\cal.ics"));
        let p = parse_url("https://calendar.proton.me/api/calendar/v1/url/abc/calendar.ics?CacheKey=z#frag").unwrap();
        assert_eq!(
            p,
            ParsedUrl {
                https: true,
                host: "calendar.proton.me".into(),
                port: 443,
                path: "/api/calendar/v1/url/abc/calendar.ics?CacheKey=z".into()
            }
        );
        let p = parse_url("http://localhost:8080?x=1").unwrap();
        assert_eq!((p.host.as_str(), p.port, p.path.as_str(), p.https), ("localhost", 8080, "/?x=1", false));
        let p = parse_url("http://[::1]/a").unwrap();
        assert_eq!((p.host.as_str(), p.port), ("::1", 80));
        assert!(parse_url("ftp://x").is_err());
    }
}
