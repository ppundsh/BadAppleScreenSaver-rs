//! Platform-independent part of the updater: version parsing, GitHub release JSON validation,
//! URL allow-listing, SHA-256, and **minisign signature verification of the update manifest**.
//!
//! Trust chain: `assets/updater.pub` (compiled in) → minisign signature
//! (`BadAppleScreenSaver-rs.update.json.sig`, made in CI with the private key held in the
//! GitHub `release` Environment) → signed manifest (product, version, file, size, sha256) →
//! SHA-256 of the downloaded `.scr`. GitHub itself is only a transport.
//!
//! Everything here treats network data as hostile: sizes are capped, strings are validated
//! against strict allow-lists, and nothing is trusted just because it came from GitHub.
//! The module has no Win32 dependency so it is covered by unit and adversarial tests.

use serde::Deserialize;

/// GitHub repository that publishes releases.
pub const REPO_OWNER: &str = "ppundsh";
pub const REPO_NAME: &str = "BadAppleScreenSaver-rs";
/// Release asset that contains the screensaver binary.
pub const ASSET_SCR: &str = "BadAppleScreenSaver-rs.scr";
/// Signed update manifest and its minisign signature (tauri `signer sign` output).
pub const ASSET_MANIFEST: &str = "BadAppleScreenSaver-rs.update.json";
pub const ASSET_MANIFEST_SIG: &str = "BadAppleScreenSaver-rs.update.json.sig";
/// `product` field every manifest must carry (prevents reusing a signature made with the same
/// key for another project).
pub const PRODUCT_ID: &str = "BadAppleScreenSaver-rs";
/// Public key file(s) trusted by this build. Lines starting with `#` are comments; each other
/// line is one key in any of: tauri `.key.pub` (base64 blob), minisign key line (`RW...`).
/// The 2-line `minisign.pub` format (untrusted comment + key) is also accepted.
pub const UPDATER_PUB: &str = include_str!("../../assets/updater.pub");

/// Upper bounds for anything read from the network.
pub const MAX_API_BYTES: usize = 1024 * 1024; // release JSON
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024; // update manifest JSON
pub const MAX_SIG_BYTES: usize = 4 * 1024; // .sig file
pub const MAX_SCR_BYTES: usize = 256 * 1024 * 1024; // the .scr itself (~85 MB today)
pub const MAX_REDIRECTS: usize = 5;

/// Hosts the updater is allowed to talk to (exact match, lowercase).
pub const ALLOWED_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

pub fn api_latest_url() -> String {
    format!("https://api.github.com/repos/{REPO_OWNER}/{REPO_NAME}/releases/latest")
}

pub fn releases_page_url() -> String {
    format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/releases")
}

// ---------------------------------------------------------------------------
// Versions

/// Strict `MAJOR.MINOR.PATCH` (optional leading `v`). Pre-release / build suffixes are rejected
/// on purpose: the updater only offers stable releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() || s.len() > 32 {
            return None;
        }
        let s = s
            .strip_prefix('v')
            .or_else(|| s.strip_prefix('V'))
            .unwrap_or(s);
        let mut parts = s.split('.');
        let mut next = || -> Option<u32> {
            let p = parts.next()?;
            if p.is_empty() || p.len() > 9 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            // reject leading zeros like "01" (ambiguous, never produced by our tags)
            if p.len() > 1 && p.starts_with('0') {
                return None;
            }
            p.parse().ok()
        };
        let v = Version(next()?, next()?, next()?);
        if parts.next().is_some() {
            return None;
        }
        Some(v)
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version(0, 0, 0))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

// ---------------------------------------------------------------------------
// URLs

/// Minimal, strict HTTPS URL split. Rejects userinfo, non-443 ports, IP-literal tricks,
/// whitespace/control characters, backslashes and anything that is not `https`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpsUrl {
    pub host: String,
    /// Path + query, always starts with `/`.
    pub path: String,
}

pub fn parse_https_url(url: &str) -> Option<HttpsUrl> {
    if url.len() > 2048 || url.bytes().any(|b| b <= 0x20 || b >= 0x7F || b == b'\\') {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.contains('@') || authority.is_empty() {
        return None;
    }
    let host = match authority.rsplit_once(':') {
        Some((h, "443")) => h,
        Some(_) => return None,
        None => authority,
    };
    let host = host.to_ascii_lowercase();
    if host.is_empty()
        || host.len() > 253
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return None;
    }
    // Drop fragment; keep query.
    let path = path.split('#').next().unwrap_or("/");
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    Some(HttpsUrl { host, path })
}

pub fn is_allowed_host(host: &str) -> bool {
    ALLOWED_HOSTS.iter().any(|h| h.eq_ignore_ascii_case(host))
}

/// URL accepted only if it parses strictly and its host is allow-listed.
pub fn validate_url(url: &str) -> Option<HttpsUrl> {
    let u = parse_https_url(url)?;
    is_allowed_host(&u.host).then_some(u)
}

/// The only acceptable download URL for a given tag/asset.
pub fn expected_asset_url(tag: &str, asset: &str) -> String {
    format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/releases/download/{tag}/{asset}")
}

// ---------------------------------------------------------------------------
// Release JSON

#[derive(Deserialize)]
struct RawAsset {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Deserialize)]
struct RawRelease {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetInfo {
    pub url: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: Version,
    pub tag: String,
    pub html_url: String,
    /// Sanitised, length-capped release notes for display.
    pub notes: String,
    pub scr: Option<AssetInfo>,
    pub manifest: Option<AssetInfo>,
    pub manifest_sig: Option<AssetInfo>,
    /// Maintainer YubiKey approval (`BadAppleScreenSaver-rs.approval.asc`), see `approval.rs`.
    pub approval: Option<AssetInfo>,
}

impl ReleaseInfo {
    /// All assets needed for a signed, verifiable install are present (the YubiKey approval
    /// only when this build requires one).
    pub fn is_installable(&self) -> bool {
        self.scr.is_some()
            && self.manifest.is_some()
            && self.manifest_sig.is_some()
            && (self.approval.is_some() || !super::approval::approval_required())
    }
}

/// Removes control / bidi-override characters and caps length (display safety).
pub fn sanitize_display_text(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        let bidi = matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}');
        if c == '\n' || c == '\t' {
            out.push(c);
        } else if c.is_control() || bidi {
            continue;
        } else {
            out.push(c);
        }
    }
    out
}

pub fn parse_release_json(data: &[u8]) -> Result<ReleaseInfo, String> {
    if data.len() > MAX_API_BYTES {
        return Err("release metadata too large".into());
    }
    let raw: RawRelease =
        serde_json::from_slice(data).map_err(|e| format!("invalid release JSON: {e}"))?;
    if raw.draft || raw.prerelease {
        return Err("latest release is a draft/pre-release".into());
    }
    let version = Version::parse(&raw.tag_name).ok_or("unexpected tag format")?;
    // Tag must be exactly vX.Y.Z or X.Y.Z (no path characters can sneak into URLs).
    if !raw
        .tag_name
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'.' || b == b'v' || b == b'V')
    {
        return Err("unexpected tag characters".into());
    }
    let expected_page = format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/releases/");
    let html_url =
        if raw.html_url.starts_with(&expected_page) && parse_https_url(&raw.html_url).is_some() {
            raw.html_url
        } else {
            releases_page_url()
        };

    let pick = |name: &str, max: usize| -> Option<AssetInfo> {
        let a = raw.assets.iter().find(|a| a.name == name)?;
        let expected = expected_asset_url(&raw.tag_name, name);
        if a.browser_download_url != expected {
            return None;
        }
        if a.size == 0 || a.size > max as u64 {
            return None;
        }
        Some(AssetInfo {
            url: expected,
            size: a.size,
        })
    };

    Ok(ReleaseInfo {
        version,
        tag: raw.tag_name.clone(),
        html_url,
        notes: sanitize_display_text(raw.body.as_deref().unwrap_or(""), 2000),
        scr: pick(ASSET_SCR, MAX_SCR_BYTES),
        manifest: pick(ASSET_MANIFEST, MAX_MANIFEST_BYTES),
        manifest_sig: pick(ASSET_MANIFEST_SIG, MAX_SIG_BYTES),
        approval: pick(
            super::approval::ASSET_APPROVAL,
            super::approval::MAX_APPROVAL_BYTES,
        ),
    })
}

// ---------------------------------------------------------------------------
// SHA256SUMS

pub fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    let s = s.trim();
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in s.as_bytes().chunks(2).enumerate() {
        let hi = (chunk[0] as char).to_digit(16)?;
        let lo = (chunk[1] as char).to_digit(16)?;
        out[i] = (hi * 16 + lo) as u8;
    }
    Some(out)
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// minisign: keys, signatures, signed manifest

/// Strict standard-alphabet base64 decoder (padding optional, whitespace ignored).
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut pad = 0usize;
    for c in s.bytes() {
        if c.is_ascii_whitespace() {
            continue;
        }
        if c == b'=' {
            pad += 1;
            continue;
        }
        if pad > 0 {
            return None; // data after padding
        }
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    if pad > 2 || bits >= 6 {
        return None;
    }
    Some(out)
}

/// Accepts minisign text either raw (`untrusted comment: ...`) or base64-wrapped as produced by
/// `tauri signer` (`.key.pub` / `.sig`). Returns the raw minisign text.
pub fn unwrap_minisign_text(s: &str) -> Option<String> {
    let t = s.trim_start_matches('\u{FEFF}').trim();
    if t.starts_with("untrusted comment:") {
        return Some(t.to_string());
    }
    let raw = base64_decode(t)?;
    let text = String::from_utf8(raw).ok()?;
    text.trim_start()
        .starts_with("untrusted comment:")
        .then_some(text)
}

/// Parses the trusted public keys from an `updater.pub`-style file.
pub fn parse_public_keys(file: &str) -> Vec<minisign_verify::PublicKey> {
    let mut keys = Vec::new();
    let mut lines = file.lines().map(str::trim);
    while let Some(line) = lines.next() {
        if line.is_empty() || line.starts_with('#') || line.len() > 4096 {
            continue;
        }
        if line.starts_with("untrusted comment:") {
            // minisign.pub 2-line format: the key is on the next line
            if let Some(next) = lines.next() {
                if let Ok(k) = minisign_verify::PublicKey::from_base64(next) {
                    keys.push(k);
                }
            }
            continue;
        }
        if let Ok(k) = minisign_verify::PublicKey::from_base64(line) {
            keys.push(k);
        } else if let Some(text) = unwrap_minisign_text(line) {
            if let Ok(k) = minisign_verify::PublicKey::decode(&text) {
                keys.push(k);
            }
        }
    }
    keys
}

/// Keys compiled into this build. Empty = updater signing not configured (install disabled).
pub fn embedded_public_keys() -> Vec<minisign_verify::PublicKey> {
    parse_public_keys(UPDATER_PUB)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    product: String,
    version: String,
    file: String,
    size: u64,
    sha256: String,
}

/// A manifest whose minisign signature has been verified against a trusted key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedManifest {
    pub version: Version,
    pub size: u64,
    pub sha256: [u8; 32],
}

/// Verifies `manifest` (exact bytes as downloaded) against `sig_text` with any of `keys`, then
/// validates its fields. `expected_version` binds the manifest to the release tag, and
/// `min_exclusive` enforces anti-rollback (manifest version must be newer than the running one).
pub fn verify_manifest(
    manifest: &[u8],
    sig_text: &[u8],
    keys: &[minisign_verify::PublicKey],
    expected_version: Option<Version>,
    min_exclusive: Version,
) -> Result<VerifiedManifest, String> {
    if keys.is_empty() {
        return Err("this build has no updater public key (assets/updater.pub)".into());
    }
    if manifest.len() > MAX_MANIFEST_BYTES || sig_text.len() > MAX_SIG_BYTES {
        return Err("manifest or signature too large".into());
    }
    let sig_text = std::str::from_utf8(sig_text).map_err(|_| "signature is not UTF-8")?;
    let sig_text = unwrap_minisign_text(sig_text).ok_or("malformed signature file")?;
    let sig = minisign_verify::Signature::decode(&sig_text).map_err(|_| "malformed signature")?;
    // allow_legacy = false: only prehashed (BLAKE2b) Ed25519 signatures, as tauri/minisign make.
    if !keys.iter().any(|k| k.verify(manifest, &sig, false).is_ok()) {
        return Err("update signature is NOT valid for any trusted key".into());
    }

    // The signature is valid, so these fields are authentic -- still validate them strictly.
    let raw: RawManifest =
        serde_json::from_slice(manifest).map_err(|e| format!("invalid manifest: {e}"))?;
    if raw.product != PRODUCT_ID {
        return Err("manifest is for a different product".into());
    }
    if raw.file != ASSET_SCR {
        return Err("manifest names an unexpected file".into());
    }
    let version = Version::parse(&raw.version).ok_or("manifest version invalid")?;
    if let Some(exp) = expected_version {
        if version != exp {
            return Err(format!(
                "manifest version {version} does not match release {exp}"
            ));
        }
    }
    if version <= min_exclusive {
        return Err(format!("refusing downgrade/replay to {version}"));
    }
    if raw.size == 0 || raw.size > MAX_SCR_BYTES as u64 {
        return Err("manifest size out of range".into());
    }
    let sha256 = parse_hex32(&raw.sha256).ok_or("manifest sha256 invalid")?;
    Ok(VerifiedManifest {
        version,
        size: raw.size,
        sha256,
    })
}

/// Basic sanity check that a downloaded blob is a 64-bit PE image.
pub fn looks_like_pe64(data: &[u8]) -> bool {
    if data.len() < 0x200 || &data[..2] != b"MZ" {
        return false;
    }
    let e_lfanew = u32::from_le_bytes([data[0x3C], data[0x3D], data[0x3E], data[0x3F]]) as usize;
    if e_lfanew > data.len().saturating_sub(6) || e_lfanew > 0x1000 {
        return false;
    }
    &data[e_lfanew..e_lfanew + 4] == b"PE\0\0"
        && u16::from_le_bytes([data[e_lfanew + 4], data[e_lfanew + 5]]) == 0x8664
}

// ---------------------------------------------------------------------------
// SHA-256 (FIPS 180-4). Small and dependency-free; verified against NIST vectors in tests.

pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *s = s.wrapping_add(v);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            Self::compress(&mut self.state, &data[..64]);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 32];
        for (i, v) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }

    pub fn digest(data: &[u8]) -> [u8; 32] {
        let mut h = Self::new();
        h.update(data);
        h.finalize()
    }
}

/// Constant-time comparison for digests.
pub fn digest_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_nist_vectors() {
        assert_eq!(
            to_hex(&Sha256::digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            to_hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            to_hex(&Sha256::digest(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // 1,000,000 x 'a', fed in odd-sized chunks to exercise buffering
        let mut h = Sha256::new();
        let chunk = [b'a'; 997];
        let mut left = 1_000_000usize;
        while left > 0 {
            let n = left.min(chunk.len());
            h.update(&chunk[..n]);
            left -= n;
        }
        assert_eq!(
            to_hex(&h.finalize()),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn version_parse_and_order() {
        assert_eq!(Version::parse("v1.2.3"), Some(Version(1, 2, 3)));
        assert_eq!(Version::parse("10.0.0"), Some(Version(10, 0, 0)));
        for bad in [
            "",
            "v",
            "1.2",
            "1.2.3.4",
            "1.2.3-beta",
            "1..3",
            "01.2.3",
            "1.2.x",
            " v1.2.3x",
            "v1.2.3/../x",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert!(Version(1, 10, 0) > Version(1, 9, 9));
        assert!(Version::current() >= Version(1, 0, 0));
    }

    #[test]
    fn url_validation() {
        assert!(validate_url("https://github.com/a/b").is_some());
        assert!(validate_url("https://GITHUB.com:443/a").is_some());
        for bad in [
            "http://github.com/a",
            "https://github.com.evil.com/a",
            "https://evil.com/github.com",
            "https://user@github.com/a",
            "https://github.com:8443/a",
            "https://github.com\\@evil.com/",
            "https://github.com/a b",
            "https://github.com/\u{202e}",
            "https://../",
            "file:///C:/Windows",
        ] {
            assert!(validate_url(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn release_json_happy_path_and_url_pinning() {
        let json = format!(
            r#"{{"tag_name":"v9.9.9","html_url":"https://github.com/{o}/{r}/releases/tag/v9.9.9",
               "draft":false,"prerelease":false,"body":"notes\u202e!",
               "assets":[
                 {{"name":"{s}","browser_download_url":"https://github.com/{o}/{r}/releases/download/v9.9.9/{s}","size":1000}},
                 {{"name":"{m}","browser_download_url":"https://github.com/{o}/{r}/releases/download/v9.9.9/{m}","size":100}},
                 {{"name":"{g}","browser_download_url":"https://evil.example/{g}","size":100}}]}}"#,
            o = REPO_OWNER,
            r = REPO_NAME,
            s = ASSET_SCR,
            m = ASSET_MANIFEST,
            g = ASSET_MANIFEST_SIG
        );
        let r = parse_release_json(json.as_bytes()).unwrap();
        assert_eq!(r.version, Version(9, 9, 9));
        assert!(r.scr.is_some());
        assert!(r.manifest.is_some());
        assert!(
            r.manifest_sig.is_none(),
            "foreign-host asset URL must be rejected"
        );
        assert!(!r.is_installable());
        assert_eq!(r.notes, "notes!");
    }

    // Fixtures were produced with `tauri signer` (test-only key; its private key was discarded).
    const FIX_MANIFEST: &[u8] = include_bytes!("testdata/fixture.update.json");
    const FIX_SIG: &[u8] = include_bytes!("testdata/fixture.update.json.sig");
    const FIX_PUB: &str = include_str!("testdata/test.key.pub");
    const OTHER_PUB: &str = include_str!("testdata/other.key.pub");

    #[test]
    fn base64_roundtrip_and_rejects() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVsbG8").unwrap(), b"hello");
        for bad in ["a", "aGVs*G8=", "aG==VsbG8", "===="] {
            assert!(base64_decode(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn public_key_formats() {
        assert_eq!(
            parse_public_keys(FIX_PUB).len(),
            1,
            "tauri .key.pub (base64 blob)"
        );
        let raw = unwrap_minisign_text(FIX_PUB).unwrap();
        assert_eq!(
            parse_public_keys(&raw).len(),
            1,
            "minisign.pub 2-line format"
        );
        let key_line = raw.lines().nth(1).unwrap();
        assert_eq!(
            parse_public_keys(&format!("# c\n{key_line}\n")).len(),
            1,
            "bare RW line"
        );
        assert_eq!(
            parse_public_keys(&format!("{FIX_PUB}\n{OTHER_PUB}")).len(),
            2,
            "rotation"
        );
        assert!(parse_public_keys("# only comments\n\n").is_empty());
    }

    /// Release gate: CI sets BA_REQUIRE_UPDATER_KEY=1 so a release can never ship without a
    /// trusted public key (users would be unable to auto-update from it).
    #[test]
    fn release_requires_updater_key() {
        if std::env::var("BA_REQUIRE_UPDATER_KEY").as_deref() == Ok("1") {
            assert!(
                !embedded_public_keys().is_empty(),
                "assets/updater.pub has no valid minisign public key"
            );
        }
    }

    #[test]
    fn manifest_signature_verification() {
        let keys = parse_public_keys(FIX_PUB);
        let v = verify_manifest(
            FIX_MANIFEST,
            FIX_SIG,
            &keys,
            Some(Version(9, 9, 9)),
            Version(1, 0, 0),
        )
        .expect("valid fixture");
        assert_eq!(v.version, Version(9, 9, 9));
        assert_eq!(v.size, 1024);
        assert_eq!(v.sha256, Sha256::digest(b"fixture"));

        // wrong key
        let other = parse_public_keys(OTHER_PUB);
        assert!(verify_manifest(FIX_MANIFEST, FIX_SIG, &other, None, Version(0, 0, 0)).is_err());
        // no key configured
        assert!(verify_manifest(FIX_MANIFEST, FIX_SIG, &[], None, Version(0, 0, 0)).is_err());
        // tampered manifest (one byte)
        let mut m = FIX_MANIFEST.to_vec();
        let pos = m.iter().position(|&b| b == b'1').unwrap();
        m[pos] = b'2';
        assert!(verify_manifest(&m, FIX_SIG, &keys, None, Version(0, 0, 0)).is_err());
        // tag mismatch (signature reused on another release)
        assert!(verify_manifest(
            FIX_MANIFEST,
            FIX_SIG,
            &keys,
            Some(Version(9, 9, 8)),
            Version(0, 0, 0)
        )
        .is_err());
        // anti-rollback
        assert!(verify_manifest(FIX_MANIFEST, FIX_SIG, &keys, None, Version(9, 9, 9)).is_err());
    }
}
