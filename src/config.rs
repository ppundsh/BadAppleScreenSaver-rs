use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackgroundMode {
    Blur,
    LiquidGlass,
    Transparent,
    Solid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    ZhTw,
    En,
    Ja,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OuterFillMode {
    Auto,
    Solid,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScaleMode {
    Fit,
    Fill,
    Stretch,
    Original,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub background_mode: BackgroundMode,
    pub blur_radius: u32,
    pub glass_strength: f32,
    pub bg_dim_opacity: f32,
    pub invert_silhouette: bool,
    pub foreground_color: [u8; 3],
    pub solid_bg_color: [u8; 3],
    pub scale_mode: ScaleMode,
    pub use_16_9: bool,
    pub outer_fill_mode: OuterFillMode,
    pub outer_fill_color: [u8; 3],
    pub all_monitors: bool,
    pub show_fps: bool,
    pub audio_enabled: bool,
    pub audio_volume: f32,
    pub custom_audio_path: Option<String>,
    pub custom_video_path: Option<String>,
    pub language: Language,
    /// Idle-watcher mode (tray icon, started at sign-in): the app detects idleness itself and
    /// starts `/s --watcher` on the normal desktop, so the real desktop can be captured.
    /// (A screensaver started by Windows 8+ runs on the isolated `Screen-saver` desktop.)
    pub idle_watch_enabled: bool,
    /// Minutes without input before the watcher starts the screensaver (1..=240).
    pub idle_minutes: u32,
    /// Lock the workstation when a watcher-started screensaver is dismissed.
    pub lock_on_exit: bool,
    /// Turn the display off this many minutes after the screensaver starts (0 = never).
    pub display_off_minutes: u32,
    /// Lock-on-exit mode: also lock when any USB / external device is plugged in (input devices
    /// such as keyboards always lock). Entering protection means the PC is meant to be locked.
    pub lock_on_device_change: bool,
    /// Lock-on-exit mode: lock when another program's window or a notification appears above
    /// the protected screen. Off: such windows are pushed back below the saver instead.
    pub lock_on_popup: bool,
    /// Settings window: navigation rail collapsed to icons (remembered between sessions).
    pub sidebar_collapsed: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            background_mode: BackgroundMode::Blur,
            blur_radius: 24,
            glass_strength: 1.0,
            bg_dim_opacity: 0.25,
            invert_silhouette: false,
            foreground_color: [0, 0, 0],
            solid_bg_color: [255, 255, 255],
            scale_mode: ScaleMode::Fit,
            use_16_9: true,
            outer_fill_mode: OuterFillMode::Auto,
            outer_fill_color: [0, 0, 0],
            all_monitors: true,
            show_fps: false,
            audio_enabled: false,
            audio_volume: 0.8,
            custom_audio_path: None,
            custom_video_path: None,
            language: Language::ZhTw,
            idle_watch_enabled: false,
            idle_minutes: 10,
            lock_on_exit: true,
            display_off_minutes: 0,
            lock_on_device_change: true,
            lock_on_popup: true,
            sidebar_collapsed: false,
        }
    }
}

/// Rejects config-supplied media paths that are not plain local/UNC file paths:
/// control characters, over-long strings, Win32 device namespaces (`\\.\`, `\\?\`),
/// URL schemes (Media Foundation would happily open `http://...`) and NTFS ADS (`file:stream`).
pub fn is_safe_media_path(p: &str) -> bool {
    if p.is_empty() || p.len() > 1024 || p.chars().any(|c| c.is_control()) {
        return false;
    }
    let norm = p.replace('/', "\\");
    if norm.starts_with("\\\\.\\") || norm.starts_with("\\\\?\\") || norm.starts_with("\\??\\") {
        return false;
    }
    if p.contains("://") {
        return false;
    }
    // A colon is only allowed as the drive separator ("C:\...").
    let colon_ok = match p.find(':') {
        None => true,
        Some(1) => p.as_bytes()[0].is_ascii_alphabetic() && !p[2..].contains(':'),
        Some(_) => false,
    };
    colon_ok
}

impl Config {
    pub fn config_path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("BadAppleScreenSaver-rs").join("config.json")
    }

    pub fn sanitize(&mut self) {
        self.blur_radius = self.blur_radius.min(60);
        self.idle_minutes = self.idle_minutes.clamp(1, 240);
        self.display_off_minutes = self.display_off_minutes.min(240);
        self.glass_strength = if self.glass_strength.is_finite() {
            self.glass_strength.clamp(0.0, 2.0)
        } else {
            1.0
        };
        self.bg_dim_opacity = if self.bg_dim_opacity.is_finite() {
            self.bg_dim_opacity.clamp(0.0, 0.95)
        } else {
            0.25
        };
        for p in [&mut self.custom_audio_path, &mut self.custom_video_path] {
            if p.as_deref().map(|s| !is_safe_media_path(s)).unwrap_or(false) {
                *p = None;
            }
        }
        self.audio_volume = if self.audio_volume.is_finite() {
            self.audio_volume.clamp(0.0, 1.0)
        } else {
            0.8
        };
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(data) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<Config>(&data) {
                cfg.sanitize();
                return cfg;
            }
        }
        Self::default()
    }

    /// Persists only the sidebar state, without saving other edits that are still pending in
    /// the settings window (those are written by Apply / Save).
    pub fn save_sidebar_collapsed(collapsed: bool) -> Result<(), String> {
        let mut on_disk = Self::load();
        if on_disk.sidebar_collapsed == collapsed {
            return Ok(());
        }
        on_disk.sidebar_collapsed = collapsed;
        on_disk.save()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
        }
        let mut clean = self.clone();
        clean.sanitize();
        let json = serde_json::to_string_pretty(&clean)
            .map_err(|e| format!("Failed to serialize: {e}"))?;
        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, &json).map_err(|e| format!("Failed to write temp config: {e}"))?;
        if fs::rename(&tmp_path, &path).is_err() {
            let _ = fs::remove_file(&tmp_path);
            fs::write(&path, &json).map_err(|e| format!("Failed to write config: {e}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip() {
        let cfg = Config::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.blur_radius, cfg.blur_radius);
        assert_eq!(parsed.background_mode, BackgroundMode::Blur);
    }

    #[test]
    fn media_path_filter() {
        assert!(is_safe_media_path(r"C:\Videos\a.mp4"));
        assert!(is_safe_media_path(r"\\nas\share\a.mp4"));
        for bad in [
            "",
            "http://evil/x.mp4",
            r"\\.\PhysicalDrive0",
            r"\\?\C:\a.mp4",
            r"C:\a.mp4:evil",
            "C:\\a\u{0}.mp4",
        ] {
            assert!(!is_safe_media_path(bad), "{bad}");
        }
        let mut c = Config { custom_video_path: Some("https://x/y".into()), ..Config::default() };
        c.sanitize();
        assert!(c.custom_video_path.is_none());
    }
}
