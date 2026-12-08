//! Version check & self-update (minisign-signed).
//!
//! Trust model
//! * Only the settings UI (`/c`) ever touches the network. `/s` and `/p` never do.
//! * HTTPS only, via the OS WinHTTP stack (system certificate store, TLS 1.2/1.3).
//! * Redirects are followed manually (max 5) and every hop must be an allow-listed GitHub host.
//! * Every response has a hard size cap; the release JSON is validated field-by-field and asset
//!   URLs must be exactly `github.com/<owner>/<repo>/releases/download/<tag>/<asset>`.
//! * **Authenticity comes from minisign, not from GitHub**: the release carries
//!   `BadAppleScreenSaver-rs.update.json` (product, version, file, size, sha256) and its
//!   signature `.sig`, made in CI with the private key that lives only in the protected
//!   `release` Environment. The public key(s) are compiled in from `assets/updater.pub`.
//!   The `.scr` must match the signed size + SHA-256 and be a PE32+ x64 image. The signed
//!   version must equal the release tag and be newer than the running build (anti-rollback).
//! * **Second signature from the maintainer's YubiKey** (`approval.rs`): a detached OpenPGP
//!   signature (`BadAppleScreenSaver-rs.approval.asc`) over version + SHA-256 of the `.scr`,
//!   made locally by `scripts\approve-release.ps1`. CI only creates a *draft* release, which
//!   the updater never sees; a compromised GitHub account / CI / minisign key alone cannot
//!   ship an update. Approver keys are compiled in from `assets/release-approvers.pub`.
//! * Applying: verified bytes are written next to the running binary (rename-then-write with
//!   rollback). If that needs admin rights (e.g. System32), the *installed* binary is re-run
//!   elevated with `--apply-update <staged-dir>`; the elevated instance trusts nothing from the
//!   command line: it re-verifies the signature with its own embedded keys, re-checks the
//!   SHA-256 of the bytes it will write, enforces anti-rollback, and only writes to its **own**
//!   path.

pub mod approval;
pub mod logic;

use self::approval::{
    approval_required, embedded_approver_keys, verify_approval, ASSET_APPROVAL, MAX_APPROVAL_BYTES,
};
use self::logic::*;
use std::path::{Path, PathBuf};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

pub use self::logic::{ReleaseInfo, Version};

/// Result of a version check.
#[derive(Debug, Clone)]
pub enum CheckOutcome {
    UpToDate(ReleaseInfo),
    Available(ReleaseInfo),
}

// ---------------------------------------------------------------------------
// WinHTTP

struct Handle(*mut std::ffi::c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

const WINHTTP_QUERY_LOCATION: u32 = 33;
const REDIRECT_POLICY_NEVER: u32 = 0;

fn user_agent() -> HSTRING {
    HSTRING::from(format!(
        "BadAppleScreenSaver-rs/{} (+{})",
        env!("CARGO_PKG_VERSION"),
        releases_page_url()
    ))
}

/// One HTTPS GET without automatic redirects. Returns (status, location header, body).
fn get_once(
    session: &Handle,
    url: &HttpsUrl,
    max_bytes: usize,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<(u32, Option<String>, Vec<u8>), String> {
    unsafe {
        let host = HSTRING::from(url.host.as_str());
        let conn = Handle(WinHttpConnect(session.0, &host, 443, 0));
        if conn.0.is_null() {
            return Err("WinHttpConnect failed".into());
        }
        let path = HSTRING::from(url.path.as_str());
        let req = Handle(WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            &path,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if req.0.is_null() {
            return Err("WinHttpOpenRequest failed".into());
        }
        let never = REDIRECT_POLICY_NEVER.to_le_bytes();
        let _ = WinHttpSetOption(Some(req.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&never));

        let headers: Vec<u16> = if url.host == "api.github.com" {
            "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n"
        } else {
            "Accept: application/octet-stream\r\n"
        }
        .encode_utf16()
        .collect();
        WinHttpSendRequest(req.0, Some(&headers), None, 0, 0, 0)
            .map_err(|e| format!("send: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|e| format!("receive: {e}"))?;

        let mut status: u32 = 0;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("status: {e}"))?;

        if (300..400).contains(&status) {
            let mut buf = vec![0u16; 2048];
            let mut blen = (buf.len() * 2) as u32;
            let loc = WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_LOCATION,
                PCWSTR::null(),
                Some(buf.as_mut_ptr() as *mut _),
                &mut blen,
                std::ptr::null_mut(),
            )
            .ok()
            .map(|_| String::from_utf16_lossy(&buf[..(blen as usize / 2).min(buf.len())]));
            return Ok((status, loc, Vec::new()));
        }

        let mut content_len: u32 = 0;
        let mut clen = 4u32;
        let expected = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut content_len as *mut u32 as *mut _),
            &mut clen,
            std::ptr::null_mut(),
        )
        .ok()
        .map(|_| content_len as usize);
        if let Some(n) = expected {
            if n > max_bytes {
                return Err(format!("response too large ({n} bytes)"));
            }
        }

        let mut body = Vec::with_capacity(expected.unwrap_or(0).min(max_bytes));
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(
                req.0,
                chunk.as_mut_ptr() as *mut _,
                chunk.len() as u32,
                &mut read,
            )
            .map_err(|e| format!("read: {e}"))?;
            if read == 0 {
                break;
            }
            if body.len() + read as usize > max_bytes {
                return Err("response exceeds size limit".into());
            }
            body.extend_from_slice(&chunk[..read as usize]);
            progress(body.len(), expected.unwrap_or(0));
        }
        if let Some(n) = expected {
            if body.len() != n {
                return Err("truncated response".into());
            }
        }
        Ok((status, None, body))
    }
}

/// HTTPS GET with manual, allow-listed redirect following.
pub fn https_get(
    url: &str,
    max_bytes: usize,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Vec<u8>, String> {
    let mut current = validate_url(url).ok_or("URL not allowed")?;
    unsafe {
        let session = Handle(WinHttpOpen(
            &user_agent(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err("WinHttpOpen failed".into());
        }
        let protocols = (WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3)
            .to_le_bytes();
        if WinHttpSetOption(
            Some(session.0),
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            Some(&protocols),
        )
        .is_err()
        {
            // Older builds without TLS 1.3 support in WinHTTP: fall back to TLS 1.2 only.
            let tls12 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2.to_le_bytes();
            let _ = WinHttpSetOption(
                Some(session.0),
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                Some(&tls12),
            );
        }
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);

        for _ in 0..=MAX_REDIRECTS {
            let (status, location, body) = get_once(&session, &current, max_bytes, progress)?;
            match status {
                200 => return Ok(body),
                301 | 302 | 303 | 307 | 308 => {
                    let loc = location.ok_or("redirect without Location")?;
                    current =
                        validate_url(loc.trim()).ok_or("redirect to a non-allow-listed host")?;
                }
                403 | 429 => {
                    return Err(format!(
                        "GitHub rate limit or access denied (HTTP {status})"
                    ))
                }
                404 => return Err("not found (HTTP 404)".into()),
                s => return Err(format!("unexpected HTTP {s}")),
            }
        }
    }
    Err("too many redirects".into())
}

// ---------------------------------------------------------------------------
// Check / download

pub fn check_latest() -> Result<CheckOutcome, String> {
    let data = https_get(&api_latest_url(), MAX_API_BYTES, &mut |_, _| {})?;
    let info = parse_release_json(&data)?;
    if info.version > Version::current() {
        Ok(CheckOutcome::Available(info))
    } else {
        Ok(CheckOutcome::UpToDate(info))
    }
}

fn update_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA not set")?;
    let dir = PathBuf::from(base)
        .join("BadAppleScreenSaver-rs")
        .join("update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("create update dir: {e}"))?;
    Ok(dir)
}

/// A downloaded and verified update, ready to apply.
pub struct StagedUpdate {
    pub version: Version,
    /// Folder holding the `.scr`, the manifest and its signature (for the elevated helper).
    pub dir: PathBuf,
    bytes: Vec<u8>,
}

/// Is a trusted updater public key compiled into this build?
pub fn signing_configured() -> bool {
    !embedded_public_keys().is_empty()
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!("part{}", std::process::id()));
    std::fs::write(&tmp, data).map_err(|e| format!("write {}: {e}", path.display()))?;
    let _ = std::fs::remove_file(path);
    std::fs::rename(&tmp, path).map_err(|e| format!("stage {}: {e}", path.display()))
}

/// Downloads manifest + signature, verifies the minisign signature with the embedded key(s),
/// then downloads the `.scr` and checks it against the signed size / SHA-256 / PE header.
pub fn download_verified(
    info: &ReleaseInfo,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<StagedUpdate, String> {
    let keys = embedded_public_keys();
    if keys.is_empty() {
        return Err("this build has no updater public key; install updates manually".into());
    }
    let m_asset = info
        .manifest
        .as_ref()
        .ok_or("release has no signed update manifest")?;
    let s_asset = info
        .manifest_sig
        .as_ref()
        .ok_or("release has no manifest signature")?;
    let scr_asset = info.scr.as_ref().ok_or("release has no .scr asset")?;

    let manifest = https_get(&m_asset.url, MAX_MANIFEST_BYTES, &mut |_, _| {})?;
    let sig = https_get(&s_asset.url, MAX_SIG_BYTES, &mut |_, _| {})?;
    let vm = verify_manifest(
        &manifest,
        &sig,
        &keys,
        Some(info.version),
        Version::current(),
    )?;
    if vm.size != scr_asset.size {
        return Err("release asset size differs from the signed manifest".into());
    }

    let bytes = https_get(&scr_asset.url, vm.size as usize, progress)?;
    if bytes.len() as u64 != vm.size {
        return Err("downloaded size does not match the signed manifest".into());
    }
    let actual = Sha256::digest(&bytes);
    if !digest_eq(&actual, &vm.sha256) {
        return Err(format!(
            "SHA-256 mismatch with signed manifest (got {})",
            to_hex(&actual)
        ));
    }
    if !looks_like_pe64(&bytes) {
        return Err("downloaded file is not a 64-bit Windows executable".into());
    }

    // Second signature: the maintainer's YubiKey approval of exactly this version + hash.
    let approval = if approval_required() {
        let a_asset = info
            .approval
            .as_ref()
            .ok_or("release has no maintainer (YubiKey) approval; update refused")?;
        let a = https_get(&a_asset.url, MAX_APPROVAL_BYTES, &mut |_, _| {})?;
        verify_approval(&a, vm.version, &actual, &embedded_approver_keys())
            .map_err(|e| format!("maintainer approval invalid: {e}"))?;
        Some(a)
    } else {
        None
    };

    let dir = update_dir()?.join(vm.version.to_string());
    std::fs::create_dir_all(&dir).map_err(|e| format!("create staging dir: {e}"))?;
    write_atomic(&dir.join(ASSET_SCR), &bytes)?;
    write_atomic(&dir.join(ASSET_MANIFEST), &manifest)?;
    write_atomic(&dir.join(ASSET_MANIFEST_SIG), &sig)?;
    match &approval {
        Some(a) => write_atomic(&dir.join(ASSET_APPROVAL), a)?,
        None => {
            let _ = std::fs::remove_file(dir.join(ASSET_APPROVAL));
        }
    }
    Ok(StagedUpdate {
        version: vm.version,
        dir,
        bytes,
    })
}

// ---------------------------------------------------------------------------
// Apply

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    Replaced(PathBuf),
    ElevationCancelled,
}

fn backup_path_for(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    target.with_file_name(format!("{name}.old-{}", std::process::id()))
}

/// Rename-then-write so the running image keeps working; roll back on failure.
fn replace_file_with(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let backup = backup_path_for(target);
    let _ = std::fs::remove_file(&backup);
    std::fs::rename(target, &backup)?;
    let tmp = target.with_extension("scr.new");
    let result = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, target));
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::rename(&backup, target);
        return Err(e);
    }
    // The old image may still be mapped by this process; delete best-effort, otherwise it is
    // removed by `cleanup_stale_backups` next launch.
    let _ = std::fs::remove_file(&backup);
    Ok(())
}

/// Removes `<exe>.old-*` / `<exe>.new` leftovers next to the running binary (best effort).
pub fn cleanup_stale_backups() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) else {
        return;
    };
    let prefix = format!("{}.old-", name.to_string_lossy());
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let numeric_tail = n
                .strip_prefix(&prefix)
                .map(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
                .unwrap_or(false);
            if numeric_tail {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Applies a staged update to the running binary, elevating only if needed.
pub fn apply(staged: &StagedUpdate) -> Result<ApplyOutcome, String> {
    let target = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    match replace_file_with(&target, &staged.bytes) {
        Ok(()) => Ok(ApplyOutcome::Replaced(target)),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            run_elevated_apply(&target, &staged.dir)
        }
        Err(e) => Err(format!("replace failed: {e}")),
    }
}

fn run_elevated_apply(exe: &Path, staged_dir: &Path) -> Result<ApplyOutcome, String> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    // No trailing backslash before the closing quote (it would escape it in argv parsing).
    let dir = staged_dir
        .to_string_lossy()
        .trim_end_matches('\\')
        .to_string();
    if dir.contains('"') {
        return Err("unexpected character in staging path".into());
    }
    let params = HSTRING::from(format!("--apply-update \"{dir}\""));
    let file = HSTRING::from(exe.as_os_str());
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut sei) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(ApplyOutcome::ElevationCancelled);
            }
            return Err(format!("elevation failed: {e}"));
        }
        if sei.hProcess.is_invalid() {
            return Err("elevated process handle missing".into());
        }
        let wait = WaitForSingleObject(sei.hProcess, 120_000);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(sei.hProcess, &mut code);
        let _ = CloseHandle(sei.hProcess);
        if wait != WAIT_OBJECT_0 {
            return Err("elevated updater timed out".into());
        }
        if code != 0 {
            return Err(format!("elevated updater failed (exit {code})"));
        }
    }
    Ok(ApplyOutcome::Replaced(exe.to_path_buf()))
}

fn read_capped(path: &Path, max: usize) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() as usize > max {
        return None;
    }
    let data = std::fs::read(path).ok()?;
    (data.len() <= max).then_some(data)
}

/// Entry point for the elevated helper (`--apply-update <staged-dir>`). Returns the exit code.
///
/// Nothing from the command line is trusted: the directory only tells us where to *look*.
/// Authenticity is re-established from this binary's own embedded public key(s), and the write
/// target is always this process's own image path.
pub fn run_apply_helper(args: &[String]) -> i32 {
    let Some(dir) = args.first() else { return 2 };
    if args.len() != 1 || dir.len() > 1024 {
        return 2;
    }
    let dir = PathBuf::from(dir);
    let (Some(manifest), Some(sig)) = (
        read_capped(&dir.join(ASSET_MANIFEST), MAX_MANIFEST_BYTES),
        read_capped(&dir.join(ASSET_MANIFEST_SIG), MAX_SIG_BYTES),
    ) else {
        return 4;
    };
    let keys = embedded_public_keys();
    let Ok(vm) = verify_manifest(&manifest, &sig, &keys, None, Version::current()) else {
        return 7;
    };
    let Some(bytes) = read_capped(&dir.join(ASSET_SCR), vm.size as usize) else {
        return 6;
    };
    // Verify the exact buffer we are about to write (no TOCTOU re-read).
    if bytes.len() as u64 != vm.size
        || !digest_eq(&Sha256::digest(&bytes), &vm.sha256)
        || !looks_like_pe64(&bytes)
    {
        return 7;
    }
    // Re-check the YubiKey approval with this binary's own approver keys.
    if approval_required() {
        let Some(a) = read_capped(&dir.join(ASSET_APPROVAL), MAX_APPROVAL_BYTES) else {
            return 10;
        };
        if verify_approval(&a, vm.version, &vm.sha256, &embedded_approver_keys()).is_err() {
            return 10;
        }
    }
    let Ok(target) = std::env::current_exe() else {
        return 8;
    };
    match replace_file_with(&target, &bytes) {
        Ok(()) => 0,
        Err(_) => 9,
    }
}

/// `--verify-update <dir> [--approval]`: release self-check. Exit 0 = OK.
/// CI runs it before the draft release exists (minisign only); `scripts\approve-release.ps1`
/// runs it with `--approval` after the YubiKey signature was added, to prove the updater of
/// this very build accepts it.
pub fn run_verify_release(args: &[String]) -> i32 {
    let Some(dir) = args.first() else { return 2 };
    let with_approval = match &args[1..] {
        [] => false,
        [flag] if flag == "--approval" => true,
        _ => return 2,
    };
    let dir = PathBuf::from(dir);
    let (Some(manifest), Some(sig)) = (
        read_capped(&dir.join(ASSET_MANIFEST), MAX_MANIFEST_BYTES),
        read_capped(&dir.join(ASSET_MANIFEST_SIG), MAX_SIG_BYTES),
    ) else {
        return 4;
    };
    let keys = embedded_public_keys();
    if keys.is_empty() {
        return 3;
    }
    let Ok(vm) = verify_manifest(
        &manifest,
        &sig,
        &keys,
        Some(Version::current()),
        Version(0, 0, 0),
    ) else {
        return 7;
    };
    let Some(bytes) = read_capped(&dir.join(ASSET_SCR), vm.size as usize) else {
        return 6;
    };
    if bytes.len() as u64 != vm.size || !digest_eq(&Sha256::digest(&bytes), &vm.sha256) {
        return 7;
    }
    if with_approval {
        let keys = embedded_approver_keys();
        if keys.is_empty() {
            return 3;
        }
        let Some(a) = read_capped(&dir.join(ASSET_APPROVAL), MAX_APPROVAL_BYTES) else {
            return 4;
        };
        if verify_approval(&a, vm.version, &vm.sha256, &keys).is_err() {
            return 10;
        }
    }
    0
}

/// Opens the GitHub releases page in the default browser (only ever our fixed URL).
pub fn open_release_page(url: &str) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let expected = format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/releases");
    let url = if url.starts_with(&expected) && validate_url(url).is_some() {
        url.to_string()
    } else {
        expected
    };
    let h = HSTRING::from(url);
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            &h,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}
