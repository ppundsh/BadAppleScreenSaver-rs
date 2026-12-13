//! Pure decision logic for the idle watcher (`/watch`) — no Win32, unit- and fuzz-tested.

/// Reasons not to start the screensaver even though the user is idle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Suppress {
    /// Some app asked to keep the display on (video playback, presentation): ES_DISPLAY_REQUIRED.
    pub display_required: bool,
    /// Full-screen app / D3D full screen / presentation mode / quiet time
    /// (`SHQueryUserNotificationState` != QUNS_ACCEPTS_NOTIFICATIONS).
    pub busy: bool,
    /// The input desktop is not the user's `Default` desktop (locked, UAC prompt, Ctrl+Alt+Del).
    pub not_on_user_desktop: bool,
    /// Windows' own screensaver is currently running.
    pub windows_saver_running: bool,
}

impl Suppress {
    pub fn any(&self) -> bool {
        self.display_required || self.busy || self.not_on_user_desktop || self.windows_saver_running
    }
}

/// Milliseconds since the last input, robust to the 49.7-day `GetTickCount` wrap-around.
pub fn idle_ms(now_tick: u32, last_input_tick: u32) -> u64 {
    now_tick.wrapping_sub(last_input_tick) as u64
}

/// Idle time as the watcher should see it: never longer than the watcher has been running.
/// At sign-in there may be no input since boot (Windows Hello, auto-logon, input on the
/// logon desktop is not counted), so the raw value can already exceed the threshold and the
/// saver would start -- and lock -- right after logging in.
pub fn effective_idle_ms(now_tick: u32, last_input_tick: u32, started_tick: u32) -> u64 {
    idle_ms(now_tick, last_input_tick).min(now_tick.wrapping_sub(started_tick) as u64)
}

/// Watcher state machine. After the screensaver ran, the watcher stays *disarmed* until new
/// input arrives (otherwise it would restart the screensaver immediately after it exits).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arm {
    pub armed: bool,
    /// `last_input_tick` observed when the screensaver was launched.
    pub launch_input_tick: u32,
}

impl Default for Arm {
    fn default() -> Self {
        Self {
            armed: true,
            launch_input_tick: 0,
        }
    }
}

impl Arm {
    /// Re-arm once the user has produced input after the last launch.
    pub fn observe_input(&mut self, last_input_tick: u32) {
        if !self.armed && last_input_tick != self.launch_input_tick {
            self.armed = true;
        }
    }
    pub fn launched(&mut self, last_input_tick: u32) {
        self.armed = false;
        self.launch_input_tick = last_input_tick;
    }
}

/// Should the watcher start the screensaver now?
pub fn should_trigger(
    idle_ms: u64,
    idle_minutes: u32,
    arm: &Arm,
    saver_running: bool,
    sup: &Suppress,
) -> bool {
    let threshold = idle_minutes.clamp(1, 240) as u64 * 60_000;
    arm.armed && !saver_running && !sup.any() && idle_ms >= threshold
}

/// Absolute local or UNC path without quotes or control characters (safe inside "...").
fn safe_abs_path(p: &str, ext: &str) -> bool {
    let ok_len = !p.is_empty() && p.len() <= 1024;
    let no_bad = !p.chars().any(|c| c == '"' || c.is_control());
    let b = p.as_bytes();
    let abs = (b.len() > 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/'))
        || p.starts_with("\\\\");
    let has_ext = p.len() > ext.len()
        && p
            .get(p.len() - ext.len()..)
            .is_some_and(|t| t.eq_ignore_ascii_case(ext));
    ok_len && no_bad && abs && has_ext
}

/// `HKCU\...\Run` value: `"<autostart helper .exe>" "<.scr>"`. Never the `.scr` itself:
/// Explorer starts Run entries via ShellExecute and the `scrfile` association (`"%1" /S`)
/// would drop `/watch` and start the screensaver instead of the watcher at every sign-in.
/// Both paths must be absolute and quote-free, so nothing can be injected.
pub fn run_key_command(helper_exe: &str, scr: &str) -> Option<String> {
    (safe_abs_path(helper_exe, ".exe") && safe_abs_path(scr, ".scr"))
        .then(|| format!("\"{helper_exe}\" \"{scr}\""))
}

/// Seconds after start at which the display should be turned off (`None` = never).
pub fn display_off_after_secs(minutes: u32) -> Option<f64> {
    (minutes > 0).then(|| minutes.min(240) as f64 * 60.0)
}

/// Z-order guard of the protected saver: true when a window above the saver was not there when
/// protection started (the baseline holds system overlays that were already above it).
pub fn has_new_window(above: &[isize], baseline: &[isize]) -> bool {
    above.iter().any(|h| !baseline.contains(h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_rules() {
        let arm = Arm::default();
        let none = Suppress::default();
        assert!(!should_trigger(59_999, 1, &arm, false, &none));
        assert!(should_trigger(60_000, 1, &arm, false, &none));
        assert!(
            !should_trigger(60_000, 1, &arm, true, &none),
            "already running"
        );
        for s in [
            Suppress {
                display_required: true,
                ..none
            },
            Suppress { busy: true, ..none },
            Suppress {
                not_on_user_desktop: true,
                ..none
            },
            Suppress {
                windows_saver_running: true,
                ..none
            },
        ] {
            assert!(!should_trigger(10 * 60_000, 1, &arm, false, &s), "{s:?}");
        }
        // 0 minutes is clamped to 1
        assert!(!should_trigger(30_000, 0, &arm, false, &none));
    }

    #[test]
    fn rearm_requires_new_input() {
        let mut arm = Arm::default();
        arm.launched(1000);
        assert!(!should_trigger(
            u64::MAX,
            1,
            &arm,
            false,
            &Suppress::default()
        ));
        arm.observe_input(1000);
        assert!(!arm.armed, "same input tick must not re-arm");
        arm.observe_input(1001);
        assert!(arm.armed);
    }

    #[test]
    fn tick_wraparound() {
        assert_eq!(idle_ms(5, u32::MAX - 4), 10);
        assert_eq!(idle_ms(100, 40), 60);
    }

    #[test]
    fn run_key_quoting() {
        let helper = r"C:\Users\a b\AppData\Local\BadAppleScreenSaver-rs\BadAppleScreenSaver-rs-autostart.exe";
        assert_eq!(
            run_key_command(helper, r"C:\Windows\System32\BadAppleScreenSaver-rs.scr").as_deref(),
            Some(
                r#""C:\Users\a b\AppData\Local\BadAppleScreenSaver-rs\BadAppleScreenSaver-rs-autostart.exe" "C:\Windows\System32\BadAppleScreenSaver-rs.scr""#
            )
        );
        assert!(run_key_command(helper, r"\\nas\share\a.SCR").is_some());
        for bad in [
            "",
            "a.scr",
            r#"C:\a" /evil.scr"#,
            "C:\\a\u{0}.scr",
            r"C:\dir\",
            "relative\\x.scr",
            r"C:\x.exe",
            "C:\\x.sc\u{e9}",
        ] {
            assert!(run_key_command(helper, bad).is_none(), "{bad:?}");
        }
        // The helper must be an .exe (a .scr would hit the association problem again).
        assert!(run_key_command(r"C:\a\x.scr", r"C:\b\y.scr").is_none());
    }

    #[test]
    fn display_off() {
        assert_eq!(display_off_after_secs(0), None);
        assert_eq!(display_off_after_secs(5), Some(300.0));
        assert_eq!(display_off_after_secs(10_000), Some(240.0 * 60.0));
    }
}

// ---------------------------------------------------------------------------
// Device arrival while the protected screensaver runs (lock-on-exit mode)

/// What kind of device interface just arrived (`WM_DEVICECHANGE` / `DBT_DEVICEARRIVAL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    /// Keyboards, mice, any HID (incl. BadUSB / Rubber Ducky "keyboards", game pads).
    Input,
    /// Monitors, display adapters and HDMI/DP audio endpoints: these re-enumerate when the
    /// display sleeps or wakes, so they must never trigger a lock on their own.
    Ignore,
    /// Everything else: USB devices, storage volumes, phones, Bluetooth, ...
    Other,
}

const GUID_DEVINTERFACE_HID: u128 = 0x4D1E55B2_F16F_11CF_88CB_001111000030;
const GUID_DEVINTERFACE_KEYBOARD: u128 = 0x884B96C3_56EF_11D1_BC8C_00A0C91405DD;
const GUID_DEVINTERFACE_MOUSE: u128 = 0x378DE44C_56EF_11D1_BC8C_00A0C91405DD;
const IGNORED: [u128; 8] = [
    0xE6F07B5F_EE97_4A90_B076_33F57BF4EAA7, // GUID_DEVINTERFACE_MONITOR
    0x5B45201D_F2F2_4F3B_85BB_30FF1F953599, // GUID_DEVINTERFACE_DISPLAY_ADAPTER
    0x1AD9E4F0_F88D_4360_BAB9_4C2D55E564CD, // GUID_DEVINTERFACE_VIDEO_OUTPUT_ARRIVAL
    0x6994AD04_93EF_11D0_A3CC_00A0C9223196, // KSCATEGORY_AUDIO
    0x65E8773E_8F56_11D0_A3B9_00A0C9223196, // KSCATEGORY_RENDER
    0xEB115FFC_10C8_4964_831D_6DCB02E6F23F, // KSCATEGORY_REALTIME
    0xE6327CAD_DCEC_4949_AE8A_991E976A79D2, // DEVINTERFACE_AUDIO_RENDER
    0x2EEF81BE_33FA_4800_9670_1CD474972C3F, // DEVINTERFACE_AUDIO_CAPTURE
];

/// Classifies a device-interface class GUID (as `GUID::to_u128()`).
pub fn classify_interface(class_guid: u128) -> DeviceKind {
    match class_guid {
        GUID_DEVINTERFACE_HID | GUID_DEVINTERFACE_KEYBOARD | GUID_DEVINTERFACE_MOUSE => {
            DeviceKind::Input
        }
        g if IGNORED.contains(&g) => DeviceKind::Ignore,
        _ => DeviceKind::Other,
    }
}

/// Lock policy for a device arrival: input devices always lock (BadUSB defence); other devices
/// lock when `lock_on_any_device` is on (default); display/audio re-enumeration never does.
pub fn arrival_should_lock(kind: DeviceKind, lock_on_any_device: bool) -> bool {
    match kind {
        DeviceKind::Input => true,
        DeviceKind::Ignore => false,
        DeviceKind::Other => lock_on_any_device,
    }
}

#[cfg(test)]
mod device_tests {
    use super::*;

    #[test]
    fn device_policy() {
        assert_eq!(classify_interface(GUID_DEVINTERFACE_HID), DeviceKind::Input);
        assert_eq!(
            classify_interface(GUID_DEVINTERFACE_KEYBOARD),
            DeviceKind::Input
        );
        assert_eq!(
            classify_interface(GUID_DEVINTERFACE_MOUSE),
            DeviceKind::Input
        );
        assert_eq!(
            classify_interface(0xE6F07B5F_EE97_4A90_B076_33F57BF4EAA7),
            DeviceKind::Ignore
        );
        // GUID_DEVINTERFACE_USB_DEVICE / GUID_DEVINTERFACE_VOLUME
        assert_eq!(
            classify_interface(0xA5DCBF10_6530_11D2_901F_00C04FB951ED),
            DeviceKind::Other
        );
        assert_eq!(
            classify_interface(0x53F5630D_B6BF_11D0_94F2_00A0C91EFB8B),
            DeviceKind::Other
        );

        assert!(
            arrival_should_lock(DeviceKind::Input, false),
            "input devices always lock"
        );
        assert!(arrival_should_lock(DeviceKind::Other, true));
        assert!(!arrival_should_lock(DeviceKind::Other, false));
        assert!(
            !arrival_should_lock(DeviceKind::Ignore, true),
            "display sleep must not lock"
        );
    }
}

// ---------------------------------------------------------------------------
// Watcher wake-up scheduling (instead of polling every second)

/// Milliseconds until the watcher should look again. Idle time only grows while the user is
/// away, and any input only pushes the trigger *later*, so sleeping for the remaining time can
/// never miss a trigger. Capped at 60 s so config / state changes are still picked up.
pub fn next_check_ms(
    idle_ms: u64,
    idle_minutes: u32,
    armed: bool,
    saver_running: bool,
    suppressed: bool,
) -> u32 {
    if saver_running {
        return 5_000; // only need to notice when it exits
    }
    if !armed {
        return 3_000; // waiting for new input after a run
    }
    let threshold = idle_minutes.clamp(1, 240) as u64 * 60_000;
    if idle_ms >= threshold {
        // Due but suppressed (video, full screen, locked): re-check now and then.
        return if suppressed { 15_000 } else { 1_000 };
    }
    (threshold - idle_ms).clamp(1_000, 60_000) as u32
}

#[cfg(test)]
mod schedule_tests {
    use super::*;

    #[test]
    fn schedule() {
        // 10 min threshold, user just left: sleep the max (60 s), not 1 s.
        assert_eq!(next_check_ms(0, 10, true, false, false), 60_000);
        // 20 s before the threshold: wake exactly then.
        assert_eq!(
            next_check_ms(10 * 60_000 - 20_000, 10, true, false, false),
            20_000
        );
        // never below 1 s
        assert_eq!(
            next_check_ms(10 * 60_000 - 10, 10, true, false, false),
            1_000
        );
        assert_eq!(next_check_ms(10 * 60_000, 10, true, false, true), 15_000);
        assert_eq!(next_check_ms(0, 10, false, false, false), 3_000);
        assert_eq!(next_check_ms(0, 10, true, true, false), 5_000);
    }

    #[test]
    fn sleeping_never_skips_a_trigger() {
        // Simulate a user who leaves at t=0 and never comes back: the first wake-up at or after
        // the threshold must happen within 1 s of it.
        for minutes in [1u32, 2, 5, 10, 60, 240] {
            let threshold = minutes as u64 * 60_000;
            let mut t = 0u64;
            loop {
                let d = next_check_ms(t, minutes, true, false, false) as u64;
                if t >= threshold {
                    break;
                }
                t += d;
            }
            assert!(
                t - threshold <= 1_000,
                "{minutes} min: woke {} ms late",
                t - threshold
            );
        }
    }

    #[test]
    fn zorder_guard_only_reacts_to_new_windows() {
        assert!(!has_new_window(&[], &[]));
        assert!(!has_new_window(&[10, 20], &[20, 10, 30]));
        assert!(has_new_window(&[10, 40], &[10, 20]));
        assert!(has_new_window(&[5], &[]));
    }

    #[test]
    fn idle_never_exceeds_watcher_uptime() {
        // Signed in without input since boot: 10 min "idle", watcher started 5 s ago.
        let now = 700_000u32;
        assert_eq!(effective_idle_ms(now, 100_000, now - 5_000), 5_000);
        // Normal case: recent input wins.
        assert_eq!(effective_idle_ms(now, now - 2_000, now - 60_000), 2_000);
        // Tick wrap-around (49.7 days).
        assert_eq!(effective_idle_ms(1_000, u32::MAX - 999, u32::MAX - 4_999), 2_000);
        let arm = Arm::default();
        let sup = Suppress::default();
        assert!(!should_trigger(effective_idle_ms(now, 0, now - 5_000), 1, &arm, false, &sup));
    }
}
