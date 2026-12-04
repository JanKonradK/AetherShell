//! `--video <file>` role entry point (W1B).
//!
//! Aether Video runs one process per window: `AppRole::Video.host_class()` is `None`, so there is
//! no single-instance forwarding. The top-level window class is [`HOST_CLASS`], which the shell's
//! `app::ROLE_HOST_CLASSES` uses to post `aether_ui::role_host::config_changed_msg()`.
//!
//! Contract kept by W1B: invalid arguments (missing, relative or non-existent path) return `2`
//! before any side effect (no window, no COM, no Media Foundation).

/// Window class of every Aether Video top-level window.
pub const HOST_CLASS: &str = "AetherVideoHost";

/// Runs the `--video` role and returns the process exit code (W0 stub: always `2`).
pub fn run_role(args: &[String]) -> i32 {
    let _ = args;
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stub_rejects_every_request_without_side_effects() {
        let args = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert_eq!(run_role(&args(&["exe", "--video"])), 2);
        assert_eq!(run_role(&args(&["exe", "--video", r"C:\aether-missing\a.mp4"])), 2);
        assert_eq!(HOST_CLASS, "AetherVideoHost");
        assert_eq!(aether_types::AppRole::Video.host_class(), None, "one process per window");
    }
}
