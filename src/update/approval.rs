//! Second, independent release signature: the maintainer's **YubiKey (OpenPGP) approval**.
//!
//! The minisign key that signs the update manifest lives in GitHub (Environment secret). If the
//! GitHub account, the workflow or that secret were compromised, an attacker could publish a
//! correctly signed malicious update. So every release additionally needs a detached OpenPGP
//! signature made on the maintainer's own machine with the signing key stored on a YubiKey
//! (PIN, and touch when `ykman openpgp keys set-touch sig on` is set; the key cannot be exported).
//!
//! Signed statement (exact bytes, LF line endings):
//!
//! ```text
//! badapple-rs-release
//! version=<X.Y.Z>
//! sha256=<lower-case hex SHA-256 of BadAppleScreenSaver-rs.scr>
//! ```
//!
//! The updater rebuilds this text from the *downloaded* `.scr` and the signed manifest version,
//! so an approval can never be replayed for another build or version. Approver keys come from
//! `assets/release-approvers.pub` (compiled in), one per line, as printed by
//! `gpg --export-ssh-key <KEYID>!` prefixed with `openpgp` — key material only, no e-mail.
//! Once that file lists a key, updates without a valid approval are refused.
//!
//! Same scheme as the maintainer's other project (CBXShell-RS). Pure Rust, no Win32, so it is
//! covered by unit and adversarial tests.

use super::logic::{base64_decode, to_hex, Version};

/// First line of the approval statement (domain separation from other projects).
pub const APPROVAL_NAMESPACE: &str = "badapple-rs-release";
/// Release asset carrying the armored detached signature (`gpg --armor --detach-sign`).
pub const ASSET_APPROVAL: &str = "BadAppleScreenSaver-rs.approval.asc";
pub const MAX_APPROVAL_BYTES: usize = 8 * 1024;
/// Maintainer YubiKey keys trusted by this build.
pub const RELEASE_APPROVERS: &str = include_str!("../../assets/release-approvers.pub");

const OPENPGP_PREFIX: &str = "openpgp";
const PGP_ALGO_EDDSA_LEGACY: u8 = 22;
const PGP_ALGO_ED25519: u8 = 27;
const PGP_HASH_SHA256: u8 = 8;
const PGP_HASH_SHA512: u8 = 10;

/// Exact bytes the maintainer signs for a release.
pub fn approval_statement(version: Version, scr_sha256: &[u8; 32]) -> String {
    format!(
        "{APPROVAL_NAMESPACE}\nversion={version}\nsha256={}\n",
        to_hex(scr_sha256)
    )
}

/// Ed25519 public keys of the approvers listed in a `release-approvers.pub`-style file.
pub fn parse_approver_keys(file: &str) -> Vec<[u8; 32]> {
    let mut out = Vec::new();
    for line in file.lines().map(str::trim) {
        if line.starts_with('#') || line.len() > 4096 {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() < 3 || tokens[0] != OPENPGP_PREFIX || tokens[1] != "ssh-ed25519" {
            continue;
        }
        let Some(blob) = base64_decode(tokens[2]) else {
            continue;
        };
        let mut w = Wire { b: &blob, i: 0 };
        let parsed = (|| -> Option<[u8; 32]> {
            if w.string()? != b"ssh-ed25519" {
                return None;
            }
            let pk = w.string()?;
            if pk.len() != 32 || !w.done() {
                return None;
            }
            let mut k = [0u8; 32];
            k.copy_from_slice(pk);
            Some(k)
        })();
        if let Some(k) = parsed {
            if !out.contains(&k) {
                out.push(k);
            }
        }
    }
    out
}

/// Approver keys compiled into this build.
pub fn embedded_approver_keys() -> Vec<[u8; 32]> {
    parse_approver_keys(RELEASE_APPROVERS)
}

/// True when this build refuses updates that lack a YubiKey approval.
pub fn approval_required() -> bool {
    !embedded_approver_keys().is_empty()
}

struct Wire<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Wire<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.i.checked_add(n).filter(|e| *e <= self.b.len())?;
        let s = &self.b[self.i..end];
        self.i = end;
        Some(s)
    }
    fn u16(&mut self) -> Option<usize> {
        let b = self.bytes(2)?;
        Some(u16::from_be_bytes([b[0], b[1]]) as usize)
    }
    fn string(&mut self) -> Option<&'a [u8]> {
        let b = self.bytes(4)?;
        let n = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
        self.bytes(n)
    }
    fn done(&self) -> bool {
        self.i == self.b.len()
    }
}

/// ASCII armor → binary. Only `-----BEGIN PGP SIGNATURE-----` blocks are accepted.
fn dearmor_signature(armored: &str) -> Option<Vec<u8>> {
    const BEGIN: &str = "-----BEGIN PGP SIGNATURE-----";
    let mut lines = armored.lines().map(str::trim).skip_while(|l| *l != BEGIN).skip(1);
    // Armor headers (e.g. "Comment: …") end at the first blank line.
    for l in lines.by_ref() {
        if l.is_empty() {
            break;
        }
    }
    let body: String = lines
        .take_while(|l| !l.starts_with("-----END") && !l.starts_with('='))
        .collect();
    if body.is_empty() || body.len() > MAX_APPROVAL_BYTES {
        return None;
    }
    base64_decode(&body)
}

/// First packet of an OpenPGP stream: (tag, body). The whole input must be that one packet.
fn single_packet(b: &[u8]) -> Result<(u8, &[u8]), String> {
    let ctb = *b.first().ok_or("empty signature")?;
    if ctb & 0x80 == 0 {
        return Err("bad packet header".into());
    }
    let (tag, start, len) = if ctb & 0x40 != 0 {
        let o1 = *b.get(1).ok_or("truncated")? as usize;
        match o1 {
            0..=191 => (ctb & 0x3F, 2, o1),
            192..=223 => {
                let o2 = *b.get(2).ok_or("truncated")? as usize;
                (ctb & 0x3F, 3, ((o1 - 192) << 8) + o2 + 192)
            }
            255 => {
                let l = b.get(2..6).ok_or("truncated")?;
                (
                    ctb & 0x3F,
                    6,
                    u32::from_be_bytes([l[0], l[1], l[2], l[3]]) as usize,
                )
            }
            _ => return Err("partial packet lengths are not supported".into()),
        }
    } else {
        let n = match ctb & 3 {
            0 => 1,
            1 => 2,
            2 => 4,
            _ => return Err("indeterminate packet length".into()),
        };
        let l = b.get(1..1 + n).ok_or("truncated")?;
        let len = l.iter().fold(0usize, |acc, &x| (acc << 8) | x as usize);
        ((ctb >> 2) & 0x0F, 1 + n, len)
    };
    let end = start.checked_add(len).ok_or("bad length")?;
    let body = b.get(start..end).ok_or("truncated packet")?;
    if end != b.len() {
        return Err("unexpected data after the signature packet".into());
    }
    Ok((tag, body))
}

/// Parses an armored OpenPGP v4 Ed25519 binary-document signature over `message`.
/// Returns (digest that was signed, raw 64-byte signature) after all structural checks,
/// including the 16-bit digest prefix that GnuPG stores in the packet.
fn parse_signature(armored: &str, message: &[u8]) -> Result<(Vec<u8>, [u8; 64]), String> {
    let raw = dearmor_signature(armored).ok_or("approval is not an OpenPGP signature")?;
    let (tag, body) = single_packet(&raw)?;
    if tag != 2 || body.first() != Some(&4) {
        return Err("unsupported OpenPGP signature packet".into());
    }
    let sig_type = *body.get(1).ok_or("truncated")?;
    let algo = *body.get(2).ok_or("truncated")?;
    let hash_alg = *body.get(3).ok_or("truncated")?;
    if sig_type != 0x00 {
        return Err("approval must be a binary-document signature (no --textmode / --clearsign)".into());
    }
    let mut w = Wire { b: body, i: 4 };
    let hashed_len = w.u16().ok_or("truncated")?;
    w.bytes(hashed_len).ok_or("truncated")?;
    let hashed_end = w.i;
    let unhashed_len = w.u16().ok_or("truncated")?;
    w.bytes(unhashed_len).ok_or("truncated")?;
    let left16 = w.bytes(2).ok_or("truncated")?;
    let mut signature = [0u8; 64];
    match algo {
        PGP_ALGO_EDDSA_LEGACY => {
            for half in 0..2 {
                let bits = w.u16().ok_or("truncated")?;
                let v = w.bytes(bits.div_ceil(8)).ok_or("truncated")?;
                if v.len() > 32 {
                    return Err("malformed EdDSA value".into());
                }
                // MPIs drop leading zero bytes; restore the fixed 32-byte width.
                signature[half * 32 + 32 - v.len()..half * 32 + 32].copy_from_slice(v);
            }
        }
        PGP_ALGO_ED25519 => signature.copy_from_slice(w.bytes(64).ok_or("truncated")?),
        _ => return Err("approval key is not Ed25519".into()),
    }
    if !w.done() {
        return Err("trailing data in signature".into());
    }
    let mut hashed = message.to_vec();
    hashed.extend_from_slice(&body[..hashed_end]);
    hashed.extend_from_slice(&[0x04, 0xFF]);
    hashed.extend_from_slice(&(hashed_end as u32).to_be_bytes());
    let digest: Vec<u8> = match hash_alg {
        PGP_HASH_SHA256 => super::logic::Sha256::digest(&hashed).to_vec(),
        PGP_HASH_SHA512 => sha512(&hashed).to_vec(),
        _ => return Err("unsupported OpenPGP hash algorithm".into()),
    };
    if digest[..2] != *left16 {
        return Err("approval does not match this release".into());
    }
    Ok((digest, signature))
}

/// Verifies `approval` (armored detached signature) for this exact version + `.scr` hash
/// against `keys`. Ok only when one of the keys produced a valid Ed25519 signature.
pub fn verify_approval(
    approval: &[u8],
    version: Version,
    scr_sha256: &[u8; 32],
    keys: &[[u8; 32]],
) -> Result<(), String> {
    if keys.is_empty() {
        return Err("no release approver keys".into());
    }
    if approval.len() > MAX_APPROVAL_BYTES {
        return Err("approval too large".into());
    }
    let text = std::str::from_utf8(approval).map_err(|_| "approval is not text")?;
    let statement = approval_statement(version, scr_sha256);
    let (digest, sig) = parse_signature(text, statement.as_bytes())?;
    let Ok(sig) = ed25519_compact::Signature::from_slice(&sig) else {
        return Err("malformed signature".into());
    };
    for k in keys {
        if let Ok(pk) = ed25519_compact::PublicKey::from_slice(k) {
            if pk.verify(&digest, &sig).is_ok() {
                return Ok(());
            }
        }
    }
    Err("approval was not signed by a release approver key".into())
}

// ---------------------------------------------------------------------------
// SHA-512 (FIPS 180-4), only for OpenPGP digests.

const K512: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
    0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
    0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
    0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
    0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
    0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
    0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
    0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

pub fn sha512(data: &[u8]) -> [u8; 64] {
    let mut h: [u64; 8] = [
        0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
        0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u128).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 128 != 112 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(128) {
        let mut w = [0u64; 80];
        for (i, word) in chunk.chunks_exact(8).enumerate() {
            w[i] = u64::from_be_bytes(word.try_into().unwrap());
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K512[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 64];
    for (i, v) in h.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&v.to_be_bytes());
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::update::logic::Sha256;

    // Real GnuPG 2.4 output with throw-away test keys (private keys discarded):
    // key A = Ed25519 primary key that signs; key B = certify-only primary with an Ed25519
    // signing subkey. Statement: version 1.2.3, sha256("installer").
    pub const APPROVERS: &str = include_str!("testdata/approvers.test.pub");
    pub const SIG_SHA512: &str = include_str!("testdata/approval.sha512.asc");
    pub const SIG_SHA256: &str = include_str!("testdata/approval.sha256.asc");
    pub const SIG_SUBKEY: &str = include_str!("testdata/approval.subkey.asc");
    pub const SIG_TEXTMODE: &str = include_str!("testdata/approval.textmode.asc");

    pub fn fixture_hash() -> [u8; 32] {
        Sha256::digest(b"installer")
    }

    #[test]
    fn sha512_matches_reference() {
        assert_eq!(
            to_hex(&sha512(b"abc")),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(to_hex(&sha512(&[0x61; 200]))[..16], *"4b11459c33f52a22");
    }

    #[test]
    fn approver_file_parsing() {
        let keys = parse_approver_keys(APPROVERS);
        assert_eq!(keys.len(), 2);
        // Lines without the `openpgp` prefix (plain SSH keys) are never approvers.
        assert!(parse_approver_keys(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAe2Pc2z8AlkEGHunXcHSBLKp+48iDyfA7olMohJBsFl x"
        )
        .is_empty());
        assert!(parse_approver_keys("# openpgp ssh-ed25519 AAAA\n\n").is_empty());
        // Duplicates collapse.
        let twice = format!("{APPROVERS}{APPROVERS}");
        assert_eq!(parse_approver_keys(&twice).len(), 2);
    }

    #[test]
    fn real_gnupg_approvals_verify() {
        let keys = parse_approver_keys(APPROVERS);
        let v = Version(1, 2, 3);
        for sig in [SIG_SHA512, SIG_SHA256, SIG_SUBKEY] {
            verify_approval(sig.as_bytes(), v, &fixture_hash(), &keys).unwrap();
            // CRLF armor (e.g. edited on Windows) is still accepted.
            let crlf = sig.replace('\n', "\r\n");
            verify_approval(crlf.as_bytes(), v, &fixture_hash(), &keys).unwrap();
        }
    }

    #[test]
    fn approvals_are_bound_to_version_hash_and_keys() {
        let keys = parse_approver_keys(APPROVERS);
        let h = fixture_hash();
        // Other version / other binary / no keys / only the other approver's key.
        assert!(verify_approval(SIG_SHA512.as_bytes(), Version(1, 2, 4), &h, &keys).is_err());
        let evil = Sha256::digest(b"evil");
        assert!(verify_approval(SIG_SHA512.as_bytes(), Version(1, 2, 3), &evil, &keys).is_err());
        assert!(verify_approval(SIG_SHA512.as_bytes(), Version(1, 2, 3), &h, &[]).is_err());
        assert!(verify_approval(SIG_SHA512.as_bytes(), Version(1, 2, 3), &h, &keys[1..]).is_err());
        assert!(verify_approval(SIG_SUBKEY.as_bytes(), Version(1, 2, 3), &h, &keys[..1]).is_err());
        // --textmode signatures (type 0x01) are refused even though GnuPG accepts them.
        assert!(verify_approval(SIG_TEXTMODE.as_bytes(), Version(1, 2, 3), &h, &keys).is_err());
        // Garbage, wrong armor kind, truncated.
        for bad in [
            "".to_string(),
            "garbage".to_string(),
            SIG_SHA512.replace("SIGNATURE", "MESSAGE"),
            SIG_SHA512[..SIG_SHA512.len() / 2].to_string(),
        ] {
            assert!(verify_approval(bad.as_bytes(), Version(1, 2, 3), &h, &keys).is_err());
        }
    }

    #[test]
    fn statement_format_is_stable() {
        assert_eq!(
            approval_statement(Version(1, 2, 3), &fixture_hash()),
            format!(
                "badapple-rs-release\nversion=1.2.3\nsha256={}\n",
                to_hex(&fixture_hash())
            )
        );
    }

    /// Release gate: CI sets BA_REQUIRE_UPDATER_KEY=1, which also requires a YubiKey approver.
    #[test]
    fn release_requires_approver_key() {
        if std::env::var("BA_REQUIRE_UPDATER_KEY").as_deref() == Ok("1") {
            assert!(
                approval_required(),
                "assets/release-approvers.pub has no YubiKey (OpenPGP) approver key"
            );
        }
    }
}
