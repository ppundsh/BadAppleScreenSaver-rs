//! Where is the screensaver running, and what can it see?
//!
//! Since Windows 8, a screensaver started *by Windows* runs on the isolated `Screen-saver`
//! desktop of `WinSta0` (observed on Windows 11 even with "On resume, display logon screen"
//! unchecked). From there the user's `Default` desktop cannot be captured, so desktop-based
//! backgrounds fall back to the wallpaper. The idle watcher (`watcher.rs`) avoids this by
//! starting `/s` from the user's own desktop.
//!
//! This module provides desktop detection (thread + input desktop), the wallpaper fallback
//! (registry + WIC decode, bounded) and `LockWorkStation`.

use crate::wallpaper::{WallStyle, MAX_WALLPAPER_EDGE};
use std::path::PathBuf;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Gdi::{GetSysColor, COLOR_DESKTOP};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmapSource, IWICImagingFactory,
    IWICPalette, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop,
    DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, HDESK, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

/// Wallpaper files larger than this are ignored (a wallpaper is a few MB; this is a sanity cap).
const MAX_WALLPAPER_FILE: u64 = 64 * 1024 * 1024;

/// Name of the desktop this thread runs on (`Default`, `Screen-saver`, `Winlogon`, ...).
pub fn current_desktop_name() -> Option<String> {
    unsafe { desktop_name(GetThreadDesktop(GetCurrentThreadId()).ok()?) }
}

fn desktop_name(desk: HDESK) -> Option<String> {
    unsafe {
        let mut buf = [0u16; 128];
        let mut needed = 0u32;
        GetUserObjectInformationW(
            windows::Win32::Foundation::HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr() as *mut _),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        )
        .ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// Name of the desktop that currently receives input. `None` when it cannot be opened, which is
/// the case for the secure `Winlogon` desktop (lock screen, Ctrl+Alt+Del, UAC prompt).
pub fn input_desktop_name() -> Option<String> {
    unsafe {
        let desk = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).ok()?;
        let name = desktop_name(desk);
        let _ = CloseDesktop(desk);
        name
    }
}

/// The user's normal desktop is the one receiving input (session unlocked, no secure prompt).
pub fn input_desktop_is_default() -> bool {
    input_desktop_name()
        .map(|n| n.eq_ignore_ascii_case("Default"))
        .unwrap_or(false)
}

/// True unless we positively know we are on a non-`Default` desktop.
pub fn on_default_desktop() -> bool {
    current_desktop_name()
        .map(|n| n.eq_ignore_ascii_case("Default"))
        .unwrap_or(true)
}

/// Locks the workstation (used by the "lock on exit" option).
pub fn lock_workstation() -> bool {
    unsafe { windows::Win32::System::Shutdown::LockWorkStation().is_ok() }
}

/// Desktop background colour (shown around Fit/Center wallpapers or when there is none).
pub fn desktop_color() -> [u8; 3] {
    let c = unsafe { GetSysColor(COLOR_DESKTOP) };
    [
        (c & 0xFF) as u8,
        ((c >> 8) & 0xFF) as u8,
        ((c >> 16) & 0xFF) as u8,
    ]
}

fn reg_sz(subkey: PCWSTR, value: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 512];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// Decoded wallpaper (BGRA, top-down) and its layout style.
pub struct Wallpaper {
    pub w: usize,
    pub h: usize,
    pub bgra: Vec<u8>,
    pub style: WallStyle,
}

fn wallpaper_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut buf = [0u16; 1024];
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr() as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if ok {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let p = String::from_utf16_lossy(&buf[..len]);
        if !p.trim().is_empty() {
            out.push(PathBuf::from(p.trim()));
        }
    }
    // Explorer's processed copy (also used for Spotlight / slideshow).
    if let Some(appdata) = std::env::var_os("APPDATA") {
        out.push(PathBuf::from(appdata).join(r"Microsoft\Windows\Themes\TranscodedWallpaper"));
    }
    out
}

struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn decode_with_wic(path: &PathBuf) -> Option<(usize, usize, Vec<u8>)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_WALLPAPER_FILE {
        return None;
    }
    unsafe {
        let _com = ComGuard(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let wpath = HSTRING::from(path.as_os_str());
        let decoder = factory
            .CreateDecoderFromFilename(&wpath, None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        // Downscale while decoding so huge images never materialise at full size.
        let long = w.max(h) as f64;
        let (tw, th) = if long > MAX_WALLPAPER_EDGE as f64 {
            let s = MAX_WALLPAPER_EDGE as f64 / long;
            (
                ((w as f64 * s).round() as u32).max(1),
                ((h as f64 * s).round() as u32).max(1),
            )
        } else {
            (w, h)
        };
        let source: IWICBitmapSource = if (tw, th) != (w, h) {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&frame, tw, th, WICBitmapInterpolationModeFant)
                .ok()?;
            scaler.cast().ok()?
        } else {
            frame.cast().ok()?
        };
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(
            &source,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None::<&IWICPalette>,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
        let (tw, th) = (tw as usize, th as usize);
        let mut buf = vec![0u8; tw.checked_mul(th)?.checked_mul(4)?];
        conv.CopyPixels(std::ptr::null(), (tw * 4) as u32, &mut buf)
            .ok()?;
        for px in buf.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Some((tw, th, buf))
    }
}

/// Loads the current user's wallpaper, or `None` (no wallpaper / solid colour / unreadable).
pub fn load_wallpaper() -> Option<Wallpaper> {
    let style = WallStyle::from_registry(
        &reg_sz(w!(r"Control Panel\Desktop"), w!("WallpaperStyle")).unwrap_or_default(),
        &reg_sz(w!(r"Control Panel\Desktop"), w!("TileWallpaper")).unwrap_or_default(),
    );
    for p in wallpaper_candidates() {
        if let Some((w, h, bgra)) = decode_with_wic(&p) {
            return Some(Wallpaper { w, h, bgra, style });
        }
    }
    None
}
