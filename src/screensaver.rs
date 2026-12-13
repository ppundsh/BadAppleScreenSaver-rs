use crate::audio::AudioPlayer;
use crate::blur::{blur_and_dim_bgra, capture_desktop_rect, solid_background};
use crate::config::{BackgroundMode, Config, OuterFillMode, ScaleMode};
use crate::desktop_env;
use crate::idle;
use crate::glass::{self, GlassField, GridSample};
use crate::wallpaper;
use crate::media::VideoDecoder;
use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, BOOL, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId};
use windows::Win32::UI::Input::{RegisterRawInputDevices, RAWINPUTDEVICE, RIDEV_INPUTSINK};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, EnumDisplayMonitors, GetDC, GetMonitorInfoW, MonitorFromPoint,
    ReleaseDC, SetDIBitsToDevice, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC,
    HMONITOR, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    LoadCursorW, PeekMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow, ShowCursor,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, IDC_ARROW, MSG, PM_REMOVE, WM_DESTROY, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_SYSKEYDOWN,
    PostMessageW, SC_MONITORPOWER, WM_ACTIVATEAPP, WM_INPUT, WM_SYSCOMMAND,
    CallNextHookEx, RegisterDeviceNotificationW, SetWindowsHookExW, UnhookWindowsHookEx,
    UnregisterDeviceNotification, DBT_DEVICEARRIVAL, DBT_DEVTYP_DEVICEINTERFACE, DBT_DEVTYP_VOLUME,
    DEVICE_NOTIFY_ALL_INTERFACE_CLASSES, DEVICE_NOTIFY_WINDOW_HANDLE, DEV_BROADCAST_DEVICEINTERFACE_W,
    DEV_BROADCAST_HDR, WH_KEYBOARD_LL, WM_DEVICECHANGE, GetWindow, GetWindowRect,
    GetWindowThreadProcessId, IsWindowVisible, SetWindowPos, GW_HWNDPREV, HWND_TOPMOST,
    GetWindowLongPtrW, GWL_EXSTYLE, HWND_NOTOPMOST, IsWindow,
    MSLLHOOKSTRUCT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, WH_MOUSE_LL,
    WNDCLASSW, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

#[derive(Clone, Copy)]
struct MonitorRect {
    x: i32,
    y: i32,
    w: usize,
    h: usize,
    is_primary: bool,
}

#[derive(Clone, Copy)]
struct BilinearSample {
    i0: usize,
    i1: usize,
    w0: u32,
    w1: u32,
}

struct ScreenSurface {
    hwnd: HWND,
    w: usize,
    h: usize,
    black_only: bool,
    bg_buf: Vec<u8>,
    frame_buf: Vec<u8>,
    dst_x: usize,
    dst_y: usize,
    dst_w: usize,
    dst_h: usize,
    x_map: Vec<BilinearSample>,
    y_map: Vec<BilinearSample>,
    smoothed_left_alpha: f32,
    smoothed_right_alpha: f32,
    /// Destination column/row → Liquid Glass grid lookups (empty when the effect is off).
    glass_x_map: Vec<GridSample>,
    glass_y_map: Vec<GridSample>,
}

/// Precomputes bilinear grid lookups for every visible destination column/row so the per-pixel
/// glass sample is continuous (no nearest-neighbour cell tiles).
fn build_glass_maps(
    x_map: &[BilinearSample],
    y_map: &[BilinearSample],
    src_w: usize,
    src_h: usize,
) -> (Vec<GridSample>, Vec<GridSample>) {
    let Some((gw, gh)) = glass::grid_dims(src_w, src_h) else {
        return (Vec::new(), Vec::new());
    };
    let pos = |s: &BilinearSample| s.i0 as f32 + s.w1 as f32 / 256.0;
    (
        glass::build_grid_map(x_map.iter().map(pos), src_w, gw),
        glass::build_grid_map(y_map.iter().map(pos), src_h, gh),
    )
}

thread_local! {
    static SHOULD_EXIT: RefCell<bool> = const { RefCell::new(false) };
    static IS_PREVIEW: RefCell<bool> = const { RefCell::new(false) };
    static START_TIME: RefCell<Option<Instant>> = const { RefCell::new(None) };
    static INIT_MOUSE: RefCell<Option<POINT>> = const { RefCell::new(None) };
    /// "Lock on exit" is armed: also exit (and lock) on focus loss.
    static LOCK_HARDENING: RefCell<bool> = const { RefCell::new(false) };
    /// Lock-on-exit mode: any (non-display) device arrival also locks.
    static LOCK_ON_ANY_DEVICE: RefCell<bool> = const { RefCell::new(true) };
}

fn startup_grace_passed(ms: u64) -> bool {
    START_TIME.with(|t| {
        t.borrow()
            .map(|s| s.elapsed() > Duration::from_millis(ms))
            .unwrap_or(false)
    })
}

/// Low-level keyboard hook, installed only in lock-on-exit mode. Every key is swallowed so it
/// never reaches another application (BadUSB "keyboards" type a whole command within
/// milliseconds, faster than LockWorkStation completes) and counts as activity -> exit + lock.
/// Ctrl+Alt+Del cannot be hooked; it is caught by the input-desktop check instead.
unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if startup_grace_passed(250) {
            request_exit();
        }
        return LRESULT(1);
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// Low-level mouse hook, lock-on-exit mode only. Every mouse event is swallowed, so a click can
/// never reach a window that managed to appear above the saver (a notification, a popup);
/// a real movement or any button / wheel counts as activity -> exit + lock.
unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if startup_grace_passed(300) {
            if wparam.0 as u32 == WM_MOUSEMOVE {
                let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
                let moved = INIT_MOUSE.with(|m| {
                    let mut m = m.borrow_mut();
                    match *m {
                        Some(o) => {
                            let (dx, dy) = ((info.pt.x - o.x) as i64, (info.pt.y - o.y) as i64);
                            dx * dx + dy * dy > 144
                        }
                        None => {
                            *m = Some(info.pt);
                            false
                        }
                    }
                });
                if moved {
                    request_exit();
                }
            } else {
                request_exit();
            }
        }
        return LRESULT(1);
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// Visible, uncloaked top-level windows of *other* processes that sit above one of our saver
/// windows in the Z order and overlap its monitor (notifications, popups that pushed
/// themselves topmost, ...).
unsafe fn foreign_windows_above(ours: &[(HWND, RECT)]) -> Vec<isize> {
    let me = GetCurrentProcessId();
    let mut found = Vec::new();
    for &(hwnd, mon) in ours {
        let mut cur = hwnd;
        let mut steps = 0;
        while let Ok(prev) = GetWindow(cur, GW_HWNDPREV) {
            if prev.0.is_null() || steps > 4096 {
                break;
            }
            steps += 1;
            cur = prev;
            if ours.iter().any(|(h, _)| *h == prev) || !IsWindowVisible(prev).as_bool() {
                continue;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(prev, Some(&mut pid));
            if pid == me {
                continue;
            }
            let mut cloaked = 0u32;
            if DwmGetWindowAttribute(
                prev,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut _,
                std::mem::size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0
            {
                continue;
            }
            let mut r = RECT::default();
            if GetWindowRect(prev, &mut r).is_err() {
                continue;
            }
            let overlap_w = r.right.min(mon.right) - r.left.max(mon.left);
            let overlap_h = r.bottom.min(mon.bottom) - r.top.max(mon.top);
            if overlap_w > 0 && overlap_h > 0 && !found.contains(&(prev.0 as isize)) {
                found.push(prev.0 as isize);
            }
        }
    }
    found
}

/// Put our windows back on top of every ordinary topmost window, without stealing focus.
unsafe fn reassert_topmost(ours: &[(HWND, RECT)]) {
    for &(hwnd, _) in ours {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

/// Push foreign "always on top" windows that rose above the saver back into the normal band
/// (no activation). Returns the ones changed so they can be restored afterwards.
/// Windows in system Z bands (notification toasts, Start, OSDs) and windows of elevated
/// processes (UIPI) cannot be changed; SetWindowPos simply fails for them.
unsafe fn demote_topmost(windows: &[isize], demoted: &mut Vec<isize>) {
    for &raw in windows {
        let h = HWND(raw as *mut _);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOPMOST.0 == 0 {
            continue;
        }
        if SetWindowPos(
            h,
            HWND_NOTOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )
        .is_ok()
            && !demoted.contains(&raw)
        {
            demoted.push(raw);
        }
    }
}

/// Give the demoted windows their "always on top" back once protection ends.
unsafe fn restore_topmost(demoted: &[isize]) {
    for &raw in demoted {
        let h = HWND(raw as *mut _);
        if IsWindow(h).as_bool() {
            let _ = SetWindowPos(
                h,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
    }
}

fn request_exit() {
    SHOULD_EXIT.with(|f| *f.borrow_mut() = true);
}

fn build_edge_lut() -> [u8; 256] {
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        // Expand TV-range Y (16..235) to full 0..255 and apply smooth anti-aliased S-curve
        let t = ((i as f32 - 26.0) / (224.0 - 26.0)).clamp(0.0, 1.0);
        let c = ((t - 0.5) * 1.35 + 0.5).clamp(0.0, 1.0);
        let smooth = c * c * (3.0 - 2.0 * c);
        *slot = (smooth * 255.0).round() as u8;
    }
    lut
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let preview = IS_PREVIEW.with(|p| *p.borrow());
    match msg {
        WM_DESTROY => {
            request_exit();
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &mut ps);
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
            if !preview =>
        {
            let ready = START_TIME.with(|t| {
                t.borrow()
                    .map(|s| s.elapsed() > Duration::from_millis(250))
                    .unwrap_or(false)
            });
            if ready {
                request_exit();
            }
            LRESULT(0)
        }
        WM_DEVICECHANGE
            if !preview
                && wparam.0 as u32 == DBT_DEVICEARRIVAL
                && lparam.0 != 0
                && LOCK_HARDENING.with(|f| *f.borrow()) =>
        {
            // A device was plugged in while protected: input devices always lock (BadUSB),
            // other devices lock when the option is on; display/audio re-enumeration is ignored.
            let hdr = &*(lparam.0 as *const DEV_BROADCAST_HDR);
            let kind = if hdr.dbch_devicetype == DBT_DEVTYP_DEVICEINTERFACE {
                let iface = &*(lparam.0 as *const DEV_BROADCAST_DEVICEINTERFACE_W);
                Some(idle::classify_interface(iface.dbcc_classguid.to_u128()))
            } else if hdr.dbch_devicetype == DBT_DEVTYP_VOLUME {
                Some(idle::DeviceKind::Other)
            } else {
                None
            };
            let any = LOCK_ON_ANY_DEVICE.with(|f| *f.borrow());
            if let Some(kind) = kind {
                if startup_grace_passed(1000) && idle::arrival_should_lock(kind, any) {
                    request_exit();
                }
            }
            LRESULT(1)
        }
        WM_INPUT if !preview => {
            // Raw keyboard input (registered with RIDEV_INPUTSINK).
            let ready = START_TIME.with(|t| {
                t.borrow()
                    .map(|s| s.elapsed() > Duration::from_millis(250))
                    .unwrap_or(false)
            });
            if ready {
                request_exit();
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ACTIVATEAPP if !preview && wparam.0 == 0 => {
            // Something else took the foreground (Win key, Alt+Tab, a popup): when we are going to
            // lock, treat it as activity rather than leaving the desktop reachable.
            let ready = START_TIME.with(|t| {
                t.borrow()
                    .map(|s| s.elapsed() > Duration::from_millis(500))
                    .unwrap_or(false)
            });
            if ready && LOCK_HARDENING.with(|f| *f.borrow()) {
                request_exit();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE if !preview => {
            let ready = START_TIME.with(|t| {
                t.borrow()
                    .map(|s| s.elapsed() > Duration::from_millis(300))
                    .unwrap_or(false)
            });
            if ready {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    INIT_MOUSE.with(|m| {
                        let mut m = m.borrow_mut();
                        if let Some(orig) = *m {
                            let dx = pt.x - orig.x;
                            let dy = pt.y - orig.y;
                            if dx * dx + dy * dy > 144 {
                                request_exit();
                            }
                        } else {
                            *m = Some(pt);
                        }
                    });
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn enum_monitor_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    if !rect.is_null() {
        let r = *rect;
        let list = &mut *(lparam.0 as *mut Vec<MonitorRect>);
        let w = (r.right - r.left).max(1) as usize;
        let h = (r.bottom - r.top).max(1) as usize;
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let is_primary = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            (mi.dwFlags & 1) != 0
        } else {
            list.is_empty()
        };
        list.push(MonitorRect {
            x: r.left,
            y: r.top,
            w,
            h,
            is_primary,
        });
    }
    BOOL(1)
}

fn collect_all_monitors() -> Vec<MonitorRect> {
    let mut list = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_monitor_cb),
            LPARAM(&mut list as *mut Vec<MonitorRect> as isize),
        );
        if list.is_empty() {
            let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                let r = mi.rcMonitor;
                list.push(MonitorRect {
                    x: r.left,
                    y: r.top,
                    w: (r.right - r.left).max(1) as usize,
                    h: (r.bottom - r.top).max(1) as usize,
                    is_primary: true,
                });
            }
        }
    }
    list
}

fn build_bilinear_map(
    vis_start: usize,
    vis_end: usize,
    off: isize,
    draw_len: usize,
    src_len: usize,
) -> Vec<BilinearSample> {
    let mut map = Vec::with_capacity(vis_end.saturating_sub(vis_start));
    let max_idx = src_len.saturating_sub(1);
    let scale = (src_len as f64) / (draw_len.max(1) as f64);

    for d in vis_start..vis_end {
        let rel = (d as isize - off) as f64;
        let f = ((rel + 0.5) * scale - 0.5).clamp(0.0, max_idx as f64);
        let i0 = (f.floor() as usize).min(max_idx);
        let i1 = (i0 + 1).min(max_idx);
        let frac = f - (i0 as f64);
        let w1 = (frac * 256.0).round() as u32;
        let w0 = 256 - w1;
        map.push(BilinearSample { i0, i1, w0, w1 });
    }
    map
}

fn compute_layout(
    src_w: usize,
    src_h: usize,
    dst_total_w: usize,
    dst_total_h: usize,
    mode: ScaleMode,
) -> (
    usize,
    usize,
    usize,
    usize,
    Vec<BilinearSample>,
    Vec<BilinearSample>,
) {
    let (draw_w, draw_h, off_x, off_y) = match mode {
        ScaleMode::Stretch => (dst_total_w, dst_total_h, 0isize, 0isize),
        ScaleMode::Original => (
            src_w,
            src_h,
            (dst_total_w as isize - src_w as isize) / 2,
            (dst_total_h as isize - src_h as isize) / 2,
        ),
        ScaleMode::Fit => {
            let scale = (dst_total_w as f64 / src_w as f64).min(dst_total_h as f64 / src_h as f64);
            let w = ((src_w as f64 * scale).round() as usize).max(1);
            let h = ((src_h as f64 * scale).round() as usize).max(1);
            (
                w,
                h,
                (dst_total_w as isize - w as isize) / 2,
                (dst_total_h as isize - h as isize) / 2,
            )
        }
        ScaleMode::Fill => {
            let scale = (dst_total_w as f64 / src_w as f64).max(dst_total_h as f64 / src_h as f64);
            let w = ((src_w as f64 * scale).round() as usize).max(1);
            let h = ((src_h as f64 * scale).round() as usize).max(1);
            (
                w,
                h,
                (dst_total_w as isize - w as isize) / 2,
                (dst_total_h as isize - h as isize) / 2,
            )
        }
    };

    let vis_x0 = off_x.max(0) as usize;
    let vis_y0 = off_y.max(0) as usize;
    let vis_x1 = ((off_x + draw_w as isize).min(dst_total_w as isize)).max(0) as usize;
    let vis_y1 = ((off_y + draw_h as isize).min(dst_total_h as isize)).max(0) as usize;

    let vis_w = vis_x1.saturating_sub(vis_x0);
    let vis_h = vis_y1.saturating_sub(vis_y0);

    let x_map = build_bilinear_map(vis_x0, vis_x1, off_x, draw_w, src_w);
    let y_map = build_bilinear_map(vis_y0, vis_y1, off_y, draw_h, src_h);

    (vis_x0, vis_y0, vis_w, vis_h, x_map, y_map)
}

fn smooth_half_alpha(prev: &mut f32, lookahead_avg: f32) -> u8 {
    // Hysteresis around 1/2 screen brightness (128) using current + future frames
    let target = if lookahead_avg >= 142.0 {
        255.0
    } else if lookahead_avg <= 114.0 {
        0.0
    } else if *prev >= 128.0 {
        255.0
    } else {
        0.0
    };
    *prev = *prev * 0.78 + target * 0.22;
    if *prev < 1.5 {
        *prev = 0.0;
    } else if *prev > 253.5 {
        *prev = 255.0;
    }
    (*prev).round().clamp(0.0, 255.0) as u8
}

fn present_buffer(hwnd: HWND, w: usize, h: usize, buf: &[u8]) {
    unsafe {
        let hdc = GetDC(hwnd);
        if !hdc.is_invalid() {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            SetDIBitsToDevice(
                hdc,
                0,
                0,
                w as u32,
                h as u32,
                0,
                0,
                0,
                h as u32,
                buf.as_ptr() as *const _,
                &bmi,
                DIB_RGB_COLORS,
            );
            ReleaseDC(hwnd, hdc);
        }
    }
}

fn fill_outer_rect_lr(
    surface: &mut ScreenSurface,
    left_alpha: u8,
    right_alpha: u8,
    fg_b: u8,
    fg_g: u8,
    fg_r: u8,
) {
    let total_w = surface.w;
    let total_h = surface.h;
    let x0 = surface.dst_x;
    let y0 = surface.dst_y;
    let x1 = (surface.dst_x + surface.dst_w).min(total_w);
    let y1 = (surface.dst_y + surface.dst_h).min(total_h);

    if x0 == 0 && y0 == 0 && x1 == total_w && y1 == total_h {
        return;
    }

    let fg_b32 = fg_b as u32;
    let fg_g32 = fg_g as u32;
    let fg_r32 = fg_r as u32;

    let fill_row_segment = |frame: &mut [u8], bg: &[u8], start_px: usize, end_px: usize, alpha: u8| {
        let byte_start = start_px * 4;
        let byte_end = end_px * 4;
        if alpha == 0 {
            frame[byte_start..byte_end].copy_from_slice(&bg[byte_start..byte_end]);
        } else if alpha == 255 {
            for px in frame[byte_start..byte_end].chunks_exact_mut(4) {
                px[0] = fg_b;
                px[1] = fg_g;
                px[2] = fg_r;
                px[3] = 255;
            }
        } else {
            let a32 = alpha as u32;
            let inv_a = 255 - a32;
            for (f_px, b_px) in frame[byte_start..byte_end]
                .chunks_exact_mut(4)
                .zip(bg[byte_start..byte_end].chunks_exact(4))
            {
                f_px[0] = ((fg_b32 * a32 + b_px[0] as u32 * inv_a) / 255) as u8;
                f_px[1] = ((fg_g32 * a32 + b_px[1] as u32 * inv_a) / 255) as u8;
                f_px[2] = ((fg_r32 * a32 + b_px[2] as u32 * inv_a) / 255) as u8;
                f_px[3] = 255;
            }
        }
    };

    let mid_alpha = ((left_alpha as u16 + right_alpha as u16) / 2) as u8;
    for y in 0..y0 {
        let row = y * total_w;
        fill_row_segment(&mut surface.frame_buf, &surface.bg_buf, row, row + total_w, mid_alpha);
    }
    for y in y0..y1 {
        let row = y * total_w;
        if x0 > 0 {
            fill_row_segment(&mut surface.frame_buf, &surface.bg_buf, row, row + x0, left_alpha);
        }
        if x1 < total_w {
            fill_row_segment(&mut surface.frame_buf, &surface.bg_buf, row + x1, row + total_w, right_alpha);
        }
    }
    for y in y1..total_h {
        let row = y * total_w;
        fill_row_segment(&mut surface.frame_buf, &surface.bg_buf, row, row + total_w, mid_alpha);
    }
}

fn composite_and_present(
    surface: &mut ScreenSurface,
    mask: &[u8],
    src_w: usize,
    _src_h: usize,
    cfg: &Config,
    edge_lut: &[u8; 256],
    glass_field: Option<&GlassField>,
    lookahead_lr: (f32, f32),
    elapsed_secs: f64,
) {
    if surface.black_only {
        return;
    }

    let fg_b = cfg.foreground_color[2];
    let fg_g = cfg.foreground_color[1];
    let fg_r = cfg.foreground_color[0];
    let fg_b32 = fg_b as u32;
    let fg_g32 = fg_g as u32;
    let fg_r32 = fg_r as u32;
    let invert = cfg.invert_silhouette;

    let effective_fill = if cfg.scale_mode == ScaleMode::Stretch {
        OuterFillMode::None
    } else {
        cfg.outer_fill_mode
    };
    let (left_alpha, right_alpha, fill_b, fill_g, fill_r) = match effective_fill {
        OuterFillMode::Auto => (
            smooth_half_alpha(&mut surface.smoothed_left_alpha, lookahead_lr.0),
            smooth_half_alpha(&mut surface.smoothed_right_alpha, lookahead_lr.1),
            fg_b,
            fg_g,
            fg_r,
        ),
        OuterFillMode::Solid => (
            255,
            255,
            cfg.outer_fill_color[2],
            cfg.outer_fill_color[1],
            cfg.outer_fill_color[0],
        ),
        OuterFillMode::None => (0, 0, fg_b, fg_g, fg_r),
    };
    fill_outer_rect_lr(surface, left_alpha, right_alpha, fill_b, fill_g, fill_r);

    let total_w = surface.w;
    let total_h = surface.h;
    let max_x = total_w as isize - 1;
    let max_y = total_h as isize - 1;
    let wave_phase = (elapsed_secs * 2.2) as f32;
    let glass_strength = cfg.glass_strength.clamp(0.0, 2.0);

    for (row_idx, sy) in surface.y_map.iter().enumerate() {
        let dy = surface.dst_y + row_idx;
        let row0 = &mask[sy.i0 * src_w..];
        let row1 = &mask[sy.i1 * src_w..];
        let wy0 = sy.w0;
        let wy1 = sy.w1;
        let row_byte_off = (dy * total_w + surface.dst_x) * 4;
        let glass_row = if glass_field.is_some() {
            surface.glass_y_map.get(row_idx).copied()
        } else {
            None
        };
        let wave_x = if glass_row.is_some() {
            ((wave_phase + dy as f32 * 0.011).sin() * 2.0 * glass_strength).round() as isize
        } else {
            0
        };

        for (col_idx, sx) in surface.x_map.iter().enumerate() {
            let v00 = row0[sx.i0] as u32;
            let v10 = row0[sx.i1] as u32;
            let v01 = row1[sx.i0] as u32;
            let v11 = row1[sx.i1] as u32;

            let top = v00 * sx.w0 + v10 * sx.w1;
            let bot = v01 * sx.w0 + v11 * sx.w1;
            let interp = ((top * wy0 + bot * wy1 + 32768) >> 16).min(255) as usize;
            let mut alpha = edge_lut[interp];
            if invert {
                alpha = 255 - alpha;
            }
            let px_off = row_byte_off + col_idx * 4;

            if alpha == 255 {
                // Silhouette stays crisp and solid (the main focus)
                surface.frame_buf[px_off] = fg_b;
                surface.frame_buf[px_off + 1] = fg_g;
                surface.frame_buf[px_off + 2] = fg_r;
            } else if let (Some(field), Some(gy), Some(gx)) =
                (glass_field, glass_row.as_ref(), surface.glass_x_map.get(col_idx))
            {
                // Liquid Glass: smooth (bilinear) refraction of the blurred background around
                // the character, with slight chromatic dispersion and a directional rim light.
                let (ddx, ddy, spec) = field.sample(gx, gy);
                let dx = surface.dst_x as isize + col_idx as isize + wave_x;
                let dy_i = dy as isize;

                let bx = (dx + (ddx * 7) / 8).clamp(0, max_x) as usize;
                let by = (dy_i + (ddy * 7) / 8).clamp(0, max_y) as usize;
                let gx_p = (dx + ddx).clamp(0, max_x) as usize;
                let gy_p = (dy_i + ddy).clamp(0, max_y) as usize;
                let rx = (dx + (ddx * 9) / 8).clamp(0, max_x) as usize;
                let ry = (dy_i + (ddy * 9) / 8).clamp(0, max_y) as usize;

                let lit = |v: u8| -> u32 { (v as i32 + spec).clamp(0, 255) as u32 };
                let bg_b = lit(surface.bg_buf[(by * total_w + bx) * 4]);
                let bg_g = lit(surface.bg_buf[(gy_p * total_w + gx_p) * 4 + 1]);
                let bg_r = lit(surface.bg_buf[(ry * total_w + rx) * 4 + 2]);

                if alpha == 0 {
                    surface.frame_buf[px_off] = bg_b as u8;
                    surface.frame_buf[px_off + 1] = bg_g as u8;
                    surface.frame_buf[px_off + 2] = bg_r as u8;
                } else {
                    let a = alpha as u32;
                    let inv_a = 255 - a;
                    surface.frame_buf[px_off] = ((fg_b32 * a + bg_b * inv_a) / 255) as u8;
                    surface.frame_buf[px_off + 1] = ((fg_g32 * a + bg_g * inv_a) / 255) as u8;
                    surface.frame_buf[px_off + 2] = ((fg_r32 * a + bg_r * inv_a) / 255) as u8;
                }
            } else if alpha == 0 {
                surface.frame_buf[px_off] = surface.bg_buf[px_off];
                surface.frame_buf[px_off + 1] = surface.bg_buf[px_off + 1];
                surface.frame_buf[px_off + 2] = surface.bg_buf[px_off + 2];
            } else {
                let a = alpha as u32;
                let inv_a = 255 - a;
                let bg_b = surface.bg_buf[px_off] as u32;
                let bg_g = surface.bg_buf[px_off + 1] as u32;
                let bg_r = surface.bg_buf[px_off + 2] as u32;
                surface.frame_buf[px_off] = ((fg_b32 * a + bg_b * inv_a) / 255) as u8;
                surface.frame_buf[px_off + 1] = ((fg_g32 * a + bg_g * inv_a) / 255) as u8;
                surface.frame_buf[px_off + 2] = ((fg_r32 * a + bg_r * inv_a) / 255) as u8;
            }
        }
    }

    present_buffer(surface.hwnd, surface.w, surface.h, &surface.frame_buf);
}

struct BgContext {
    can_capture: bool,
    /// Lazily loaded (only when a capture is impossible or blank).
    wallpaper: Option<Option<desktop_env::Wallpaper>>,
    desk_color: [u8; 3],
    /// Virtual-screen bounds (x, y, w, h) for the "Span" wallpaper style.
    virt: (i32, i32, usize, usize),
}

fn virtual_bounds(monitors: &[MonitorRect]) -> (i32, i32, usize, usize) {
    let x0 = monitors.iter().map(|m| m.x).min().unwrap_or(0);
    let y0 = monitors.iter().map(|m| m.y).min().unwrap_or(0);
    let x1 = monitors.iter().map(|m| m.x as i64 + m.w as i64).max().unwrap_or(1);
    let y1 = monitors.iter().map(|m| m.y as i64 + m.h as i64).max().unwrap_or(1);
    (x0, y0, (x1 - x0 as i64).max(1) as usize, (y1 - y0 as i64).max(1) as usize)
}

/// Real desktop capture when possible; otherwise the user's wallpaper laid out like Explorer
/// does; otherwise the desktop colour.
fn desktop_like_background(ctx: &mut BgContext, m: &MonitorRect) -> (Vec<u8>, &'static str) {
    if ctx.can_capture {
        let raw = capture_desktop_rect(m.x, m.y, m.w as i32, m.h as i32);
        if !wallpaper::capture_looks_blank(&raw, m.w, m.h) {
            return (raw, "desktop capture");
        }
    }
    let desk_color = ctx.desk_color;
    let (vx, vy, vw, vh) = ctx.virt;
    if let Some(wp) = ctx.wallpaper.get_or_insert_with(desktop_env::load_wallpaper) {
        let canvas = wallpaper::Canvas {
            w: vw,
            h: vh,
            off_x: (m.x - vx).max(0) as usize,
            off_y: (m.y - vy).max(0) as usize,
        };
        if let Some(buf) =
            wallpaper::compose(&wp.bgra, wp.w, wp.h, wp.style, m.w, m.h, canvas, desk_color)
        {
            return (buf, "wallpaper fallback");
        }
    }
    (solid_background(m.w, m.h, desk_color), "desktop colour fallback")
}

/// `from_watcher`: started by the idle watcher / tray ("Enter protection"), i.e. on the user's
/// own desktop. Only then is "lock on exit" applied: a Windows-started screensaver runs on the
/// isolated `Screen-saver` desktop (Windows locks there itself if configured), and the settings
/// "Preview" / Explorer "Test" runs should never lock.
pub fn run_fullscreen(cfg: &Config, from_watcher: bool) -> Result<(), String> {
    // Started by the (efficiency-mode) watcher or not: playback must never be power-throttled.
    crate::watcher::leave_efficiency_mode();
    // One fullscreen instance per session (Windows + watcher could otherwise overlap).
    let _single = match unsafe { CreateMutexW(None, true, w!("Local\\BadAppleScreenSaver-rs.saver")) } {
        Ok(h) => {
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                unsafe {
                    let _ = CloseHandle(h);
                }
                return Ok(());
            }
            Some(h)
        }
        Err(_) => None,
    };

    // A broken / hostile custom video must not leave the user with a dead screensaver:
    // fall back to the embedded clip.
    let mut decoder = VideoDecoder::open(cfg.custom_video_path.as_deref(), cfg.use_16_9)
        .or_else(|_| VideoDecoder::open(None, cfg.use_16_9))?;
    let src_w = decoder.width;
    let src_h = decoder.height;
    let monitors = collect_all_monitors();
    if monitors.is_empty() {
        return Err("No monitors detected".into());
    }
    let edge_lut = build_edge_lut();

    // Desktop-like backgrounds. On the secure "Screen-saver" desktop ("On resume, display logon
    // screen") the user's desktop cannot be captured, so fall back to the wallpaper.
    // Desktop we run on; the input desktop must stay this one (see the lock hardening below).
    let our_desktop = desktop_env::current_desktop_name();
    let mut bg_ctx = BgContext {
        can_capture: desktop_env::on_default_desktop(),
        wallpaper: None,
        desk_color: desktop_env::desktop_color(),
        virt: virtual_bounds(&monitors),
    };
    let mut prepared_bgs = Vec::with_capacity(monitors.len());
    for (i, m) in monitors.iter().enumerate() {
        let black_only = !cfg.all_monitors && !m.is_primary;
        let (bg, source) = if black_only {
            (solid_background(m.w, m.h, [0, 0, 0]), "black (secondary)")
        } else {
            match cfg.background_mode {
                BackgroundMode::Solid => (solid_background(m.w, m.h, cfg.solid_bg_color), "solid"),
                BackgroundMode::Transparent => {
                    let (mut raw, src) = desktop_like_background(&mut bg_ctx, m);
                    blur_and_dim_bgra(&mut raw, m.w, m.h, 0, cfg.bg_dim_opacity);
                    (raw, src)
                }
                BackgroundMode::Blur => {
                    let (mut raw, src) = desktop_like_background(&mut bg_ctx, m);
                    blur_and_dim_bgra(&mut raw, m.w, m.h, cfg.blur_radius, cfg.bg_dim_opacity);
                    (raw, src)
                }
                BackgroundMode::LiquidGlass => {
                    let (mut raw, src) = desktop_like_background(&mut bg_ctx, m);
                    blur_and_dim_bgra(
                        &mut raw,
                        m.w,
                        m.h,
                        cfg.blur_radius.max(12),
                        cfg.bg_dim_opacity,
                    );
                    (raw, src)
                }
            }
        };
        let _ = (i, source);
        prepared_bgs.push((bg, black_only));
    }
    let lock_after = from_watcher && cfg.lock_on_exit && bg_ctx.can_capture;
    LOCK_HARDENING.with(|f| *f.borrow_mut() = lock_after);
    LOCK_ON_ANY_DEVICE.with(|f| *f.borrow_mut() = cfg.lock_on_device_change);

    IS_PREVIEW.with(|p| *p.borrow_mut() = false);
    SHOULD_EXIT.with(|f| *f.borrow_mut() = false);
    START_TIME.with(|t| *t.borrow_mut() = Some(Instant::now()));

    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            INIT_MOUSE.with(|m| *m.borrow_mut() = Some(pt));
        }

        let hinstance = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let class_name = w!("BadAppleScreenSaverWnd");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let mut surfaces = Vec::with_capacity(monitors.len());
        for (i, m) in monitors.iter().enumerate() {
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class_name,
                w!("Bad Apple!! rs"),
                WS_POPUP | WS_VISIBLE,
                m.x,
                m.y,
                m.w as i32,
                m.h as i32,
                None,
                None,
                hinstance,
                None,
            )
            .map_err(|e| format!("CreateWindowExW: {e}"))?;

            if m.is_primary {
                let _ = SetForegroundWindow(hwnd);
            }

            let (bg_buf, black_only) = std::mem::take(&mut prepared_bgs[i]);
            let frame_buf = bg_buf.clone();
            if black_only {
                present_buffer(hwnd, m.w, m.h, &frame_buf);
            }

            let (dst_x, dst_y, dst_w, dst_h, x_map, y_map) =
                compute_layout(src_w, src_h, m.w, m.h, cfg.scale_mode);
            let (glass_x_map, glass_y_map) =
                if cfg.background_mode == BackgroundMode::LiquidGlass && !black_only {
                    build_glass_maps(&x_map, &y_map, src_w, src_h)
                } else {
                    (Vec::new(), Vec::new())
                };

            surfaces.push(ScreenSurface {
                hwnd,
                w: m.w,
                h: m.h,
                black_only,
                bg_buf,
                frame_buf,
                dst_x,
                dst_y,
                dst_w,
                dst_h,
                x_map,
                y_map,
                smoothed_left_alpha: 0.0,
                smoothed_right_alpha: 0.0,
                glass_x_map,
                glass_y_map,
            });
        }

        // Keyboard via Raw Input with RIDEV_INPUTSINK: key presses are seen even if Windows
        // refused to make our window the foreground window (foreground-lock rules).
        if let Some(first) = surfaces.first() {
            let rid = RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x06, // keyboard
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: first.hwnd,
            };
            let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
        }

        // Lock-on-exit hardening: swallow every key system-wide, and get told about every device
        // interface that arrives (USB, HID, storage, ...).
        let mut kb_hook = None;
        let mut mouse_hook = None;
        let mut dev_notify = None;
        if lock_after {
            kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), hinstance, 0).ok();
            mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), hinstance, 0).ok();
            if let Some(first) = surfaces.first() {
                let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
                    dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
                    dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
                    ..Default::default()
                };
                dev_notify = RegisterDeviceNotificationW(
                    first.hwnd,
                    &filter as *const _ as *const core::ffi::c_void,
                    DEVICE_NOTIFY_WINDOW_HANDLE | DEVICE_NOTIFY_ALL_INTERFACE_CLASSES,
                )
                .ok();
            }
        }

        // Z-order guard: our windows + their monitor rects.
        let guard: Vec<(HWND, RECT)> = surfaces
            .iter()
            .zip(monitors.iter())
            .map(|(s, m)| {
                (
                    s.hwnd,
                    RECT {
                        left: m.x,
                        top: m.y,
                        right: m.x + m.w as i32,
                        bottom: m.y + m.h as i32,
                    },
                )
            })
            .collect();
        reassert_topmost(&guard);
        let mut zorder_baseline: Option<Vec<isize>> = None;
        let lock_on_popup = lock_after && cfg.lock_on_popup;
        let mut demoted: Vec<isize> = Vec::new();
        let mut last_zorder_check = Instant::now();

        ShowCursor(false);
        let mut audio = AudioPlayer::start(cfg);

        let play_start = Instant::now();
        let mut last_tick = usize::MAX;
        let mut msg = MSG::default();
        let display_off_at = idle::display_off_after_secs(cfg.display_off_minutes);
        let mut display_off = false;
        let mut last_desk_check = Instant::now();

        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            // Lock hardening: if the input desktop changes (Ctrl+Alt+Del, UAC, Win+L...), treat
            // it as activity so the session gets locked instead of exposing the desktop.
            if lock_after && last_desk_check.elapsed() >= Duration::from_millis(100) {
                last_desk_check = Instant::now();
                let input = desktop_env::input_desktop_name();
                let same = match (&input, &our_desktop) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => false,
                };
                if !same {
                    request_exit();
                }
            }

            // Z-order guard. Another program can push a window above the saver without taking
            // the foreground (notification toasts, "always on top" popups), which would show its
            // content -- and, without the mouse hook, accept clicks -- on a protected screen.
            // "Lock on pop-up": a new foreign window above us counts as activity -> exit + lock.
            // Windows already above us at start (system overlays) are the baseline.
            // Otherwise: strip "always on top" from foreign windows above us (restored on exit)
            // and move our windows back on top.
            let zorder_every = if lock_after { 100 } else { 250 };
            if last_zorder_check.elapsed() >= Duration::from_millis(zorder_every) {
                last_zorder_check = Instant::now();
                let above = foreign_windows_above(&guard);
                if lock_on_popup {
                    match &zorder_baseline {
                        None if startup_grace_passed(700) => zorder_baseline = Some(above),
                        Some(base) if idle::has_new_window(&above, base) => request_exit(),
                        _ => {}
                    }
                } else if !above.is_empty() {
                    demote_topmost(&above, &mut demoted);
                }
                reassert_topmost(&guard);
            }

            // "Turn the display off after N minutes": power the monitors down and stop drawing.
            if let Some(at) = display_off_at {
                if !display_off && play_start.elapsed().as_secs_f64() >= at {
                    display_off = true;
                    audio = None;
                    if let Some(first) = surfaces.first() {
                        let _ = PostMessageW(
                            first.hwnd,
                            WM_SYSCOMMAND,
                            WPARAM(SC_MONITORPOWER as usize),
                            LPARAM(2),
                        );
                    }
                }
            }

            if play_start.elapsed() > Duration::from_millis(250) {
                if (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0
                    || (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0
                    || (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0
                    || (GetAsyncKeyState(VK_MBUTTON.0 as i32) as u16 & 0x8000) != 0
                {
                    request_exit();
                }
            }

            if SHOULD_EXIT.with(|f| *f.borrow()) {
                break;
            }

            if display_off {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }

            let elapsed = play_start.elapsed().as_secs_f64();
            let tick = (elapsed * 30.0) as usize;
            if tick != last_tick {
                last_tick = tick;
                let (mask, look_lr) = decoder.frame_at(elapsed, cfg.invert_silhouette);
                if mask.len() >= src_w * src_h {
                    let glass_field = if cfg.background_mode == BackgroundMode::LiquidGlass {
                        glass::build_field(
                            mask,
                            src_w,
                            src_h,
                            cfg.invert_silhouette,
                            cfg.glass_strength,
                        )
                    } else {
                        None
                    };
                    for s in &mut surfaces {
                        composite_and_present(
                            s,
                            mask,
                            src_w,
                            src_h,
                            cfg,
                            &edge_lut,
                            glass_field.as_ref(),
                            look_lr,
                            elapsed,
                        );
                    }
                }
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        // "Lock on exit": lock *before* tearing the windows down so the desktop is not exposed.
        // Keep pumping messages meanwhile so the keyboard hook stays responsive and keeps
        // swallowing keys until the lock screen is up; only then remove the hooks.
        if lock_after && desktop_env::lock_workstation() {
            let until = Instant::now() + Duration::from_millis(400);
            while Instant::now() < until {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        restore_topmost(&demoted);
        if let Some(h) = kb_hook {
            let _ = UnhookWindowsHookEx(h);
        }
        if let Some(h) = mouse_hook {
            let _ = UnhookWindowsHookEx(h);
        }
        if let Some(n) = dev_notify {
            let _ = UnregisterDeviceNotification(n);
        }
        drop(audio);
        ShowCursor(true);
        for s in surfaces {
            let _ = DestroyWindow(s.hwnd);
        }
    }

    Ok(())
}

pub fn run_preview(parent_hwnd_val: isize, cfg: &Config) -> Result<(), String> {
    if parent_hwnd_val <= 0 {
        return Err("Invalid preview parent HWND".to_string());
    }
    let parent = HWND(parent_hwnd_val as *mut _);
    if !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(parent).as_bool() } {
        return Err("Preview parent HWND is not a valid window".to_string());
    }
    // A broken / hostile custom video must not leave the user with a dead screensaver:
    // fall back to the embedded clip.
    let mut decoder = VideoDecoder::open(cfg.custom_video_path.as_deref(), cfg.use_16_9)
        .or_else(|_| VideoDecoder::open(None, cfg.use_16_9))?;
    let src_w = decoder.width;
    let src_h = decoder.height;
    let edge_lut = build_edge_lut();

    IS_PREVIEW.with(|p| *p.borrow_mut() = true);
    SHOULD_EXIT.with(|f| *f.borrow_mut() = false);

    unsafe {
        let mut rc = RECT::default();
        GetClientRect(parent, &mut rc).map_err(|e| format!("GetClientRect: {e}"))?;
        let w = (rc.right - rc.left).max(1) as usize;
        let h = (rc.bottom - rc.top).max(1) as usize;

        let hinstance = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let class_name = w!("BadApplePreviewWnd");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            Default::default(),
            class_name,
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            w as i32,
            h as i32,
            parent,
            None,
            hinstance,
            None,
        )
        .map_err(|e| format!("CreateWindowExW preview: {e}"))?;

        let bg_buf = solid_background(w, h, cfg.solid_bg_color);
        let frame_buf = bg_buf.clone();
        let (dst_x, dst_y, dst_w, dst_h, x_map, y_map) =
            compute_layout(src_w, src_h, w, h, cfg.scale_mode);

        let mut surface = ScreenSurface {
            hwnd,
            w,
            h,
            black_only: false,
            bg_buf,
            frame_buf,
            dst_x,
            dst_y,
            dst_w,
            dst_h,
            x_map,
            y_map,
            smoothed_left_alpha: 0.0,
            smoothed_right_alpha: 0.0,
            glass_x_map: Vec::new(),
            glass_y_map: Vec::new(),
        };

        let play_start = Instant::now();
        let mut last_tick = usize::MAX;
        let mut msg = MSG::default();

        loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if SHOULD_EXIT.with(|f| *f.borrow()) {
                break;
            }
            let elapsed = play_start.elapsed().as_secs_f64();
            let tick = (elapsed * 30.0) as usize;
            if tick != last_tick {
                last_tick = tick;
                let (mask, look_lr) = decoder.frame_at(elapsed, cfg.invert_silhouette);
                if mask.len() >= src_w * src_h {
                    composite_and_present(
                        &mut surface,
                        mask,
                        src_w,
                        src_h,
                        cfg,
                        &edge_lut,
                        None,
                        look_lr,
                        elapsed,
                    );
                }
            } else {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    Ok(())
}
