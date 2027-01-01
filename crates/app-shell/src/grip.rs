//! Where the main window is taken hold of to change its size. The page draws the window itself: a rounded card with a
//! see-through margin around it for its shadow. Tauri's own strip for this is as wide as an ordinary window's border
//! (4 px) and lies at the very outside of that margin: 6 px away from the edge one sees, with nothing in between. So the
//! strip is made as wide as the margin and a little of the card, and the corners reach in along their rounding.
//!
//! Tauri's strip is a window of its own over the page with a hole in it; this changes the hole and what a point on the
//! strip means. Where the card has no margin (the window fills the screen or its height), Tauri's strip is right as it is.

use tauri::{Runtime, WebviewWindow};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreatePolygonRgn, CreateRectRgn, DeleteObject, GetMonitorInfoW, HGDIOBJ, HRGN, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, RGN_DIFF, RGN_OR, SetWindowRgn, WINDING,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GWL_STYLE, GetClientRect, GetParent, GetWindowLongPtrW, GetWindowRect, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HTTRANSPARENT, IsZoomed, PostMessageW, WM_NCDESTROY,
    WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_SIZE, WS_SIZEBOX,
};
use windows::core::w;

/// Ours among the window's subclasses.
const ID: usize = 0x4c77;

/// The margin around the card (`--win-margin` in base.css).
const MARGIN: f64 = 10.0;
/// What the strip takes of the card itself: no more than a scroll bar leaves free at its side.
const INSIDE: f64 = 2.0;
/// A corner reaches this far along both edges ...
const CORNER: f64 = 28.0;
/// ... and across its rounding, up to the line between two points this far from it.
const ACROSS: f64 = 36.0;

/// The strip of a window of this size, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Strip {
    w: i32,
    h: i32,
    band: i32,
    corner: i32,
    across: i32,
}

impl Strip {
    fn new(w: i32, h: i32, scale: f64) -> Strip {
        let px = |v: f64| (v * scale).round() as i32;
        Strip { w, h, band: px(MARGIN + INSIDE), corner: px(CORNER), across: px(ACROSS) }
    }

    /// What a point means (HT...), none: it belongs to the page.
    fn at(&self, x: i32, y: i32) -> Option<u32> {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return None;
        }
        let (left, top) = (x * 2 < self.w, y * 2 < self.h);
        let (dx, dy) = (if left { x } else { self.w - 1 - x }, if top { y } else { self.h - 1 - y });
        if dx + dy < self.across || (dx.min(dy) < self.band && dx.max(dy) < self.corner) {
            return Some(match (left, top) {
                (true, true) => HTTOPLEFT,
                (false, true) => HTTOPRIGHT,
                (true, false) => HTBOTTOMLEFT,
                (false, false) => HTBOTTOMRIGHT,
            });
        }
        if dx < self.band {
            Some(if left { HTLEFT } else { HTRIGHT })
        } else if dy < self.band {
            Some(if top { HTTOP } else { HTBOTTOM })
        } else {
            None
        }
    }

    /// The strip as a region: the frame and the four corners. The caller's to give to a window or to delete.
    fn region(&self) -> HRGN {
        let Strip { w, h, band: b, across: a, .. } = *self;
        // SAFETY: regions made here; all but the one returned are deleted here.
        unsafe {
            let all = CreateRectRgn(0, 0, w, h);
            let add = |r: HRGN, how| {
                _ = CombineRgn(Some(all), Some(all), Some(r), how);
                _ = DeleteObject(HGDIOBJ::from(r));
            };
            add(CreateRectRgn(b, b, w - b, h - b), RGN_DIFF);
            for (x, y, sx, sy) in [(0, 0, 1, 1), (w, 0, -1, 1), (0, h, 1, -1), (w, h, -1, -1)] {
                let p = [POINT { x, y }, POINT { x: x + sx * a, y }, POINT { x, y: y + sy * a }];
                add(CreatePolygonRgn(&p, WINDING), RGN_OR);
            }
            all
        }
    }
}

/// The strip this window should have now; none: Tauri's own (no margin around the card, or not to be resized).
fn strip(w: HWND) -> Option<Strip> {
    // SAFETY: questions about a window; for one that is gone they fail.
    unsafe {
        if (GetWindowLongPtrW(w, GWL_STYLE) as u32 & WS_SIZEBOX.0) == 0 || IsZoomed(w).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        GetClientRect(w, &raw mut r).ok()?;
        let scale = f64::from(GetDpiForWindow(w).max(96)) / 96.0;
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // as tall as the screen: the card fills the window (the page's own rule, routes/+page.svelte)
        if GetMonitorInfoW(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), &raw mut m).as_bool() && f64::from(r.bottom) >= f64::from(m.rcWork.bottom - m.rcWork.top) - 2.0 * scale {
            return None;
        }
        (r.right > 0 && r.bottom > 0).then(|| Strip::new(r.right, r.bottom, scale))
    }
}

/// On the main window: after Tauri cut its strip for a new size, ours is cut. `child`: the strip's window.
unsafe extern "system" fn on_window(w: HWND, m: u32, a: WPARAM, b: LPARAM, _: usize, child: usize) -> LRESULT {
    // SAFETY: called by Windows for the window this was put on; it goes with the window.
    unsafe {
        if m == WM_NCDESTROY {
            _ = RemoveWindowSubclass(w, Some(on_window), ID);
        }
        let r = DefSubclassProc(w, m, a, b);
        if m == WM_SIZE {
            cut(w, HWND(child as _));
        }
        r
    }
}

fn cut(w: HWND, child: HWND) {
    if let Some(s) = strip(w) {
        let r = s.region();
        // SAFETY: the region is Windows' from here on, unless it refuses it.
        unsafe {
            if SetWindowRgn(child, Some(r), false) == 0 {
                _ = DeleteObject(HGDIOBJ::from(r));
            }
        }
    }
}

/// On the strip: what the point under the mouse means, and a press there.
unsafe extern "system" fn on_strip(c: HWND, m: u32, a: WPARAM, b: LPARAM, _: usize, _: usize) -> LRESULT {
    // SAFETY: as above.
    unsafe {
        if m == WM_NCDESTROY {
            _ = RemoveWindowSubclass(c, Some(on_strip), ID);
        }
        if (m == WM_NCHITTEST || m == WM_NCLBUTTONDOWN)
            && let Ok(w) = GetParent(c)
            && let Some(s) = strip(w)
        {
            let mut r = RECT::default();
            _ = GetWindowRect(c, &raw mut r);
            let (x, y) = (i32::from(b.0 as i16), i32::from((b.0 >> 16) as i16));
            let hit = s.at(x - r.left, y - r.top);
            if m == WM_NCHITTEST {
                return LRESULT(hit.map_or(HTTRANSPARENT as isize, |h| h as isize));
            }
            if let Some(h) = hit {
                _ = PostMessageW(Some(w), WM_NCLBUTTONDOWN, WPARAM(h as usize), b);
            }
            return LRESULT(0);
        }
        DefSubclassProc(c, m, a, b)
    }
}

/// Puts ours over Tauri's. On the window's own thread. (Without Tauri's strip, e.g. in a later version of it, nothing
/// happens and the window keeps what it has.)
pub fn keep(h: isize) {
    let w = HWND(h as _);
    // SAFETY: functions that live as long as the program.
    unsafe {
        let Ok(child) = FindWindowExW(Some(w), None, w!("TAURI_DRAG_RESIZE_BORDERS"), None) else { return };
        if SetWindowSubclass(child, Some(on_strip), ID, 0).as_bool() && SetWindowSubclass(w, Some(on_window), ID, child.0 as usize).as_bool() {
            cut(w, child);
        }
    }
}

/// The same for a window of Tauri's, from any thread.
pub fn keep_window<R: Runtime>(w: &WebviewWindow<R>) {
    let Ok(h) = w.hwnd().map(|h| h.0 as isize) else { return };
    _ = w.run_on_main_thread(move || keep(h));
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{GetWindowRgn, PtInRegion};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WNDCLASSW, WS_CHILD, WS_POPUP,
    };

    #[test]
    fn the_strip_covers_the_margin_and_the_edge_one_sees() {
        let s = Strip::new(800, 600, 1.0);
        // from the very outside to just inside the card's edge (10 px in)
        for d in [0, 4, 9, 10, 11] {
            assert_eq!(s.at(d, 300), Some(HTLEFT), "{d}");
            assert_eq!(s.at(799 - d, 300), Some(HTRIGHT), "{d}");
            assert_eq!(s.at(400, d), Some(HTTOP), "{d}");
            assert_eq!(s.at(400, 599 - d), Some(HTBOTTOM), "{d}");
        }
        assert_eq!((s.at(12, 300), s.at(787, 300), s.at(400, 12), s.at(400, 587)), (None, None, None, None));
        // the corners: along the edges, and on the rounding (14 px: it passes about 14,14 from the window's corner)
        assert_eq!((s.at(27, 5), s.at(5, 27), s.at(28 + 8, 5)), (Some(HTTOPLEFT), Some(HTTOPLEFT), Some(HTTOP)));
        for (x, y, h) in [(15, 15, HTTOPLEFT), (784, 15, HTTOPRIGHT), (15, 584, HTBOTTOMLEFT), (784, 584, HTBOTTOMRIGHT)] {
            assert_eq!(s.at(x, y), Some(h));
        }
        // the title bar's last button begins 22 px from the corner: it stays the page's
        assert_eq!(s.at(799 - 22, 22), None);
        assert_eq!((s.at(-1, 5), s.at(800, 5), s.at(5, 600)), (None, None, None));
        // twice as large on a screen at 200 %
        let s = Strip::new(1600, 1200, 2.0);
        assert_eq!((s.at(23, 600), s.at(24, 600)), (Some(HTLEFT), None));
    }

    /// On windows of its own that nobody sees: the strip's region is exactly what `at` says, after every new size too.
    #[test]
    fn the_region_is_the_strip() {
        unsafe extern "system" fn plain(w: HWND, m: u32, a: WPARAM, b: LPARAM) -> LRESULT {
            // SAFETY: what Windows does by itself.
            unsafe { DefWindowProcW(w, m, a, b) }
        }
        // SAFETY: windows made, asked and destroyed here, on this thread.
        unsafe {
            let me = GetModuleHandleW(None).unwrap();
            for class in [w!("GripTestWindow"), w!("TAURI_DRAG_RESIZE_BORDERS")] {
                RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: me.into(), lpszClassName: class, ..Default::default() });
            }
            let w = CreateWindowExW(WINDOW_EX_STYLE(0), w!("GripTestWindow"), None, WS_POPUP | WS_SIZEBOX, 50, 50, 500, 400, None, None, Some(me.into()), None).unwrap();
            let c = CreateWindowExW(WINDOW_EX_STYLE(0), w!("TAURI_DRAG_RESIZE_BORDERS"), None, WS_CHILD, 0, 0, 500, 400, Some(w), None, Some(me.into()), None).unwrap();
            keep(w.0 as isize);
            for (ww, hh) in [(500, 400), (640, 333), (420, 500)] {
                SetWindowPos(w, None, 0, 0, ww, hh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
                SetWindowPos(c, None, 0, 0, ww, hh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
                let s = strip(w).expect("a window of its own size");
                let r = CreateRectRgn(0, 0, 0, 0);
                GetWindowRgn(c, r);
                let mut off = 0;
                for y in 0..s.h {
                    for x in 0..s.w {
                        // (a slanted edge may differ by the pixel on the line)
                        if PtInRegion(r, x, y).as_bool() != s.at(x, y).is_some() {
                            off += 1;
                        }
                    }
                }
                assert!(off <= 4 * 2 * s.across, "{off} points at {ww}x{hh}");
                _ = DeleteObject(HGDIOBJ::from(r));
                // the strip's window says the same as the points, in the screen's coordinates
                let mut o = RECT::default();
                GetWindowRect(c, &raw mut o).unwrap();
                let pack = |x: i32, y: i32| LPARAM((((o.top + y) as u32) << 16 | (o.left + x) as u32 & 0xFFFF) as isize);
                assert_eq!(SendMessageW(c, WM_NCHITTEST, None, Some(pack(s.w - 11, s.h / 2))).0, HTRIGHT as isize);
                assert_eq!(SendMessageW(c, WM_NCHITTEST, None, Some(pack(s.w / 2, s.h / 2))).0, HTTRANSPARENT as isize);
                // a press goes on to the window itself, once
                _ = SendMessageW(c, WM_NCLBUTTONDOWN, None, Some(pack(s.w - 3, s.h - 3)));
                let mut m = MSG::default();
                assert!(PeekMessageW(&raw mut m, Some(w), WM_NCLBUTTONDOWN, WM_NCLBUTTONDOWN, PM_REMOVE).as_bool());
                assert_eq!((m.wParam.0, m.lParam), (HTBOTTOMRIGHT as usize, pack(s.w - 3, s.h - 3)));
                assert!(!PeekMessageW(&raw mut m, Some(w), WM_NCLBUTTONDOWN, WM_NCLBUTTONDOWN, PM_REMOVE).as_bool());
            }
            // as tall as the screen: the card fills the window, Tauri's own strip it is
            SetWindowPos(w, None, 0, 0, 500, 20_000, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
            assert_eq!(strip(w), None);
            DestroyWindow(w).unwrap();
        }
    }
}
