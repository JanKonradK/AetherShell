//! Hand-off of files to LocalSend.

use std::collections::HashSet;
use std::path::Path;

/// Command-line arguments that make LocalSend preselect `paths` for sending.
///
/// Arguments are unquoted, for `Command::args`. Blank and duplicate paths are dropped, and relative
/// paths become absolute so a name like `--hidden` is never parsed as an option.
pub fn localsend_share_args(paths: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    paths
        .iter()
        .filter(|p| !p.trim().is_empty())
        .filter_map(|p| {
            let path = Path::new(p);
            if path.is_absolute() {
                return Some(p.clone());
            }
            std::path::absolute(path).ok().map(|a| a.to_string_lossy().into_owned())
        })
        .filter(|p| seen.insert(p.replace('/', "\\").to_lowercase()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::localsend_share_args;

    fn args(paths: &[&str]) -> Vec<String> {
        localsend_share_args(&paths.iter().map(|p| p.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn keeps_absolute_paths_in_order_unquoted() {
        assert_eq!(args(&[r"C:\a b\x.png", r"\\nas\share\y.mp4"]), [r"C:\a b\x.png", r"\\nas\share\y.mp4"]);
        assert!(args(&[]).is_empty());
    }

    #[test]
    fn drops_blank_and_duplicate_paths() {
        assert_eq!(args(&["", "  ", r"C:\A.png", r"c:\a.PNG", "C:/A.png"]), [r"C:\A.png"]);
    }

    #[test]
    fn option_like_names_become_absolute_paths() {
        let out = args(&["--hidden"]);
        assert!(std::path::Path::new(&out[0]).is_absolute());
        assert!(out[0].ends_with(r"\--hidden"));
    }
}
