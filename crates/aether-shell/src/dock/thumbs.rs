//! Live window previews in the Dock's popover. DWM draws them itself, on top of the popover's own
//! pixels: nothing is captured or copied, and a preview costs nothing once it is registered.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties, DWM_THUMBNAIL_PROPERTIES,
    DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE,
};

struct Thumb {
    window: isize,
    id: isize,
    /// Where the picture is, in client pixels of the popover.
    at: RECT,
}

/// The previews of one popover window.
#[derive(Default)]
pub struct Thumbs {
    live: Vec<Thumb>,
}

/// `src` fitted into `cell`: centred and never enlarged.
pub fn fit((w, h): (i32, i32), cell: RECT) -> RECT {
    let (cw, ch) = (cell.right - cell.left, cell.bottom - cell.top);
    if w <= 0 || h <= 0 || cw <= 0 || ch <= 0 {
        return cell;
    }
    let k = (cw as f32 / w as f32).min(ch as f32 / h as f32).min(1.0);
    let (fw, fh) = (((w as f32 * k).round() as i32).clamp(1, cw), ((h as f32 * k).round() as i32).clamp(1, ch));
    let x = cell.left + (cw - fw) / 2;
    let y = cell.top + (ch - fh) / 2;
    RECT { left: x, top: y, right: x + fw, bottom: y + fh }
}

impl Thumbs {
    /// Makes the previews match `want` (`window`, cell in client pixels of `owner`).
    pub fn sync(&mut self, owner: HWND, want: &[(isize, RECT)]) {
        self.live.retain(|t| {
            let keep = want.iter().any(|(w, _)| *w == t.window);
            if !keep {
                unregister(t.id);
            }
            keep
        });
        for &(window, cell) in want {
            // SAFETY: DWM validates both handles; every registration is undone by `unregister`.
            unsafe {
                let known = self.live.iter().position(|t| t.window == window);
                let id = match known {
                    Some(i) => self.live[i].id,
                    None => match DwmRegisterThumbnail(owner, HWND(window as *mut _)) {
                        Ok(id) => id,
                        Err(_) => continue,
                    },
                };
                let src = DwmQueryThumbnailSourceSize(id).map(|s| (s.cx, s.cy)).unwrap_or_default();
                let at = fit(src, cell);
                if known.is_some_and(|i| self.live[i].at == at) {
                    continue;
                }
                let props = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                    rcDestination: at,
                    opacity: 255,
                    fVisible: true.into(),
                    ..Default::default()
                };
                let shown = src.0 > 0 && src.1 > 0 && DwmUpdateThumbnailProperties(id, &props).is_ok();
                match (known, shown) {
                    (Some(i), true) => self.live[i].at = at,
                    (None, true) => self.live.push(Thumb { window, id, at }),
                    (Some(i), false) => {
                        self.live.remove(i);
                        unregister(id);
                    }
                    (None, false) => unregister(id),
                }
            }
        }
    }

    /// Where `window`'s live picture is; `None` when DWM has none.
    pub fn at(&self, window: isize) -> Option<RECT> {
        self.live.iter().find(|t| t.window == window).map(|t| t.at)
    }

    pub fn clear(&mut self) {
        self.live.drain(..).for_each(|t| unregister(t.id));
    }
}

impl Drop for Thumbs {
    fn drop(&mut self) {
        self.clear();
    }
}

fn unregister(id: isize) {
    // SAFETY: balances DwmRegisterThumbnail; an already dead id only fails.
    unsafe {
        let _ = DwmUnregisterThumbnail(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_keep_their_shape_and_are_never_enlarged() {
        let cell = RECT { left: 10, top: 20, right: 226, bottom: 142 };
        for (src, size) in [((1920, 1080), (216, 122)), ((500, 1000), (61, 122)), ((3000, 300), (216, 22)), ((100, 60), (100, 60)), ((9000, 1), (216, 1))] {
            let r = fit(src, cell);
            assert_eq!((r.right - r.left, r.bottom - r.top), size, "{src:?}");
            assert!(r.left >= cell.left && r.right <= cell.right && r.top >= cell.top && r.bottom <= cell.bottom);
            assert!((r.left - cell.left - (cell.right - r.right)).abs() <= 1, "{src:?}: centred");
        }
        assert_eq!(fit((0, 0), cell), cell);
    }

    #[test]
    fn a_dead_window_has_no_preview() {
        let mut t = Thumbs::default();
        t.sync(HWND::default(), &[(1, RECT { left: 0, top: 0, right: 10, bottom: 10 })]);
        assert!(t.at(1).is_none());
        t.clear();
    }
}
