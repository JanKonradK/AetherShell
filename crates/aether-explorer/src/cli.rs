//! `--files [path] [--select <file>]` parsing and the single-host forwarding payload.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What a launch asks the host to open.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub select: Option<PathBuf>,
}

impl Request {
    /// Parses `args` (`argv[0]`, `--files`, then the role arguments). Relative paths resolve
    /// against the current directory; unknown flags are ignored.
    pub fn from_args(args: &[String]) -> Self {
        let mut req = Request::default();
        let mut it = args.iter().skip(1).skip_while(|a| a.as_str() != "--files").skip(1);
        while let Some(a) = it.next() {
            match a.as_str() {
                "--select" => req.select = it.next().map(|p| absolute(Path::new(p))),
                s if s.starts_with("--") => {}
                s if req.path.is_none() && !s.trim().is_empty() => req.path = Some(absolute(Path::new(s.trim_matches('"')))),
                _ => {}
            }
        }
        req
    }

    /// `WM_COPYDATA` payload: JSON.
    pub fn to_payload(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Receiver side: JSON, or a bare path string. Only absolute paths are kept.
    pub fn from_payload(s: &str) -> Option<Self> {
        let mut req = match serde_json::from_str::<Request>(s) {
            Ok(r) => r,
            Err(_) => {
                let t = s.trim().trim_matches('"');
                if t.is_empty() {
                    return None;
                }
                Request { path: Some(PathBuf::from(t)), select: None }
            }
        };
        req.path = req.path.filter(|p| p.is_absolute());
        req.select = req.select.filter(|p| p.is_absolute());
        Some(req)
    }
}

fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(p)).unwrap_or_else(|_| p.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_path_and_select() {
        let r = Request::from_args(&args(&["exe", "--files", r"C:\Data", "--select", r"C:\Data\a.txt"]));
        assert_eq!(r.path, Some(PathBuf::from(r"C:\Data")));
        assert_eq!(r.select, Some(PathBuf::from(r"C:\Data\a.txt")));
        assert_eq!(Request::from_args(&args(&["exe", "--files"])), Request::default());
        let rel = Request::from_args(&args(&["exe", "--files", "sub"]));
        assert!(rel.path.unwrap().is_absolute());
        let only = Request::from_args(&args(&["exe", "--files", "--select", r"D:\x.png"]));
        assert_eq!((only.path, only.select), (None, Some(PathBuf::from(r"D:\x.png"))));
    }

    #[test]
    fn payload_round_trip_and_plain_path() {
        let r = Request { path: Some(PathBuf::from(r"C:\A B")), select: Some(PathBuf::from(r"C:\A B\c.txt")) };
        assert_eq!(Request::from_payload(&r.to_payload()), Some(r));
        assert_eq!(Request::from_payload(r"C:\Plain"), Some(Request { path: Some(PathBuf::from(r"C:\Plain")), select: None }));
        assert_eq!(Request::from_payload(r#"{"path":"relative"}"#), Some(Request::default()), "relative paths are dropped");
        assert_eq!(Request::from_payload("  "), None);
        assert_eq!(Request::from_payload("{}"), Some(Request::default()));
    }
}
