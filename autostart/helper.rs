//! BadAppleScreenSaver-rs-autostart.exe -- tiny sign-in launcher for the idle watcher.
//!
//! Why it exists: Explorer starts `HKCU\...\Run` entries through ShellExecute. For a `.scr`
//! file that applies the `scrfile` association, `"%1" /S`, which *drops our `/watch` argument*:
//! the screensaver would start once at sign-in (no tray, no lock) instead of the watcher.
//! An `.exe` is started with its arguments intact, so the Run value points here and this
//! program starts `"<scr>" /watch` with CreateProcess (std::process::Command), which does not
//! go through file associations.
//!
//! Compiled by build.rs with plain rustc (std only) and embedded in the main binary, which
//! writes it to %LOCALAPPDATA%\BadAppleScreenSaver-rs\ when idle detection is enabled.
//! Usage: BadAppleScreenSaver-rs-autostart.exe "<absolute path to BadAppleScreenSaver-rs.scr>"
#![windows_subsystem = "windows"]

use std::path::Path;
use std::process::{exit, Command};

fn main() {
    let mut args = std::env::args_os().skip(1);
    let (Some(scr), None) = (args.next(), args.next()) else {
        exit(2)
    };
    let p = Path::new(&scr);
    let is_scr = p
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("scr"));
    if !p.is_absolute() || !is_scr || !p.is_file() {
        exit(3)
    }
    if Command::new(p).arg("/watch").spawn().is_err() {
        exit(4)
    }
}
