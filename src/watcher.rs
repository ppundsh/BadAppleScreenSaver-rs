//! Idle watcher (`/watch`): tray icon + self-triggered screensaver on the user's desktop.
//!
//! Why: since Windows 8 a screensaver started *by Windows* runs on the isolated `Screen-saver`
//! desktop and cannot capture the user's desktop (even Microsoft's Bubbles falls back to a solid
//! colour). Started from the user's own desktop, `/s` can capture it, so the watcher detects
//! idleness itself and launches `/s --watcher`.
//!
//! Security notes (see docs/security.zh-TW.md):
//! * No network, no elevation, per-user only (`HKCU\...\Run`, quoted path).
//! * Single instance per session (`Local\` mutex).
//! * Never triggers while the input desktop is not `Default` (locked session, UAC prompt,
//!   Ctrl+Alt+Del screen), while Windows' own screensaver runs, while an app requests the display
//!   (ES_DISPLAY_REQUIRED) or a full-screen / presentation app is active.
//! * Locking on exit is done by the screensaver process (`screensaver::run_fullscreen`).

use crate::config::Config;
use crate::desktop_env;
use crate::i18n::strings;
use crate::idle::{self, Arm, Suppress};
use std::cell::RefCell;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::SystemTime;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, BOOL, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    CallNtPowerInformation, SystemExecutionState, ES_DISPLAY_REQUIRED,
};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD,
    RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenMutexW, ProcessMemoryPriority, ProcessPowerThrottling,
    SetProcessInformation, SetProcessWorkingSetSize, MEMORY_PRIORITY_INFORMATION,
    MEMORY_PRIORITY_LOW, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PROCESS_POWER_THROTTLING_STATE, SYNCHRONIZATION_SYNCHRONIZE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
    QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW,
    GetSystemMetrics, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetCoalescableTimer, SetForegroundWindow, SetTimer,
    SystemParametersInfoW,
    TrackPopupMenu, TranslateMessage, HICON, ICONINFO, MF_SEPARATOR, MF_STRING, MSG, SM_CXSMICON,
    SM_CYSMICON, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_GETSCREENSAVERRUNNING,
    SPI_SETSCREENSAVEACTIVE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TPM_BOTTOMALIGN, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY,
    WM_LBUTTONDBLCLK, WM_NULL, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};

static ICON_RGBA_64: &[u8] = include_bytes!("../assets/black_apple_64.rgba");

const WATCHER_MUTEX: PCWSTR = w!("Local\\BadAppleScreenSaver-rs.watcher");
const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = w!("BadAppleScreenSaver-rs");
const WM_TRAY: u32 = WM_APP + 1;
const TIMER_ID: usize = 1;
/// Retries adding the tray icon while the taskbar is not ready yet (sign-in).
const TRAY_TIMER_ID: usize = 2;
const ID_START: usize = 1001;
const ID_SETTINGS: usize = 1002;
const ID_EXIT: usize = 1003;

struct WatchState {
    hwnd: HWND,
    cfg: Config,
    cfg_mtime: Option<SystemTime>,
    arm: Arm,
    saver: Option<Child>,
    icon: HICON,
    taskbar_created: u32,
    /// Tick count when the watcher started: idle time is never counted from before this.
    started_tick: u32,
    tray_added: bool,
    tray_retries: u32,
}

thread_local! {
    static STATE: RefCell<Option<WatchState>> = const { RefCell::new(None) };
    /// Separate from STATE so wnd_proc never borrows just to compare message ids.
    static TASKBAR_CREATED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static CONFIG_CHANGED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

// ---------------------------------------------------------------------------
// Public helpers used by the settings UI

/// Is a watcher running in this session?
pub fn is_running() -> bool {
    unsafe {
        OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, WATCHER_MUTEX)
            .map(|h| {
                let _ = windows::Win32::Foundation::CloseHandle(h);
            })
            .is_ok()
    }
}

/// Applies `cfg.idle_watch_enabled`: registers/unregisters the sign-in autostart and starts the
/// watcher if needed. A running watcher notices "disabled" on its next config reload and exits.
/// Sign-in launcher (autostart/helper.rs, built by build.rs). See `idle::run_key_command`
/// for why the Run value cannot point at the `.scr` directly.
static AUTOSTART_HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/autostart-helper.exe"));
const AUTOSTART_HELPER_NAME: &str = "BadAppleScreenSaver-rs-autostart.exe";

fn autostart_helper_path() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA not set")?;
    Ok(PathBuf::from(base)
        .join("BadAppleScreenSaver-rs")
        .join(AUTOSTART_HELPER_NAME))
}

/// Writes the helper next to the other per-user data if it is missing or outdated.
fn install_autostart_helper() -> Result<PathBuf, String> {
    if AUTOSTART_HELPER.is_empty() {
        return Err("autostart helper not built (non-Windows build host)".into());
    }
    let path = autostart_helper_path()?;
    if std::fs::read(&path).ok().as_deref() == Some(AUTOSTART_HELPER) {
        return Ok(path);
    }
    let dir = path.parent().ok_or("bad helper path")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let tmp = path.with_extension("exe.tmp");
    std::fs::write(&tmp, AUTOSTART_HELPER).map_err(|e| format!("write helper: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("install helper: {e}")
    })?;
    Ok(path)
}

/// Why autostart could not be set up.
#[derive(Debug)]
pub enum AutostartError {
    /// No installed copy: not in System32 and not selected as the Windows screen saver.
    NotInstalled,
    Other(String),
}

impl From<String> for AutostartError {
    fn from(e: String) -> Self {
        AutostartError::Other(e)
    }
}

impl From<&str> for AutostartError {
    fn from(e: &str) -> Self {
        AutostartError::Other(e.to_string())
    }
}

const INSTALLED_SCR_NAME: &str = "BadAppleScreenSaver-rs.scr";
/// Remembers where the user installed us, so that sign-in keeps working after the Windows
/// screen saver is switched off (which deletes `SCRNSAVE.EXE`).
const APP_KEY: PCWSTR = w!(r"Software\BadAppleScreenSaver-rs");
const INSTALLED_VALUE: PCWSTR = w!("InstalledScr");

/// Long, non-verbatim form of an existing `BadAppleScreenSaver-rs.scr`. `SCRNSAVE.EXE` is often
/// stored as an 8.3 short path (`C:\Users\example\DOWNLO~1\BADAPP~1.SCR`); canonicalize expands it.
fn normalize_installed(p: &str) -> Option<PathBuf> {
    let p = PathBuf::from(p.trim());
    if !p.is_absolute() || !p.is_file() {
        return None;
    }
    let full = std::fs::canonicalize(&p).ok()?;
    let s = full.to_string_lossy();
    let plain = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
    };
    let plain = PathBuf::from(plain);
    plain
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(INSTALLED_SCR_NAME))
        .then_some(plain)
}

/// The installed `.scr` that sign-in should start -- never whatever copy happens to be running.
/// 1) the file Windows uses as screen saver (right-click > Install sets it, wherever it is);
/// 2) `%SystemRoot%\System32\BadAppleScreenSaver-rs.scr`; 3) the last installed path we saw.
pub fn installed_scr() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let sys = PathBuf::from(root).join("System32").join(INSTALLED_SCR_NAME);
    let remembered = reg_string(APP_KEY, INSTALLED_VALUE);
    let found = [
        reg_string(w!(r"Control Panel\Desktop"), w!("SCRNSAVE.EXE")),
        Some(sys.to_string_lossy().into_owned()),
        remembered.clone(),
    ]
    .into_iter()
    .flatten()
    .find_map(|c| normalize_installed(&c))?;
    let text = found.to_string_lossy().into_owned();
    if remembered.as_deref() != Some(text.as_str()) {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                APP_KEY,
                INSTALLED_VALUE,
                REG_SZ.0,
                Some(wide.as_ptr() as *const _),
                (wide.len() * 2) as u32,
            );
        }
    }
    Some(found)
}

/// Registers (or refreshes) `HKCU\...\Run` -> `"<helper>" "<installed .scr>"`.
fn register_run_value(scr: &std::path::Path) -> Result<(), AutostartError> {
    let helper = install_autostart_helper()?;
    let cmd = idle::run_key_command(&helper.to_string_lossy(), &scr.to_string_lossy())
        .ok_or("unsupported install path for autostart")?;
    let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
    let st = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            REG_SZ.0,
            Some(wide.as_ptr() as *const _),
            (wide.len() * 2) as u32,
        )
    };
    if st.is_err() {
        return Err(format!("register autostart: {st:?}").into());
    }
    Ok(())
}

fn remove_autostart() {
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
    }
    if let Ok(p) = autostart_helper_path() {
        let _ = std::fs::remove_file(p);
    }
}

/// Applies the idle-watch setting: Run value + running watcher, both from the *installed* copy.
pub fn sync_autostart(cfg: &Config) -> Result<(), AutostartError> {
    if !cfg.idle_watch_enabled {
        remove_autostart();
        return Ok(());
    }
    let Some(scr) = installed_scr() else {
        // Never leave sign-in pointing at a build folder or a moved file.
        remove_autostart();
        return Err(AutostartError::NotInstalled);
    };
    register_run_value(&scr)?;
    if !is_running() {
        Command::new(&scr)
            .arg("/watch")
            .spawn()
            .map_err(|e| format!("start watcher: {e}"))?;
    }
    Ok(())
}

/// Effective Windows screen-saver configuration (policy values override the user's).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WinSaverInfo {
    /// A screen saver is selected and active: Windows will start it on its own timer.
    pub active: bool,
    /// Display name ("Bad Apple!! rs" for ours, otherwise the file name).
    pub name: Option<String>,
    pub timeout_min: u32,
    /// Values come from Group Policy (cannot be changed by the user / this app).
    pub enforced_by_policy: bool,
}

fn reg_string(subkey: PCWSTR, value: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 520];
    let mut size = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
        .is_ok()
    };
    if !ok {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]).trim().to_string())
}

/// Reads the screen-saver settings straight from the registry (the same values the Windows
/// "Screen Saver Settings" dialog shows). `SPI_GETSCREENSAVEACTIVE` alone was not reliable.
pub fn windows_saver_info() -> WinSaverInfo {
    const USER: PCWSTR = w!(r"Control Panel\Desktop");
    const POLICY: PCWSTR = w!(r"Software\Policies\Microsoft\Windows\Control Panel\Desktop");
    let get = |v: PCWSTR| {
        reg_string(POLICY, v)
            .map(|s| (s, true))
            .or_else(|| reg_string(USER, v).map(|s| (s, false)))
    };
    let exe = get(w!("SCRNSAVE.EXE"));
    let active_flag = get(w!("ScreenSaveActive"));
    let timeout = get(w!("ScreenSaveTimeOut"));
    let enforced_by_policy = [&exe, &active_flag, &timeout]
        .iter()
        .any(|v| matches!(v, Some((_, true))));
    let exe_path = exe.map(|(s, _)| s).filter(|s| !s.is_empty());
    let active = exe_path.is_some() && active_flag.map(|(s, _)| s != "0").unwrap_or(true);
    let name = exe_path.map(|p| {
        let stem = std::path::Path::new(&p)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or(p.clone());
        if stem.eq_ignore_ascii_case("BadAppleScreenSaver-rs") {
            "Bad Apple!! rs".to_string()
        } else {
            stem
        }
    });
    let timeout_min = timeout
        .and_then(|(s, _)| s.parse::<u32>().ok())
        .map(|secs| secs.div_ceil(60))
        .unwrap_or(15);
    WinSaverInfo {
        active,
        name,
        timeout_min,
        enforced_by_policy,
    }
}

/// Sets Windows' own screen saver to "(None)" for the current user, the same way the Windows
/// dialog does (removes SCRNSAVE.EXE and clears ScreenSaveActive). No admin needed.
pub fn disable_windows_saver() -> Result<(), String> {
    // Remember a right-click-installed path before SCRNSAVE.EXE disappears (idle watcher).
    let _ = installed_scr();
    unsafe {
        let _ = RegDeleteKeyValueW(
            HKEY_CURRENT_USER,
            w!(r"Control Panel\Desktop"),
            w!("SCRNSAVE.EXE"),
        );
        SystemParametersInfoW(
            SPI_SETSCREENSAVEACTIVE,
            0,
            None,
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
        .map_err(|e| format!("SPI_SETSCREENSAVEACTIVE: {e}"))
    }
}

/// Opens the Windows "Screen Saver Settings" dialog (absolute System32 path, fixed argument).
pub fn open_windows_saver_settings() {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let control = std::path::PathBuf::from(root)
        .join("System32")
        .join("control.exe");
    let _ = Command::new(control).arg("desk.cpl,,@screensaver").spawn();
}

// ---------------------------------------------------------------------------
// Idle detection

fn last_input_tick() -> Option<u32> {
    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe { GetLastInputInfo(&mut lii).as_bool().then_some(lii.dwTime) }
}

fn now_tick() -> u32 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount() }
}

fn suppression() -> Suppress {
    let mut state = 0u32;
    let display_required = unsafe {
        CallNtPowerInformation(
            SystemExecutionState,
            None,
            0,
            Some(&mut state as *mut u32 as *mut _),
            4,
        )
        .is_ok()
    } && (state & ES_DISPLAY_REQUIRED.0) != 0;
    let busy = unsafe { SHQueryUserNotificationState() }
        .map(|q| q == QUNS_BUSY || q == QUNS_RUNNING_D3D_FULL_SCREEN || q == QUNS_PRESENTATION_MODE)
        .unwrap_or(false);
    let mut running = BOOL(0);
    let windows_saver_running = unsafe {
        SystemParametersInfoW(
            SPI_GETSCREENSAVERRUNNING,
            0,
            Some(&mut running as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    } && running.as_bool();
    Suppress {
        display_required,
        busy,
        not_on_user_desktop: !desktop_env::input_desktop_is_default(),
        windows_saver_running,
    }
}

fn spawn_saver(st: &mut WatchState) {
    if st
        .saver
        .as_mut()
        .map(|c| matches!(c.try_wait(), Ok(None)))
        .unwrap_or(false)
    {
        return; // already running
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Ok(child) = Command::new(exe).args(["/s", "--watcher"]).spawn() {
            st.saver = Some(child);
            st.arm.launched(last_input_tick().unwrap_or(0));
        }
    }
}

fn reload_config_if_changed(st: &mut WatchState) {
    let mtime = std::fs::metadata(Config::config_path())
        .and_then(|m| m.modified())
        .ok();
    if mtime != st.cfg_mtime {
        st.cfg_mtime = mtime;
        st.cfg = Config::load();
        // Refresh the tooltip ("starts after N min idle") and its language.
        let nid = tray_data(st.hwnd, st.icon, &st.cfg);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

fn on_timer(hwnd: HWND) {
    // `true` when the watcher was disabled. The window is destroyed only *after* the borrow
    // ends: DestroyWindow re-enters wnd_proc (WM_DESTROY reads STATE), and a RefCell panic inside
    // an `extern "system"` callback would abort the process.
    // Some(delay) = check again after `delay` ms; None = watcher disabled.
    let next = STATE.with(|s| {
        let Ok(mut guard) = s.try_borrow_mut() else {
            return Some(1_000);
        };
        let Some(st) = guard.as_mut() else {
            return Some(1_000);
        };
        reload_config_if_changed(st);
        if !st.cfg.idle_watch_enabled {
            return None;
        }
        let saver_running = st
            .saver
            .as_mut()
            .map(|c| matches!(c.try_wait(), Ok(None)))
            .unwrap_or(false);
        if !saver_running {
            st.saver = None;
        }
        let Some(last) = last_input_tick() else {
            return Some(5_000);
        };
        st.arm.observe_input(last);
        let idle = idle::effective_idle_ms(now_tick(), last, st.started_tick);
        // Only pay for the suppression queries once we are close to triggering.
        let near =
            idle + 1_000 >= st.cfg.idle_minutes as u64 * 60_000 && st.arm.armed && !saver_running;
        let mut suppressed = false;
        if near {
            let sup = suppression();
            suppressed = sup.any();
            if idle::should_trigger(idle, st.cfg.idle_minutes, &st.arm, saver_running, &sup) {
                spawn_saver(st);
                return Some(5_000);
            }
        }
        Some(idle::next_check_ms(
            idle,
            st.cfg.idle_minutes,
            st.arm.armed,
            saver_running,
            suppressed,
        ))
    });
    match next {
        Some(ms) => schedule(hwnd, ms),
        None => unsafe {
            let _ = DestroyWindow(hwnd);
        },
    }
}

/// (Re)arms the single watcher timer. Coalescable with a tolerance so Windows can batch the
/// wake-up with others and keep the CPU in deep idle longer.
fn schedule(hwnd: HWND, ms: u32) {
    let tolerance = (ms / 10).clamp(32, 5_000);
    unsafe {
        SetCoalescableTimer(hwnd, TIMER_ID, ms, None, tolerance);
    }
}

const WATCHER_CLASS: PCWSTR = w!("BadAppleScreenSaverWatcher");

fn config_changed_msg() -> u32 {
    unsafe { RegisterWindowMessageW(w!("BadAppleScreenSaver-rs.ConfigChanged")) }
}

/// Tells a running watcher that config.json changed (called by Settings after Apply / Save),
/// so it reloads immediately instead of polling the file. The message carries no data: at most
/// it makes the watcher re-read the user's own config file.
pub fn notify_config_changed() {
    unsafe {
        if let Ok(hwnd) = FindWindowW(WATCHER_CLASS, PCWSTR::null()) {
            let _ = PostMessageW(hwnd, config_changed_msg(), WPARAM(0), LPARAM(0));
        }
    }
}

/// Windows 11 "Efficiency mode" for the resident watcher: EcoQoS (power-throttled execution,
/// timer resolution requests ignored) and low memory priority (its pages are trimmed first).
fn enter_efficiency_mode() {
    unsafe {
        let proc = GetCurrentProcess();
        let throttle = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        };
        let _ = SetProcessInformation(
            proc,
            ProcessPowerThrottling,
            &throttle as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        let mem = MEMORY_PRIORITY_INFORMATION {
            MemoryPriority: MEMORY_PRIORITY_LOW,
        };
        let _ = SetProcessInformation(
            proc,
            ProcessMemoryPriority,
            &mem as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        );
    }
}

/// Explicitly opts a process out of EcoQoS (used by the screensaver so 30 fps playback is never
/// throttled, whoever started it).
pub fn leave_efficiency_mode() {
    unsafe {
        let throttle = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &throttle as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

// ---------------------------------------------------------------------------
// Tray

/// Builds a small-icon HICON from the embedded 64x64 RGBA apple. On a dark taskbar the
/// (black) apple is drawn white so it stays visible.
fn make_tray_icon(dark_taskbar: bool) -> HICON {
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON)
            .max(GetSystemMetrics(SM_CYSMICON))
            .clamp(16, 64) as usize;
        let mut bgra = vec![0u8; size * size * 4];
        // area-average downscale 64 -> size
        for y in 0..size {
            for x in 0..size {
                let (x0, x1) = (x * 64 / size, ((x + 1) * 64 / size).max(x * 64 / size + 1));
                let (y0, y1) = (y * 64 / size, ((y + 1) * 64 / size).max(y * 64 / size + 1));
                let mut acc = [0u32; 4];
                let mut n = 0u32;
                for sy in y0..y1.min(64) {
                    for sx in x0..x1.min(64) {
                        let i = (sy * 64 + sx) * 4;
                        for c in 0..4 {
                            acc[c] += ICON_RGBA_64[i + c] as u32;
                        }
                        n += 1;
                    }
                }
                let n = n.max(1);
                let (mut r, mut g, mut b) =
                    ((acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8);
                if dark_taskbar {
                    (r, g, b) = (255 - r, 255 - g, 255 - b);
                }
                let o = (y * size + x) * 4;
                bgra[o..o + 4].copy_from_slice(&[b, g, r, (acc[3] / n) as u8]);
            }
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let hdc = GetDC(None);
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        ReleaseDC(None, hdc);
        let Ok(color) = color else {
            return HICON::default();
        };
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
        }
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, None);
        let info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(color);
        let _ = DeleteObject(mask);
        icon
    }
}

fn taskbar_is_dark() -> bool {
    let mut v = 1u32;
    let mut size = 4u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut size),
        )
        .is_ok()
    };
    !ok || v == 0
}

fn fill_tip(dst: &mut [u16; 128], text: &str) {
    for (i, c) in text.encode_utf16().take(127).enumerate() {
        dst[i] = c;
    }
}

fn tray_data(hwnd: HWND, icon: HICON, cfg: &Config) -> NOTIFYICONDATAW {
    let s = strings(cfg.language);
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    fill_tip(
        &mut nid.szTip,
        &s.tray_tip.replace("{n}", &cfg.idle_minutes.to_string()),
    );
    nid
}

/// Adds (or, if it already exists, refreshes) the tray icon. False while the taskbar is not
/// ready -- typical right after sign-in when the Run key starts us before Explorer.
fn add_tray_icon(hwnd: HWND, st: &WatchState) -> bool {
    unsafe {
        let mut nid = tray_data(hwnd, st.icon, &st.cfg);
        // NIM_ADD can report failure after a timeout although the icon was added; NIM_MODIFY
        // succeeding means it is there.
        let ok = Shell_NotifyIconW(NIM_ADD, &nid).as_bool()
            || Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool();
        if ok {
            nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
        }
        ok
    }
}

/// Keep trying every 2 s (up to ~5 min) until the taskbar accepts the icon; "TaskbarCreated"
/// covers an Explorer that starts later or restarts.
fn ensure_tray_icon(hwnd: HWND) {
    let done = STATE.with(|s| {
        let Ok(mut g) = s.try_borrow_mut() else {
            return false;
        };
        let Some(st) = g.as_mut() else { return true };
        if !st.tray_added {
            st.tray_added = add_tray_icon(hwnd, st);
            st.tray_retries += 1;
        }
        st.tray_added || st.tray_retries >= 150
    });
    unsafe {
        if done {
            let _ = KillTimer(hwnd, TRAY_TIMER_ID);
        } else {
            SetTimer(hwnd, TRAY_TIMER_ID, 2_000, None);
        }
    }
}

fn show_menu(hwnd: HWND) {
    let lang = STATE.with(|s| {
        s.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|st| st.cfg.language))
    });
    let Some(lang) = lang else { return };
    let s = strings(lang);
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, ID_START, &HSTRING::from(s.tray_start));
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            ID_SETTINGS,
            &HSTRING::from(s.tray_settings),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, &HSTRING::from(s.tray_exit));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when clicking elsewhere (documented TrackPopupMenu quirk).
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        if cmd.0 != 0 {
            let _ = PostMessageW(hwnd, WM_COMMAND, WPARAM(cmd.0 as usize), LPARAM(0));
        }
    }
}

fn open_settings() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe).arg("/c").spawn();
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_created = TASKBAR_CREATED.with(|c| c.get());
    let config_changed = CONFIG_CHANGED.with(|c| c.get());
    match msg {
        WM_TIMER if wparam.0 == TIMER_ID => {
            on_timer(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TRAY_TIMER_ID => {
            ensure_tray_icon(hwnd);
            LRESULT(0)
        }
        WM_TRAY => {
            // NOTIFYICON_VERSION_4: event in LOWORD(lParam)
            match (lparam.0 as u32) & 0xFFFF {
                WM_CONTEXTMENU => show_menu(hwnd),
                WM_LBUTTONDBLCLK => open_settings(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            match wparam.0 & 0xFFFF {
                ID_START => STATE.with(|s| {
                    if let Ok(mut g) = s.try_borrow_mut() {
                        if let Some(st) = g.as_mut() {
                            spawn_saver(st);
                        }
                    }
                }),
                ID_SETTINGS => open_settings(),
                ID_EXIT => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_ID);
            let _ = KillTimer(hwnd, TRAY_TIMER_ID);
            STATE.with(|s| {
                if let Ok(g) = s.try_borrow() {
                    if let Some(st) = g.as_ref() {
                        let nid = tray_data(hwnd, st.icon, &st.cfg);
                        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                    }
                }
            });
            PostQuitMessage(0);
            LRESULT(0)
        }
        m if m == config_changed && m != 0 => {
            // Settings saved: reload and reschedule right away (on_timer does both).
            on_timer(hwnd);
            LRESULT(0)
        }
        m if m == taskbar_created && m != 0 => {
            // Explorer (re)started: (re-)add the icon, retrying if it is not ready yet.
            STATE.with(|s| {
                if let Ok(mut g) = s.try_borrow_mut() {
                    if let Some(st) = g.as_mut() {
                        st.tray_added = false;
                        st.tray_retries = 0;
                    }
                }
            });
            ensure_tray_icon(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Entry point for `/watch`.
pub fn run_watcher() -> Result<(), String> {
    unsafe {
        // Single instance per session. The handle is intentionally kept until process exit.
        let mutex: HANDLE =
            CreateMutexW(None, true, WATCHER_MUTEX).map_err(|e| format!("CreateMutexW: {e}"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = windows::Win32::Foundation::CloseHandle(mutex);
            return Ok(());
        }
        let cfg = Config::load();
        if !cfg.idle_watch_enabled {
            return Ok(());
        }
        // Repair the Run value on every start: older builds pointed it at the .scr itself,
        // which Explorer starts as `/S` (screensaver once, no watcher) at sign-in.
        if let Some(scr) = installed_scr() {
            let _ = register_run_value(&scr);
        }

        let hinstance = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let class_name = WATCHER_CLASS;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);
        // A normal (never shown) top-level window: message-only windows miss "TaskbarCreated".
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("Bad Apple!! rs watcher"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))?;

        let st = WatchState {
            hwnd,
            cfg_mtime: std::fs::metadata(Config::config_path())
                .and_then(|m| m.modified())
                .ok(),
            cfg,
            arm: Arm::default(),
            saver: None,
            icon: make_tray_icon(taskbar_is_dark()),
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            started_tick: now_tick(),
            tray_added: false,
            tray_retries: 0,
        };
        TASKBAR_CREATED.with(|c| c.set(st.taskbar_created));
        CONFIG_CHANGED.with(|c| c.set(config_changed_msg()));
        STATE.with(|s| *s.borrow_mut() = Some(st));
        ensure_tray_icon(hwnd);
        schedule(hwnd, 1_000);
        enter_efficiency_mode();
        // Start-up (window class, icon, registry, ...) touched pages it will not need again:
        // hand them back to the OS so the resident footprint stays small.
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        STATE.with(|s| {
            if let Some(st) = s.borrow_mut().take() {
                if !st.icon.is_invalid() {
                    let _ = DestroyIcon(st.icon);
                }
            }
        });
        let _ = windows::Win32::Foundation::CloseHandle(mutex);
    }
    Ok(())
}
