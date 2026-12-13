# CLAUDE.md — Bad Apple!! rs (BadAppleScreenSaver-rs)

Guidance for Claude (and humans) working in this repository. Keep it current when you change
architecture, build steps or security-relevant behaviour.

## What this is

A native 64-bit Rust Windows 11 screensaver (`.scr` = renamed `.exe`). Single binary, embeds two
MP4s (16:9 / 4:3) and an MP3 via `include_bytes!` (~85 MB). Sibling project of
**CBXShell-RS** (`github.com/ppundsh/CBXShell-RS`); UI language, security conventions and the
adversarial-test approach are deliberately aligned with it (see "Alignment with CBXShell-RS").

- Language: Rust 2021, Windows-only (`windows` 0.58, `eframe/egui` 0.29, `rodio` 0.20).
- License: GPL-3.0-or-later (code). Bundled media is **not** GPL — see README.
- UI strings: 繁體中文 (default), English, 日本語 — all three must be kept in sync.

## Process modes (`src/main.rs`)

| Args | Mode | Network | Notes |
| --- | --- | --- | --- |
| `/s` | full-screen screensaver | **never** | `screensaver::run_fullscreen`; started by Windows on idle |
| `/s --watcher` | same, started by the idle watcher / tray "Enter protection" | **never** | runs on `Default`: real capture + lock-on-exit hardening |
| `/watch` | idle watcher + tray icon | **never** | single instance (`Local\BadAppleScreenSaver-rs.watcher`); exits when disabled in config |
| `/p <HWND>` / `/p:<HWND>` | preview inside Control Panel | **never** | HWND validated with `IsWindow` |
| `/c`, none, unknown | settings UI (egui) | update check only | `settings_ui::run_settings` |
| `--apply-update <staged-dir>` | elevated self-update helper | never | handled **before** config load; trusts nothing from argv |
| `--verify-update <dir>` | release self-check (CI) | never | verifies manifest signature with the embedded key; exit 0 = OK |

`main()` first calls `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` — keep it first.

## Source map

| File | Responsibility |
| --- | --- |
| `src/main.rs` | arg parsing, DLL-search hardening, mode dispatch |
| `src/config.rs` | `config.json` in `%APPDATA%\BadAppleScreenSaver-rs\`, `sanitize()`, `is_safe_media_path()` |
| `src/media.rs` | Media Foundation `IMFSourceReader` → NV12 Y plane = silhouette mask; 16-frame lookahead; extracts embedded MP4 to `%LOCALAPPDATA%\BadAppleScreenSaver-rs\` (FNV-checked) |
| `src/screensaver.rs` | windows per monitor, layout/bilinear maps, compositing, outer fill, input-to-exit |
| `src/desktop_env.rs` | thread / input desktop names (`Default`, `Screen-saver`, Winlogon), `LockWorkStation`, wallpaper load (registry + WIC, downscaled) |
| `src/idle.rs` | pure watcher logic: `should_trigger`, re-arm after a run, tick wrap-around, quoted `Run` command, display-off timing (tested) |
| `src/watcher.rs` | `/watch`: hidden window + tray (`Shell_NotifyIconW` v4, menu 進入保護/設定/退出, TaskbarCreated), 1 s timer, suppression (ES_DISPLAY_REQUIRED, `SHQueryUserNotificationState`, input desktop, Windows saver running), HKCU `Run` autostart, disable Windows saver |
| `src/wallpaper.rs` | pure wallpaper layout (Fill/Fit/Stretch/Center/Tile/Span) + blank-capture heuristic (tested) |
| `src/blur.rs` | desktop capture (GDI `BitBlt`), downsample + 3-pass box blur + bilinear upsample, dim |
| `src/glass.rs` | **Liquid Glass** refraction field (pure, tested) |
| `src/audio.rs` | rodio playback (embedded MP3 or custom file) |
| `src/update/logic.rs` | pure updater logic: `Version`, URL allow-list, release-JSON validation, SHA-256, base64, minisign key parsing + `verify_manifest`, PE sniff |
| `src/update/approval.rs` | **YubiKey (OpenPGP) release approval**: statement `badapple-rs-release\nversion=\nsha256=\n`, `release-approvers.pub` parser, OpenPGP v4 Ed25519 signature parser (legacy EdDSA 22 / Ed25519 27, SHA-256/512, binary-document only), `verify_approval` via `ed25519-compact`, SHA-512 |
| `src/update/mod.rs` | WinHTTP client (manual redirects), download/verify/stage, apply (rename-then-write, UAC helper), `--verify-update` |
| `src/update/testdata/` | minisign fixtures signed with a throw-away **test** key (never trusted by `assets/updater.pub`) |
| `assets/updater.pub` | trusted minisign public key(s), compiled in via `include_str!` |
| `assets/release-approvers.pub` | maintainer YubiKey approver key(s) (`openpgp ssh-ed25519 …`, from `gpg --export-ssh-key KEYID!`), compiled in |
| `scripts/setup-gpg-signing.ps1` / `approve-release.ps1` / `.githooks/pre-push` | YubiKey signing setup, local approval + publish of the CI draft, refuse unsigned pushes (ported from CBXShell-RS) |
| `src/settings_ui.rs` | egui Fluent-style UI: custom title bar, sidebar (version • status), General / About tabs, update card, SBOM |
| `src/i18n.rs` | `Strings` struct + `ZH_TW` / `EN` / `JA` statics |
| `src/adversarial_tests.rs` | adversarial harness (`#[cfg(test)]`) |
| `scripts/adversarial-check.ps1` | full gate: tests + PE hardening + privacy + source policy + runtime hostile inputs |
| `scripts/build.ps1` | local build → `dist\`; `-Package` writes zip + update manifest, `-Sign` signs it and self-verifies |
| `scripts/uninstall.bat` | canonical uninstaller (copied to `dist/`) |

## Build / test

```powershell
.\scripts\build.ps1                    # cargo test + release build -> dist\BadAppleScreenSaver-rs.scr
.\scripts\build.ps1 -Sign              # + zip, update manifest, minisign signature, self-verify
.\scripts\adversarial-check.ps1        # run before every release / security change
cargo test --locked -- --test-threads=1   # BA_FUZZ_ITERS=n for longer fuzzing
```

Outputs: `target\release\BadAppleScreenSaver-rs.exe` (raw), `dist\BadAppleScreenSaver-rs.scr`,
`dist\uninstall.bat`, and with `-Package`/`-Sign`: `dist\BadAppleScreenSaver-rs-win64.zip`,
`dist\BadAppleScreenSaver-rs.update.json(.sig)`, `dist\SHA256SUMS.txt`.

- `build.rs` embeds icon + `app.manifest` (asInvoker, PerMonitorV2, supportedOS) and, on MSVC,
  adds `/DEPENDENTLOADFLAG:0x800` and `/PDBALTPATH:%_PDB%`. On a Windows host a resource
  compile failure is a hard error.
- Release CI (`.github/workflows/release.yml`), triggered by tag `vX.Y.Z` (must equal
  `Cargo.toml` version), has three jobs:
  1. `build` (windows, read-only, no secrets): tests with `BA_REQUIRE_UPDATER_KEY=1`, remapped
     release build, adversarial check, `build.ps1 -Package` → artifact `dist-unsigned`.
  2. `sign` (ubuntu, `environment: release`, `permissions: {}`): no checkout / no cargo; signs
     the manifest with `npx @tauri-apps/cli@2.12.5 signer sign` using secrets
     `BA_UPDATER_KEY` / `BA_UPDATER_KEY_PASSWORD`. Needs reviewer approval.
  3. `publish` (windows, `contents: write`): runs `--verify-update dist` with the built binary
     (embedded key must accept the signature), then creates the GitHub Release.
  Actions are pinned to commit SHAs; keep `TauriCli` in `build.ps1` and the workflow in sync.
- Cross-checking from Linux (no Windows std available): `cargo check --target
  x86_64-pc-windows-msvc -Zbuild-std=std,panic_abort` with `RUSTC_BOOTSTRAP=1` and the
  `rust-src` library in the sysroot works for type-checking; it cannot link or run tests.

## Updater rules (do not weaken)

1. Network only from the settings UI, on a background thread. `/s` and `/p` must stay offline
   (the adversarial script greps `screensaver.rs`, `media.rs`, `audio.rs`, `blur.rs`, `glass.rs`).
2. HTTPS via WinHTTP only; TLS 1.2/1.3; redirects followed manually (max 5) and each hop must be
   in `ALLOWED_HOSTS`. Every response has a hard size cap (`MAX_*_BYTES`).
3. Asset URLs must equal `expected_asset_url(tag, name)` exactly; tags must be strict `vX.Y.Z`;
   drafts/pre-releases are ignored.
4. **Authenticity = minisign.** Release assets: `.scr`, `BadAppleScreenSaver-rs.update.json`
   (`{"product","version","file","size","sha256"}`, `deny_unknown_fields`) and its `.sig`.
   `verify_manifest` requires: a valid prehashed Ed25519 signature (`allow_legacy = false`) by a
   key in `assets/updater.pub`; `product == "BadAppleScreenSaver-rs"`; `file` == the `.scr`
   name; `version` == release tag **and** > running version (anti-rollback); then the `.scr`
   must match the signed size + SHA-256 and be PE32+ x64. Verification happens on the in-memory
   buffer that is then written (no TOCTOU). `SHA256SUMS.txt` is published for humans only.
5. The elevated helper (`--apply-update <dir>`) re-verifies everything with **its own** embedded
   keys and writes only to `current_exe()`. Never add a target path or hash to its argv.
5b. **Second signature = maintainer YubiKey approval** (`approval.rs`, same scheme as
   CBXShell-RS). Release asset `BadAppleScreenSaver-rs.approval.asc`: detached, armored,
   binary-mode (`sig type 0x00`) OpenPGP v4 Ed25519 signature over the exact statement rebuilt
   from the signed version + SHA-256 of the downloaded `.scr`. Required whenever
   `assets/release-approvers.pub` lists a key (download, the elevated helper and
   `--verify-update --approval`). CI publishes only a **draft** (invisible to `releases/latest`);
   `scripts\approve-release.ps1` signs on the maintainer's machine and publishes. CI also refuses
   tags that are not `git tag -s` by an approver key. `release_requires_approver_key` gates CI.
6. No key in `assets/updater.pub` ⇒ check-only mode (install button hidden, UI explains why);
   release CI fails via `release_requires_updater_key`.
7. Key rotation: add the new key as an extra line, ship that version signed with the old key,
   then switch the secret. Never just replace the key (installed builds would reject updates).
8. Bumping the version: change `Cargo.toml` (and `Cargo.lock` package entry), then tag `vX.Y.Z`.

## Why a Windows-started screensaver cannot be transparent → idle watcher

- Since Windows 8, Windows starts the `.scr` on the isolated **`Screen-saver` desktop** — verified
  on the user's Windows 11 machine with "On resume, display logon screen" **unchecked**
  (`desktop: Screen-saver`, `secure: false`). Nothing there can capture the `Default` desktop;
  Microsoft's Bubbles has the same limitation. The settings "Preview" button runs `/s` on
  `Default`, so never use it to judge this.
- Windows-started `/s`: `desktop_like_background` uses the capture only when
  `on_default_desktop()` and the capture is not blank; otherwise the wallpaper laid out like
  Explorer (`WallpaperStyle`/`TileWallpaper`, `TranscodedWallpaper` fallback), then the desktop
  colour. Settings shows an info card about this when idle detection is off.
- Real transparency = **idle watcher** (`/watch`, opt-in `Config::idle_watch_enabled`):
  started at sign-in via `HKCU\...\Run` (quoted path, written by `watcher::sync_autostart` on
  Apply/Save), polls `GetLastInputInfo` every second, launches `/s --watcher` on `Default`.
  Never triggers while ES_DISPLAY_REQUIRED, full-screen/D3D/presentation
  (`SHQueryUserNotificationState`), input desktop ≠ `Default`, or Windows' saver running.
  After a run it re-arms only after new input. Settings offers "set Windows saver to (None)"
  (`SPI_SETSCREENSAVEACTIVE`) to avoid double starts; `/s` also has a single-instance mutex.
- `lock_on_exit` (default on) applies only to `/s --watcher` on `Default`. Hardening while armed:
  keyboard via Raw Input (`RIDEV_INPUTSINK`, works without foreground), mouse threshold/buttons,
  `WM_ACTIVATEAPP(false)` and an input-desktop check every 100 ms (Ctrl+Alt+Del/UAC/Win+L) all
  count as activity → `LockWorkStation()` **before** windows are destroyed.
- While armed, a `WH_MOUSE_LL` hook swallows every mouse event (movement > 12 px / any button
  -> exit), and a Z-order guard (every 100 ms) locks when a *new* foreign, visible, uncloaked
  window appears above a saver window (baseline taken after 700 ms) when `lock_on_popup` is on;
  otherwise foreign topmost windows above us get `HWND_NOTOPMOST` (restored on exit,
  `demote_topmost`/`restore_topmost`; system bands and elevated windows can't be). All modes re-assert
  `HWND_TOPMOST` without activation (`foreign_windows_above`, `idle::has_new_window`).
- While armed, a `WH_KEYBOARD_LL` hook swallows every key (BadUSB keystrokes never reach other
  apps) and `RegisterDeviceNotificationW(DEVICE_NOTIFY_ALL_INTERFACE_CLASSES)` reports device
  arrivals: `idle::classify_interface` → HID/keyboard/mouse always lock, monitor/display/audio
  re-enumeration is ignored, anything else locks when `Config::lock_on_device_change` (default
  on). The lock sequence keeps pumping messages for 400 ms before unhooking.
- `display_off_minutes` (0 = never): posts `WM_SYSCOMMAND/SC_MONITORPOWER(2)` to our own window,
  stops audio and drawing; input still exits (and locks).
- Settings UI: separate **Start mode** page (`ActiveTab::Mode`): mode pills (Windows / Idle
  detection), idle options (toggle switches), display-off, and a Windows screen-saver card that
  reads `SCRNSAVE.EXE` / `ScreenSaveActive` / `ScreenSaveTimeOut` from the registry (policy key
  first; `SPI_GETSCREENSAVEACTIVE` alone missed real setups) and flags conflicts both ways, with
  "Disable" (deletes `SCRNSAVE.EXE` + `SPI_SETSCREENSAVEACTIVE`) and "Open Windows settings"
  (`%SystemRoot%\System32\control.exe desk.cpl,,@screensaver`).
- The watcher refreshes the tray tooltip (`NIM_MODIFY`) whenever it reloads the config.
- Autostart: Explorer starts Run entries via ShellExecute; for a `.scr` the `scrfile`
  association (`"%1" /S`) drops `/watch`. So the Run value is `"<helper.exe>" "<scr>"`
  (`idle::run_key_command`); the helper is `autostart/helper.rs` (std only), compiled by
  build.rs with plain rustc into OUT_DIR, embedded via `include_bytes!`, written to
  `%LOCALAPPDATA%\BadAppleScreenSaver-rs\BadAppleScreenSaver-rs-autostart.exe`; it starts
  `"<scr>" /watch` with CreateProcess. `/watch` re-registers the Run value on every start
  (repairs entries from older builds). Never point the Run value at the `.scr` again.
- Autostart always targets the *installed* copy, never `current_exe()`.
  `watcher::installed_scr`: 1) `SCRNSAVE.EXE` if it is ours (right-click > Install sets it to
  the file *in place*, often as an 8.3 short path -> canonicalize), 2) System32, 3) the path
  remembered in `HKCU\Software\BadAppleScreenSaver-rs\InstalledScr` (needed because turning the
  Windows saver off deletes `SCRNSAVE.EXE`; `disable_windows_saver` records it first).
  Not installed => Run value removed + `AutostartError::NotInstalled` (localized status).
  Scripts must start `.scr` files with CreateProcess (`UseShellExecute = $false` or
  `Start-Process -NoNewWindow`); plain `Start-Process` applies `"%1" /S` and drops arguments.
- Sign-in: the Run key may start `/watch` before the taskbar exists and with no input since
  boot. Idle time is `idle::effective_idle_ms` (never longer than the watcher's uptime, so it
  does not trigger + lock right after logging in), and the tray icon is retried every 2 s
  (`ensure_tray_icon`, NIM_ADD then NIM_MODIFY) until it sticks; `TaskbarCreated` re-adds it.
- Resident-footprint rules for `/watch` (keep them): no 1 s polling — `idle::next_check_ms`
  sleeps until the trigger could possibly be due (≤ 60 s, 1 s near the threshold, 15 s while
  suppressed) via `SetCoalescableTimer`; Settings posts `BadAppleScreenSaver-rs.ConfigChanged`
  (`watcher::notify_config_changed`) instead of the watcher polling config.json; EcoQoS +
  low memory priority (Efficiency mode) and a one-time working-set trim after start-up; `/s`
  calls `leave_efficiency_mode()`. build.rs `/DELAYLOAD`s MF, WinHTTP, GL, DWM, UxTheme, comdlg32,
  avrt, WIC and powrprof so the watcher never maps them.
- Window chrome follows CBXShell-RS: no title text in the caption strip; sidebar spans full
  height with the 18.5 px title + `version • ● status`; page titles ~23 px.
- Lock hardening polls the input desktop every 100 ms (a few µs per call; negligible next to
  30 fps compositing). Ctrl+Alt+Del has no event, so polling is required.
- No diagnostics file is written any more (the temporary `last-run.log` was removed by request).

## Liquid Glass (src/glass.rs)

Mask → `GRID_W`(192)-wide `f32` height field (area-sampled) → 3-pass box blur (≈ Gaussian) →
central-difference gradient → displacement grid (1/256 px fixed point, capped ±64 px) + signed
rim-light term. Per pixel the grid is sampled **bilinearly** via per-surface `glass_x_map` /
`glass_y_map` built once from the layout maps. Do **not** go back to nearest-neighbour cell
lookups or `u8` heights: that produced the "方格毛玻璃" grid-tile artefact (regression test
`displacement_is_smooth_no_tiles` asserts ≤ 1 px change between neighbouring pixels).
Tunables: `MAX_SHIFT_PX`, `GRID_W`, blur radius `gw/40`, `spec_gain`, dispersion ratios 7/8 & 9/8
in `screensaver::composite_and_present`, wave amplitude 2 px.

Performance budget: compositing is single-threaded per surface at 30 fps; keep per-pixel work to
a few table lookups. Measure on 4K before adding taps.

## Security conventions

- Supply chain: `deny.toml` + `cargo deny check` (CI job `deny`, also adversarial-check).
  Only crates.io, no git deps, RustSec advisories/yanked denied, license allow-list, HTTP/TLS
  client crates banned (the only network code is WinHTTP). New dependency => re-run it; add a
  license to the allow-list only after checking it. Builds always use `--locked`.

- Treat `config.json`, custom media files, clipboard text and all network data as hostile.
  Config numbers are clamped and NaN-scrubbed in `Config::sanitize`; custom paths must pass
  `is_safe_media_path` (no URL schemes, device namespaces, ADS, control chars, > 1024 chars).
- Video dimensions are bounded (`16..=MAX_VIDEO_DIM`), MF stride is interpreted as signed and
  sanity-checked; a bad custom video falls back to the embedded clip.
- Clipboard reads are bounded by `GlobalSize` (data from other processes need not be
  NUL-terminated).
- Any new parser / external input ⇒ add an adversarial target in `src/adversarial_tests.rs`
  (no-panic + time-budget oracle + an invariant) and, if it is a process-level input, a case in
  `scripts/adversarial-check.ps1`.
- No personal paths, user names or e-mail addresses in sources or binaries (privacy scan).

## Alignment with CBXShell-RS

- Sidebar header: product name + `version • ● status` line (CBX: `2.0.0 • 🟢 系統就緒`); the
  status reflects the update check and links to About.
- About page: product card (name + version, license line, summary) → update card → SBOM table
  (component / version / license / role) → architecture / features / credits / license cards.
- Fluent palette from the Windows accent colour + light/dark registry keys; Win11 backdrop.
- Engineering: `/DEPENDENTLOADFLAG:0x800`, `SetDefaultDllDirectories`, path-remapped release
  builds with a binary privacy gate, least-privilege pinned workflows, adversarial test harness.

## Conventions

- Keep `unsafe` blocks small and commented; prefer `windows` crate wrappers.
- New user-visible text ⇒ add a field to `Strings` and fill **all three** languages.
- Keep `README.md` (zh-TW), `README.en.md`, `README.ja.md` consistent.
- Don't commit `target/`, `dist/`, `*.scr`, `*.exe`.
