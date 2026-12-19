//! Full screen on Windows, in one step. winit takes the title bar off first and
//! resizes the window afterwards; in between Windows paints the frame unthemed (the
//! old Windows 7 look) and the new area black until the app draws a frame at the new
//! size. Here the style and size change together with painting held off.
//!
//! The window is also made one pixel taller than the monitor: graphics drivers treat
//! an OpenGL window that exactly covers it as exclusive full screen, and blank the
//! whole screen for a frame each time they switch in or out of that mode.

/// The main window, from `main`.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn set_hwnd(hwnd: *mut std::ffi::c_void) {
    #[cfg(windows)]
    imp::init(hwnd as usize);
}

/// Enter or leave full screen. False when this platform (or a missing window handle)
/// leaves it to winit.
pub fn set(on: bool) -> bool {
    #[cfg(windows)]
    return imp::set(on);
    #[cfg(not(windows))]
    {
        let _ = on;
        false
    }
}

/// The work area (the monitor less the taskbar) of the monitor the window is on, in
/// physical pixels. None where the app can't ask (not Windows, no window handle yet).
pub fn work_area() -> Option<egui::Rect> {
    #[cfg(windows)]
    return imp::work_area();
    #[cfg(not(windows))]
    None
}

/// The refresh rate (Hz) of the monitor the window is on. None where the app can't ask.
pub fn refresh_rate() -> Option<f64> {
    #[cfg(windows)]
    return imp::refresh_rate();
    #[cfg(not(windows))]
    None
}

/// Whether some of `rect` (physical pixels) is on a connected monitor. True where the
/// app can't ask.
pub fn on_a_monitor(rect: egui::Rect) -> bool {
    #[cfg(windows)]
    return imp::on_a_monitor(rect);
    #[cfg(not(windows))]
    {
        let _ = rect;
        true
    }
}

/// Round the window's corners (`radius` in physical pixels); None gives them back.
/// Used by the mini player's pill-shaped strip.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn set_rounded(radius: Option<f32>) {
    #[cfg(windows)]
    imp::rounded(radius);
}

/// Clip the window to a rounded region — `left, top, right, bottom` and corner
/// `diameter`, in pixels from the window's corner; None gives the whole window back.
/// The pill's window (and its card); nothing where windows have no such shape. While a
/// shape is on, the window's own frame, border and rounding are off; False when it
/// couldn't be applied yet (no window handle).
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn set_window_shape(shape: Option<(i32, i32, i32, i32, i32)>) -> bool {
    #[cfg(windows)]
    return imp::set_window_shape(shape);
    #[cfg(not(windows))]
    true
}

/// Hide the window from the screen without hiding it from Windows (no taskbar blink, no
/// lost focus), or show it again. Nothing where windows can't be cloaked.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn set_cloaked(on: bool) {
    #[cfg(windows)]
    imp::set_cloaked(on);
    #[cfg(not(windows))]
    let _ = on;
}

/// Whether the window still has the shape it was given. True where windows have none.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn window_shaped() -> bool {
    #[cfg(windows)]
    return imp::window_shaped();
    #[cfg(not(windows))]
    true
}

/// Move the window's corner to `x`, `y` (pixels) now, not after the frame the way
/// eframe does: with its shape set in the same frame, what's drawn moves with it.
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn move_window(x: i32, y: i32) -> bool {
    #[cfg(windows)]
    return imp::move_window(x, y);
    #[cfg(not(windows))]
    false
}

#[cfg(windows)]
mod imp {
    use std::sync::{Mutex, OnceLock};

    use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateRoundRectRgn, DEVMODEW, DeleteObject, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MonitorFromRect,
        MonitorFromWindow, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow, SetWindowRgn,
    };
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetWindowLongW, GetWindowPlacement, IsZoomed, SW_RESTORE, ShowWindow, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOCOPYBITS,
        SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowLongW, SetWindowPlacement, SetWindowPos, WINDOWPLACEMENT, WM_SETREDRAW, WS_CAPTION, WS_EX_CLIENTEDGE,
        WS_EX_DLGMODALFRAME, WS_EX_STATICEDGE, WS_EX_WINDOWEDGE, WS_MAXIMIZE, WS_THICKFRAME,
    };

    static WINDOW: OnceLock<usize> = OnceLock::new();

    /// The window's style and placement from before full screen.
    struct Saved {
        style: i32,
        ex_style: i32,
        placement: WINDOWPLACEMENT,
    }

    // SAFETY: plain data; only touched on the UI thread, under the mutex.
    unsafe impl Send for Saved {}

    static SAVED: Mutex<Option<Saved>> = Mutex::new(None);

    /// The window keeps winit's class without a background brush. With one, Windows
    /// erased the whole window to it at every repaint, over the OpenGL frame the app had
    /// just shown and until the next: it flashed while resized (#100). Vulkan's frames
    /// don't go through that window surface, so they never did.
    pub fn init(hwnd: usize) {
        let _ = WINDOW.set(hwnd);
    }

    pub fn set_window_shape(shape: Option<(i32, i32, i32, i32, i32)>) -> bool {
        let Some(&h) = WINDOW.get() else { return false };
        let hwnd = HWND(h as *mut _);
        if apply_region(hwnd, shape) {
            // The strip's cached region no longer describes the window.
            *ROUNDED.lock().unwrap() = None;
            // The pill's window is wider than the pill at rest and the rest clipped away,
            // but Windows still drew its frame, border and shadow there, as a faint grey
            // box: off for as long as there is a shape.
            set_frame_style(hwnd, shape.is_some());
            true
        } else {
            false
        }
    }

    /// The window's own frame border, shadow and rounding, switched off while a shape
    /// clips the window. The border color and corners are Windows 11's: older Windows
    /// says no, which is fine.
    fn set_frame_style(hwnd: HWND, shaped: bool) {
        use windows::Win32::Graphics::Dwm::{
            DWM_WINDOW_CORNER_PREFERENCE, DWMNCRENDERINGPOLICY, DWMNCRP_DISABLED, DWMNCRP_USEWINDOWSTYLE, DWMWA_BORDER_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY,
            DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
        };
        let (policy, border, corners): (DWMNCRENDERINGPOLICY, u32, DWM_WINDOW_CORNER_PREFERENCE) = if shaped {
            (DWMNCRP_DISABLED, DWMWA_COLOR_NONE, DWMWCP_DONOTROUND)
        } else {
            (DWMNCRP_USEWINDOWSTYLE, DWMWA_COLOR_DEFAULT, DWMWCP_DEFAULT)
        };
        // SAFETY: the app's own window; the values are ours.
        unsafe {
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_NCRENDERING_POLICY, &policy as *const _ as *const _, size_of_val(&policy) as u32);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border as *const _ as *const _, size_of_val(&border) as u32);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corners as *const _ as *const _, size_of_val(&corners) as u32);
        }
    }

    pub fn set_cloaked(on: bool) {
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
        let Some(&h) = WINDOW.get() else { return };
        let v = i32::from(on);
        // SAFETY: the app's own window; `v` is ours.
        unsafe {
            let _ = DwmSetWindowAttribute(HWND(h as *mut _), DWMWA_CLOAK, &v as *const _ as *const _, size_of_val(&v) as u32);
        }
    }

    pub fn window_shaped() -> bool {
        use windows::Win32::Graphics::Gdi::GetWindowRgnBox;
        let Some(&h) = WINDOW.get() else { return true };
        let mut r = RECT::default();
        // SAFETY: the app's own window; `r` is ours. Zero is an error: no region.
        unsafe { GetWindowRgnBox(HWND(h as *mut _), &mut r) }.0 != 0
    }

    fn apply_region(hwnd: HWND, shape: Option<(i32, i32, i32, i32, i32)>) -> bool {
        // SAFETY: the app's own window. Windows takes ownership only on success.
        unsafe {
            let region = if let Some((left, top, right, bottom, d)) = shape {
                let region = CreateRoundRectRgn(left, top, right + 1, bottom + 1, d, d);
                if region.is_invalid() {
                    return false;
                }
                Some(region)
            } else {
                None
            };
            if SetWindowRgn(hwnd, region, true) != 0 {
                return true;
            }
            if let Some(region) = region {
                let _ = DeleteObject(region.into());
            }
            false
        }
    }

    pub fn move_window(x: i32, y: i32) -> bool {
        let Some(&h) = WINDOW.get() else { return false };
        // SAFETY: the app's own window.
        unsafe { SetWindowPos(HWND(h as *mut _), None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) }.is_ok()
    }

    pub fn work_area() -> Option<egui::Rect> {
        let &h = WINDOW.get()?;
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: the app's own window; `info` is ours and sized.
        unsafe { GetMonitorInfoW(MonitorFromWindow(HWND(h as *mut _), MONITOR_DEFAULTTONEAREST), &mut info) }.as_bool().then(|| {
            let r = info.rcWork;
            egui::Rect::from_min_max(egui::pos2(r.left as f32, r.top as f32), egui::pos2(r.right as f32, r.bottom as f32))
        })
    }

    pub fn refresh_rate() -> Option<f64> {
        let &h = WINDOW.get()?;
        let mut info = MONITORINFOEXW { monitorInfo: MONITORINFO { cbSize: size_of::<MONITORINFOEXW>() as u32, ..Default::default() }, ..Default::default() };
        let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        // SAFETY: the app's own window; `info` and `mode` are ours and sized, and
        // `szDevice` is a NUL-terminated name.
        unsafe {
            GetMonitorInfoW(MonitorFromWindow(HWND(h as *mut _), MONITOR_DEFAULTTONEAREST), (&raw mut info).cast()).ok().ok()?;
            EnumDisplaySettingsW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode).ok().ok()?;
        }
        // 0 and 1 mean the hardware's default rate, which says nothing.
        (mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency as f64)
    }

    pub fn on_a_monitor(rect: egui::Rect) -> bool {
        let r = RECT { left: rect.left() as i32, top: rect.top() as i32, right: rect.right() as i32, bottom: rect.bottom() as i32 };
        // SAFETY: plain query.
        !unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONULL) }.is_invalid()
    }

    /// The last region applied: inner size and radius, in pixels.
    static ROUNDED: Mutex<Option<(i32, i32, i32)>> = Mutex::new(None);

    pub fn rounded(radius: Option<f32>) {
        let Some(&h) = WINDOW.get() else { return };
        let hwnd = HWND(h as *mut _);
        let mut rc = RECT::default();
        // SAFETY: plain query of the app's own window.
        if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
            return;
        }
        let (w, ht) = (rc.right - rc.left, rc.bottom - rc.top);
        let r = radius.map_or(0, |r| r.round().max(0.0) as i32);
        let mut last = ROUNDED.lock().unwrap();
        if *last == Some((w, ht, r)) {
            return;
        }
        if apply_region(hwnd, (r != 0).then_some((0, 0, w, ht, r * 2))) {
            *last = Some((w, ht, r));
        }
    }

    pub fn set(on: bool) -> bool {
        let Some(&h) = WINDOW.get() else { return false };
        let hwnd = HWND(h as *mut _);
        let mut saved = SAVED.lock().unwrap();
        if on == saved.is_some() {
            return true;
        }
        // SAFETY: the app's own window, on its UI thread; every struct passed is ours.
        unsafe {
            SendMessageW(hwnd, WM_SETREDRAW, Some(WPARAM(0)), None);
            if on {
                let style = GetWindowLongW(hwnd, GWL_STYLE);
                let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
                let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                let _ = GetWindowPlacement(hwnd, &mut placement);
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
                let r = info.rcMonitor;
                // winit keeps a maximized window without the system frame (the app's own
                // title bar) to the work area, which would leave the taskbar's strip out:
                // restore it first. The saved placement maximizes it again on the way out.
                if IsZoomed(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                SetWindowLongW(hwnd, GWL_STYLE, style & !((WS_CAPTION | WS_THICKFRAME | WS_MAXIMIZE).0 as i32));
                let edges = WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE;
                SetWindowLongW(hwnd, GWL_EXSTYLE, ex_style & !(edges.0 as i32));
                // No copying the old picture to its old spot: the app draws a frame at
                // the new size.
                let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOCOPYBITS;
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top + 1, flags);
                *saved = Some(Saved { style, ex_style, placement });
            } else if let Some(s) = saved.take() {
                SetWindowLongW(hwnd, GWL_STYLE, s.style);
                SetWindowLongW(hwnd, GWL_EXSTYLE, s.ex_style);
                let _ = SetWindowPlacement(hwnd, &s.placement);
                let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
            }
            SendMessageW(hwnd, WM_SETREDRAW, Some(WPARAM(1)), Some(LPARAM(0)));
            let _ = RedrawWindow(Some(hwnd), None, None, RDW_ERASE | RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
        true
    }
}
