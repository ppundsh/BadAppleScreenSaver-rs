// GUI subsystem for the real binary only: test builds need a console so `cargo test` output
// (and failures) are visible.
#![cfg_attr(not(test), windows_subsystem = "windows")]

#[cfg(test)]
mod adversarial_tests;
mod audio;
mod blur;
mod config;
mod desktop_env;
mod glass;
mod i18n;
mod idle;
mod media;
mod screensaver;
mod settings_ui;
mod update;
mod wallpaper;
mod watcher;

use config::Config;
use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

enum Mode {
    /// `from_watcher`: `/s --watcher`, started by the idle watcher or the tray menu.
    Screensaver { from_watcher: bool },
    /// `/watch`: idle watcher with tray icon.
    Watch,
    Config,
    Preview(isize),
}

fn parse_args() -> Mode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Mode::Config;
    }

    if args[0].len() > 64 {
        return Mode::Config;
    }
    let first = args[0].trim().to_ascii_lowercase();
    if first == "/s" || first == "-s" {
        Mode::Screensaver {
            from_watcher: args.iter().skip(1).any(|a| a.eq_ignore_ascii_case("--watcher")),
        }
    } else if first == "/watch" || first == "-watch" {
        Mode::Watch
    } else if first.starts_with("/c") || first.starts_with("-c") {
        Mode::Config
    } else if first.starts_with("/p") || first.starts_with("-p") {
        let hwnd_str = if let Some(rest) = first.strip_prefix("/p:").or_else(|| first.strip_prefix("-p:")) {
            rest.to_string()
        } else {
            args.get(1).cloned().unwrap_or_default()
        };
        if let Ok(val) = hwnd_str.trim().parse::<isize>() {
            Mode::Preview(val)
        } else {
            Mode::Config
        }
    } else {
        Mode::Config
    }
}

fn main() {
    unsafe {
        // Binary-planting hardening for runtime LoadLibrary calls (MF, audio, WinHTTP, OLE):
        // only System32 is searched. Static imports are covered by /DEPENDENTLOADFLAG in build.rs.
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // Elevated self-update helper (launched by the settings UI via UAC). Handled before any
    // config/UI work; it only writes to this binary's own path after re-verifying SHA-256.
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.first().map(|a| a == "--apply-update").unwrap_or(false) {
        std::process::exit(update::run_apply_helper(&raw_args[1..]));
    }
    // CI / release self-check: verify a staged release folder (manifest signature with the
    // embedded key, version == this build, SHA-256 + size of the .scr). Never writes anything.
    if raw_args.first().map(|a| a == "--verify-update").unwrap_or(false) {
        std::process::exit(update::run_verify_release(&raw_args[1..]));
    }

    let cfg = Config::load();
    let res = match parse_args() {
        Mode::Screensaver { from_watcher } => screensaver::run_fullscreen(&cfg, from_watcher),
        Mode::Watch => watcher::run_watcher(),
        Mode::Config => settings_ui::run_settings(),
        Mode::Preview(hwnd) => screensaver::run_preview(hwnd, &cfg),
    };

    if let Err(e) = res {
        eprintln!("Error: {e}");
    }
}
