//! Activation shared by the Dock, previews and launcher. Never send input to a dialog.
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLOSED: &str = "That window closed. Choose another window.";
const BLOCKED: &str = "Windows couldn't switch to this window. Check Alt+Tab for a prompt.";

pub(super) fn can_minimize(root: HWND) -> bool {
    // SAFETY: query only. A disabled owner may be waiting for a modal prompt.
    unsafe { IsWindowEnabled(root).as_bool() && GetForegroundWindow() == root }
}

fn target(root: HWND) -> Result<HWND, &'static str> {
    // SAFETY: only follow Windows' own popup chain. Some apps keep hidden helpers alive.
    unsafe {
        if root.is_invalid() || !IsWindow(Some(root)).as_bool() || !IsWindowVisible(root).as_bool()
        {
            return Err(CLOSED);
        }
        let mut current = root;
        for _ in 0..8 {
            if IsWindowEnabled(current).as_bool() {
                return Ok(current);
            }
            let last = GetLastActivePopup(current);
            current = [
                last,
                GetWindow(current, GW_ENABLEDPOPUP).unwrap_or_default(),
            ]
            .into_iter()
            .find(|&h| !h.is_invalid() && h != current && IsWindowVisible(h).as_bool())
            .ok_or(BLOCKED)?;
        }
    }
    Err(BLOCKED)
}

pub(crate) fn activate(root: HWND) -> Result<(), &'static str> {
    let popup = target(root)?;
    // SAFETY: asynchronous restore avoids waiting for a hung process. Windows decides
    // foreground eligibility. No cross-process input attachment or blanket permission.
    unsafe {
        if IsIconic(root).as_bool() {
            let _ = ShowWindowAsync(root, SW_RESTORE);
        }
        if popup != root && IsIconic(popup).as_bool() {
            let _ = ShowWindowAsync(popup, SW_RESTORE);
        }
        if SetForegroundWindow(popup).as_bool() || GetForegroundWindow() == popup {
            return Ok(());
        }
    }
    Err(BLOCKED)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_owner_routes_to_visible_dialog_without_focusing_it() {
        use windows::core::w;
        // SAFETY: offscreen test-only windows, no messages sent to other processes.
        unsafe {
            let make = |owner, style| CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"), None, WS_POPUP | WS_VISIBLE | style, -31000,-31000,
                8,8,owner,None,None,None).unwrap();
            let root = make(None, WS_DISABLED);
            let orphan = target(root);
            let dialog = make(Some(root), WINDOW_STYLE(0));
            let result = target(root);
            let _ = DestroyWindow(dialog);
            let _ = DestroyWindow(root);
            assert_eq!(orphan,Err(BLOCKED));
            assert_eq!(result,Ok(dialog));
        }
    }

    #[test]
    fn closed_target_never_requests_focus() {
        assert_eq!(activate(HWND::default()), Err(CLOSED));
    }
}
