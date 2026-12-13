[繁體中文](README.md) | [English](README.en.md) | [日本語](README.ja.md)

# Bad Apple!! rs

A native 64-bit Rust **Bad Apple!! rs** screensaver (`.scr`) for **Windows 11**, featuring transparent blurred desktop backgrounds, Liquid Glass dynamic refraction, and aligned 16:9 / 4:3 playback.

## Preview

![Bad Apple!! rs Preview](docs/preview.webp)

![Bad Apple!! rs Settings UI](docs/settings_en.webp)

---

## Architecture & Refactoring

- **Rewritten from Legacy 32-bit `.NET Framework` to Native 64-bit Rust**:
  - The legacy `BadApple!!.scr` (.NET 4.0 WinForms `UpdateLayeredWindow` + 176 MB resource DLL) and `BadApple.scr` (.NET 2.0/3.0 WPF) suffered from high-DPI misalignment on Windows 11, legacy runtime dependencies, and lack of background blur in transparent regions.
  - Built in pure Rust as a single standalone `BadAppleScreenSaver-rs.scr` executable with no `.NET` or external codec DLLs required.
- **Windows Media Foundation Hardware Decoding**:
  - Uses `IMFSourceReader` (`MFVideoFormat_NV12`) to hardware-decode H.264 MP4 luminance planes directly into silhouette masks, supporting arbitrary resolutions (1080p / 2K / 4K) and TV-range (`16–235`) anti-aliased expansion.
- **Native Windows 11 Screensaver Protocol & High DPI**:
  - Full support for `/s` (fullscreen), `/c` (settings), and `/p <HWND>` (preview), with `PerMonitorV2` DPI awareness and per-monitor output control.

---

## Design Highlights

- **Transparency & Background Styles**:
  - **Blurred Desktop**: Captures each monitor's desktop at startup and applies downsampled 3-pass Gaussian-approximated box blur with bilinear upsampling and adjustable dimming.
  - **Liquid Glass**: Keeps character silhouettes crisp and sharp while computing a 3D height-field normal map around Touhou silhouettes to dynamically refract and ripple the blurred desktop backdrop.
  - **Clear Desktop / Solid Color**: Supports direct transparent pass-through and solid color backgrounds.
- **Anti-Flicker L/R Edge Dynamic Fill (Enabled by Default)**:
  - Uses 16-frame lookahead and >50% screen luminance hysteresis tracking so left and right outer regions follow scene transitions smoothly without flicker.
- **Aligned 16:9 / 4:3 Playback & Anti-Aliased Scaling**:
  - Bundles timeline- and quality-aligned **16:9 (AI Extended · 1920×1080)** and **4:3 (HD Cropped · 1440×1080)** MP4 versions with synchronized audio, sharpened bilinear scaling, multi-monitor sync, and custom `.mp4` / `.mp3` / `.wav` / `.ogg` support.

---

## Sources & Credits

- **Original PV**: `sm8628149 - 【東方】Bad Apple!!　ＰＶ【影繪】` (https://www.nicovideo.jp/watch/sm8628149)
- **Original Wallpaper / Screensaver Authors**:
  - `jun` (`BadApple!!_1.0.3`)
  - `Grey_Lee` (`BadAppleScr2` / http://blog.bcse.tw/bad-apple-screensaver-2)
- **4:3 Video Source**: https://www.bilibili.com/video/BV1x5411o7Kn/
- **16:9 Video Source**: https://www.youtube.com/watch?v=DeYs_ZTzMzA

---

## Build & Installation

### Build
```powershell
cargo test --locked
cargo build --release --locked
.\scripts\adversarial-check.ps1   # adversarial / hardening gate
New-Item -ItemType Directory -Force -Path dist | Out-Null
Copy-Item -Force target\release\BadAppleScreenSaver-rs.exe dist\BadAppleScreenSaver-rs.scr
```

### Usage & Installation
- **Open Settings**: Double-click `dist\BadAppleScreenSaver-rs.scr`, or right-click and choose **Configure**.
- **Run Immediately**: `dist\BadAppleScreenSaver-rs.scr /s`
- **Install on Windows 11**: Right-click `BadAppleScreenSaver-rs.scr` and choose **Install**, or copy it to `C:\Windows\System32\` and select it in Windows **Change screen saver**. Idle-detection mode always starts the **installed** copy at sign-in. Right-click > Install does not copy the file; it uses it where it is, so put the `.scr` in a permanent folder first (and do not move or delete it afterwards), or copy it to `C:\Windows\System32\`.

### Uninstall
- **Automatic (Recommended)**: Run `dist\uninstall.bat` (requests Administrator privileges, stops running processes, deletes `BadAppleScreenSaver-rs.scr` from `System32` / `SysWOW64`, clears `SCRNSAVE.EXE` in Registry, and removes `%APPDATA%\BadAppleScreenSaver-rs` plus the `%LOCALAPPDATA%\BadAppleScreenSaver-rs` video cache / staged updates).
- **Manual**:
  1. In Windows **Change screen saver**, switch the screen saver back to `(None)`.
  2. Delete `C:\Windows\System32\BadAppleScreenSaver-rs.scr`.
  3. Delete `%APPDATA%\BadAppleScreenSaver-rs` and the video cache `%LOCALAPPDATA%\BadAppleScreenSaver-rs`.

---

### No transparency when Windows starts the screensaver?
Since Windows 8, a screensaver started by Windows runs on a separate screen where no program can capture your desktop (Microsoft's Bubbles included; it does not matter whether "On resume, display logon screen" is checked), so the **blurred wallpaper** is used instead; the Preview button is not affected. For real transparency, choose **Idle detection** on the **Start mode** page in Settings: the app stays in the tray after sign-in, starts the screensaver itself on your normal desktop (not during video playback, full-screen apps or presentations), offers **Enter protection / Settings / Exit** on right-click, and can lock the PC when the screensaver ends and turn the display off after N minutes. The Start mode page detects conflicts with the Windows screen saver and offers "Disable Windows screen saver" / "Open Windows settings". On shared or company-managed PCs, prefer the Windows mode with "On resume, display logon screen".

## Publisher setup (one-time) & releasing

An update is installed only when **two independent signatures** verify: the CI **minisign** signature over the update manifest (key in the protected GitHub `release` Environment, public key compiled in from `assets/updater.pub`), and the maintainer's **YubiKey (OpenPGP) approval** over version + SHA-256 of the `.scr` (`BadAppleScreenSaver-rs.approval.asc`, approver keys compiled in from `assets/release-approvers.pub`). A compromised GitHub account, workflow or minisign key alone cannot ship an update. Same scheme as CBXShell-RS.

1. YubiKey: `powershell -ExecutionPolicy Bypass -File scripts\setup-gpg-signing.ps1` (uses the Ed25519 GnuPG key already on the YubiKey; enables signed commits/tags, the `pre-push` hook, and checks `assets/release-approvers.pub`). Recommended: `ykman openpgp keys set-touch sig on`. Your GPG public key must be on GitHub (CI verifies tags against `https://github.com/<owner>.gpg`).
2. `npx @tauri-apps/cli@2 signer generate -w "$HOME\.tauri\badapple.key"` (set a password); paste `badapple.key.pub` into `assets/updater.pub` and commit. **Never commit the private key**; back it up offline.
3. **Settings › Environments**: create `release`, enable **Required reviewers**, restrict deployments to tags `v*`, add secrets `BA_UPDATER_KEY` (content of `badapple.key`) and `BA_UPDATER_KEY_PASSWORD` (only if the key has a password — GitHub rejects empty secrets).
4. Recommended: a Ruleset for `refs/tags/v*` (admins only), **Require signed commits** and no force-push on the default branch. Install GitHub CLI (`gh auth login`).
5. Release: bump `version` in `Cargo.toml`, commit, `git tag -s vX.Y.Z -m vX.Y.Z`, push `main` and the tag, approve the `sign` job in Actions (CI creates a **draft** release), then run `scripts\approve-release.ps1 -Tag vX.Y.Z` to sign the approval with the YubiKey and publish.

Local build output: `dist\BadAppleScreenSaver-rs.scr` (`.\scripts\build.ps1`; `-Sign` also creates the signed update manifest). Do not replace a released key directly — add the new key as an extra line (`assets/updater.pub` / `assets/release-approvers.pub`), ship that version signed/approved with the old key, then switch. Keep a backup YubiKey listed as a second approver.

---

## License

- **Program Source Code**: Licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)** (see [GNU GPL v3.0](https://www.gnu.org/licenses/gpl-3.0.html)).
- **Media & Asset Rights**: All rights to the bundled or referenced video, audio tracks, music, and related character/derivative works remain with their respective original creators and sources, and are **not** covered by `GPL-3.0-or-later`.
- **Disclaimer**: This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.
