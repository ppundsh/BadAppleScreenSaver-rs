//! Adversarial test harness (modelled on CBXShell-RS `cbx-core/src/adversarial_tests.rs`).
//!
//! Regression tests prove yesterday's bug stays fixed; these oracles flag whole *classes* of
//! bugs for inputs nobody thought of:
//!
//! | Oracle | Catches |
//! | --- | --- |
//! | no panic (`catch_unwind`) | OOB slicing, overflow, `unwrap` on hostile data |
//! | per-case wall-clock budget | algorithmic blow-ups, runaway loops |
//! | allow-list invariants (property tests) | updater URL / host / tag smuggling, path filter bypasses |
//! | numeric invariants | NaN/inf leaking from config, unbounded refraction offsets |
//! | streaming == one-shot | SHA-256 buffering bugs |
//!
//! Attack surfaces covered: GitHub release JSON + `SHA256SUMS.txt` (network), URLs/redirects
//! (network), `config.json` (disk, user-writable), custom media paths, video mask dimensions
//! (custom videos), the Liquid Glass field builder and the blur kernel.
//!
//! The PRNG is deterministic: a failure prints the iteration so it can be replayed.
//! `BA_FUZZ_ITERS=<n>` runs longer campaigns locally.

use crate::config::{is_safe_media_path, Config};
use crate::glass;
use crate::update::logic::*;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Infrastructure

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

fn iters() -> usize {
    std::env::var("BA_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1500)
}

/// Runs `f` under the no-panic and time-budget oracles.
///
/// Budgets are written for optimised builds. `cargo test` builds without optimisation, where
/// hashing / Ed25519 are 10-30x slower, so the budget is widened 10x there. The oracle is meant to
/// catch algorithmic blow-ups (seconds to minutes), not millisecond jitter on a slower machine.
fn oracle<F: FnOnce()>(name: &str, iter: usize, budget: Duration, f: F) {
    let budget = if cfg!(debug_assertions) { budget * 10 } else { budget };
    let t0 = Instant::now();
    let r = catch_unwind(AssertUnwindSafe(f));
    let dt = t0.elapsed();
    assert!(r.is_ok(), "[{name}] panicked at iteration {iter}");
    assert!(
        dt <= budget,
        "[{name}] iteration {iter} took {dt:?} (budget {budget:?})"
    );
}

/// Boundary integers that tend to break length/size handling.
const LYING_NUMBERS: &[&str] = &[
    "0",
    "-1",
    "1",
    "255",
    "256",
    "65535",
    "65536",
    "2147483647",
    "2147483648",
    "4294967295",
    "4294967296",
    "9223372036854775807",
    "18446744073709551615",
    "1e308",
    "-1e308",
    "NaN",
    "1.7976931348623157e309",
    "0.0000000000000000001",
];

const HOSTILE_STRINGS: &[&str] = &[
    "",
    "..\\..\\Windows\\System32\\cmd.exe",
    "\\\\?\\GLOBALROOT\\Device\\HarddiskVolume1",
    "\\\\.\\PhysicalDrive0",
    "C:\\a.mp4:Zone.Identifier",
    "file:///C:/Windows/win.ini",
    "http://127.0.0.1/x.mp4",
    "\\\\attacker\\share\\a.mp4",
    "\u{202E}4pm.exe",
    "CON",
    "a\u{0}b",
    "https://github.com@evil.example/",
    "https://github.com.evil.example/",
    "https://evil.example/?https://github.com/",
];

/// Byte-level mutations: flips, truncation, chunk duplication, splicing a hostile token.
fn mutate(rng: &mut Rng, seed: &[u8], tokens: &[&str]) -> Vec<u8> {
    let mut d = seed.to_vec();
    for _ in 0..1 + rng.below(4) {
        match rng.below(6) {
            0 if !d.is_empty() => {
                let i = rng.below(d.len());
                d[i] ^= 1 << rng.below(8);
            }
            1 if !d.is_empty() => {
                let n = rng.below(d.len());
                d.truncate(n);
            }
            2 if !d.is_empty() => {
                let a = rng.below(d.len());
                let b = (a + 1 + rng.below(64)).min(d.len());
                let chunk = d[a..b].to_vec();
                for _ in 0..1 + rng.below(50) {
                    d.splice(a..a, chunk.iter().copied());
                }
            }
            3 => {
                let t = rng.pick(tokens).as_bytes().to_vec();
                let at = rng.below(d.len() + 1);
                d.splice(at..at, t);
            }
            4 => {
                let t = rng.pick(LYING_NUMBERS).as_bytes().to_vec();
                let at = rng.below(d.len() + 1);
                d.splice(at..at, t);
            }
            _ => {
                let at = rng.below(d.len() + 1);
                d.insert(at, rng.next() as u8);
            }
        }
    }
    d
}

// ---------------------------------------------------------------------------
// Updater: release JSON

fn release_seed(tag: &str) -> String {
    format!(
        r#"{{"tag_name":"{tag}","html_url":"https://github.com/{o}/{r}/releases/tag/{tag}",
           "draft":false,"prerelease":false,"body":"Changes",
           "assets":[
             {{"name":"{s}","browser_download_url":"{su}","size":89000000}},
             {{"name":"{m}","browser_download_url":"{mu}","size":200}},
             {{"name":"{g}","browser_download_url":"{gu}","size":400}}]}}"#,
        o = REPO_OWNER,
        r = REPO_NAME,
        s = ASSET_SCR,
        m = ASSET_MANIFEST,
        g = ASSET_MANIFEST_SIG,
        su = expected_asset_url(tag, ASSET_SCR),
        mu = expected_asset_url(tag, ASSET_MANIFEST),
        gu = expected_asset_url(tag, ASSET_MANIFEST_SIG),
    )
}

#[test]
fn adv_release_json_never_panics_and_only_yields_pinned_urls() {
    let mut rng = Rng(0xBAD_A991E);
    let seed = release_seed("v2.0.0");
    let tokens: Vec<&str> = HOSTILE_STRINGS
        .iter()
        .copied()
        .chain([
            "\"assets\":[]",
            "\"draft\":true",
            "\"prerelease\":true",
            "\"tag_name\":\"v9.9.9/../../x\"",
            "\"tag_name\":\"v1.2.3-rc1\"",
            "\"size\":18446744073709551615",
            "[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[",
            "\"browser_download_url\":\"https://objects.githubusercontent.com/x\"",
        ])
        .collect();
    for i in 0..iters() {
        let input = mutate(&mut rng, seed.as_bytes(), &tokens);
        oracle("release_json", i, Duration::from_millis(250), || {
            if let Ok(info) = parse_release_json(&input) {
                // Invariants for anything we accept:
                assert!(Version::parse(&info.tag).is_some());
                for (asset, name, max) in [
                    (&info.scr, ASSET_SCR, MAX_SCR_BYTES),
                    (&info.manifest, ASSET_MANIFEST, MAX_MANIFEST_BYTES),
                    (&info.manifest_sig, ASSET_MANIFEST_SIG, MAX_SIG_BYTES),
                ] {
                    if let Some(a) = asset {
                        assert_eq!(a.url, expected_asset_url(&info.tag, name), "iteration {i}");
                        let u = validate_url(&a.url).expect("pinned URL must validate");
                        assert_eq!(u.host, "github.com");
                        assert!(a.size > 0 && a.size <= max as u64);
                    }
                }
                assert!(info.html_url.starts_with("https://github.com/"));
                assert!(!info
                    .notes
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t'));
                assert!(info.notes.chars().count() <= 2001);
            }
        });
    }
}

#[test]
fn adv_release_json_rejects_oversize_and_deep_nesting() {
    let big = vec![b' '; MAX_API_BYTES + 1];
    assert!(parse_release_json(&big).is_err());
    let deep = "[".repeat(100_000);
    oracle("deep_json", 0, Duration::from_secs(2), || {
        assert!(parse_release_json(deep.as_bytes()).is_err());
    });
}

// ---------------------------------------------------------------------------
// Updater: URLs / redirects

#[test]
fn adv_url_validator_properties() {
    let mut rng = Rng(0x00C0_FFEE);
    let seeds = [
        "https://github.com/ppundsh/BadAppleScreenSaver-rs/releases/download/v1.0.0/a.scr",
        "https://objects.githubusercontent.com/github-production-release-asset/1?x=y",
        "https://api.github.com/repos/a/b/releases/latest",
    ];
    for i in 0..iters() * 2 {
        let seed = *rng.pick(&seeds);
        let input = mutate(&mut rng, seed.as_bytes(), HOSTILE_STRINGS);
        let s = String::from_utf8_lossy(&input).into_owned();
        oracle("url", i, Duration::from_millis(50), || {
            if let Some(u) = validate_url(&s) {
                assert!(s.starts_with("https://"), "{s}");
                assert!(is_allowed_host(&u.host), "{s}");
                assert!(!u.host.contains('@') && !u.host.contains(':'), "{s}");
                assert!(u.path.starts_with('/'), "{s}");
                assert!(
                    !s.bytes().any(|b| b <= 0x20 || b >= 0x7F || b == b'\\'),
                    "{s}"
                );
                // The authority part must be exactly the host (optionally :443).
                let auth = s["https://".len()..].split(['/', '?', '#']).next().unwrap();
                assert!(
                    auth.eq_ignore_ascii_case(&u.host)
                        || auth.eq_ignore_ascii_case(&format!("{}:443", u.host)),
                    "{s}"
                );
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Updater: SHA256SUMS + digest

// ---------------------------------------------------------------------------
// Updater: minisign signature over the update manifest

const FIX_MANIFEST: &[u8] = include_bytes!("update/testdata/fixture.update.json");
const FIX_SIG: &[u8] = include_bytes!("update/testdata/fixture.update.json.sig");
const FIX_PUB: &str = include_str!("update/testdata/test.key.pub");

/// Core property: ANY change to the signed manifest or to the signature must be rejected,
/// and hostile signature/manifest bytes must never panic.
#[test]
fn adv_signed_manifest_rejects_every_mutation() {
    let keys = parse_public_keys(FIX_PUB);
    assert!(verify_manifest(FIX_MANIFEST, FIX_SIG, &keys, None, Version(0, 0, 0)).is_ok());
    let raw_sig = unwrap_minisign_text(std::str::from_utf8(FIX_SIG).unwrap()).unwrap();
    let mut rng = Rng(0x5161_5161);
    let tokens = [
        "\"version\":\"99.0.0\"",
        "\"sha256\":\"00\"",
        "trusted comment: ",
        "RWQ",
        "\n",
        "==",
    ];
    for i in 0..iters() {
        // (a) mutate the manifest, keep the genuine signature
        let m = mutate(&mut rng, FIX_MANIFEST, &tokens);
        // (b) mutate the signature: raw minisign text, or its base64 (tauri) wrapping
        let sig_src: Vec<u8> = if rng.below(2) == 0 {
            raw_sig.as_bytes().to_vec()
        } else {
            FIX_SIG.to_vec()
        };
        let sg = mutate(&mut rng, &sig_src, &tokens);
        oracle("minisign", i, Duration::from_millis(100), || {
            if m != FIX_MANIFEST {
                assert!(
                    verify_manifest(&m, FIX_SIG, &keys, None, Version(0, 0, 0)).is_err(),
                    "iteration {i}: tampered manifest accepted"
                );
            }
            if let Ok(v) = verify_manifest(FIX_MANIFEST, &sg, &keys, None, Version(0, 0, 0)) {
                // A mutated signature may only verify if it is semantically the same signature
                // (e.g. whitespace / base64 padding changes) -- the result must be identical.
                assert_eq!(v.version, Version(9, 9, 9), "iteration {i}");
            }
            let _ = parse_public_keys(&String::from_utf8_lossy(&sg));
        });
    }
}

/// YubiKey approval: hostile armor / packets never panic, and an approval never verifies for
/// any other version, binary hash or key set. (Mutated *unhashed* parts of a genuine signature
/// may still verify -- they are not signed by design -- but only for the original statement.)
#[test]
fn adv_release_approval_is_bound_and_robust() {
    use crate::update::approval::{parse_approver_keys, tests as fx, verify_approval};
    let keys = parse_approver_keys(fx::APPROVERS);
    let good = fx::fixture_hash();
    let mut rng = Rng(0xA99_0A1);
    let seeds = [fx::SIG_SHA512, fx::SIG_SHA256, fx::SIG_SUBKEY];
    let tokens = ["-----BEGIN PGP SIGNATURE-----", "\n\n", "=", "iHUE", "\r\n", "A"];
    for i in 0..iters() {
        let seed = *rng.pick(&seeds);
        let m = mutate(&mut rng, seed.as_bytes(), &tokens);
        let mut other_hash = good;
        other_hash[rng.below(32)] ^= 1 << rng.below(8);
        let other_ver = Version(1, 2, 3 + 1 + rng.below(5) as u32);
        oracle("approval", i, Duration::from_millis(50), || {
            let _ = verify_approval(&m, Version(1, 2, 3), &good, &keys);
            assert!(
                verify_approval(&m, Version(1, 2, 3), &other_hash, &keys).is_err(),
                "iteration {i}: approval accepted for another binary"
            );
            assert!(
                verify_approval(&m, other_ver, &good, &keys).is_err(),
                "iteration {i}: approval accepted for another version"
            );
            assert!(verify_approval(&m, Version(1, 2, 3), &good, &[]).is_err());
            let _ = parse_approver_keys(&String::from_utf8_lossy(&m));
        });
    }
}

#[test]
fn adv_public_key_parser_never_panics() {
    let mut rng = Rng(0x0_9E7);
    for i in 0..iters() {
        let m = mutate(
            &mut rng,
            FIX_PUB.as_bytes(),
            &["#", "\n", "untrusted comment:", "RWQ"],
        );
        let s = String::from_utf8_lossy(&m).into_owned();
        oracle("pubkey", i, Duration::from_millis(20), || {
            let _ = parse_public_keys(&s);
            let _ = base64_decode(&s);
        });
    }
}

#[test]
fn adv_sha256_streaming_matches_one_shot() {
    let mut rng = Rng(42);
    for i in 0..200 {
        let len = rng.below(5000);
        let data: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        let one = Sha256::digest(&data);
        let mut h = Sha256::new();
        let mut off = 0;
        while off < data.len() {
            let n = (1 + rng.below(130)).min(data.len() - off);
            h.update(&data[off..off + n]);
            off += n;
        }
        assert!(digest_eq(&one, &h.finalize()), "iteration {i}");
    }
}

#[test]
fn adv_pe_sniffer_never_panics() {
    let mut rng = Rng(7);
    let mut pe = vec![0u8; 0x400];
    pe[..2].copy_from_slice(b"MZ");
    pe[0x3C] = 0x80;
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    pe[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
    assert!(looks_like_pe64(&pe));
    for i in 0..iters() {
        let m = mutate(&mut rng, &pe, &["MZ", "PE\0\0"]);
        oracle("pe", i, Duration::from_millis(20), || {
            let _ = looks_like_pe64(&m);
        });
    }
}

#[test]
fn adv_version_parser() {
    let mut rng = Rng(99);
    for i in 0..iters() {
        let m = mutate(&mut rng, b"v1.2.3", LYING_NUMBERS);
        let s = String::from_utf8_lossy(&m).into_owned();
        oracle("version", i, Duration::from_millis(10), || {
            if let Some(v) = Version::parse(&s) {
                // Round-trip must be canonical: no smuggled characters survive.
                let canon = v.to_string();
                let t = s.trim().trim_start_matches(['v', 'V']);
                assert_eq!(canon, t, "{s:?}");
            }
        });
    }
}

// ---------------------------------------------------------------------------
// config.json (user-writable, may be edited by hand or by other software)

#[test]
fn adv_config_json_sanitizes_everything() {
    let mut rng = Rng(0xC0F1_6000);
    let seed = serde_json::to_string(&Config::default()).unwrap();
    let tokens: Vec<&str> = HOSTILE_STRINGS
        .iter()
        .copied()
        .chain([
            "\"blur_radius\":4294967295,",
            "\"glass_strength\":1e39,",
            "\"bg_dim_opacity\":-5,",
            "\"audio_volume\":NaN,",
            "\"custom_video_path\":\"http://evil/x.mp4\",",
            "\"custom_audio_path\":\"\\\\\\\\.\\\\pipe\\\\x\",",
        ])
        .collect();
    for i in 0..iters() {
        let input = mutate(&mut rng, seed.as_bytes(), &tokens);
        oracle("config", i, Duration::from_millis(50), || {
            if let Ok(mut c) = serde_json::from_slice::<Config>(&input) {
                c.sanitize();
                assert!(c.blur_radius <= 60);
                for f in [c.glass_strength, c.bg_dim_opacity, c.audio_volume] {
                    assert!(f.is_finite() && f >= 0.0, "iteration {i}: {f}");
                }
                assert!(
                    c.glass_strength <= 2.0 && c.bg_dim_opacity <= 0.95 && c.audio_volume <= 1.0
                );
                for p in [&c.custom_audio_path, &c.custom_video_path]
                    .into_iter()
                    .flatten()
                {
                    assert!(is_safe_media_path(p), "iteration {i}: {p:?}");
                }
            }
        });
    }
}

#[test]
fn adv_media_path_filter_properties() {
    let mut rng = Rng(0xFA7);
    for i in 0..iters() * 2 {
        let seed = *rng.pick(&["C:\\Videos\\a.mp4", "\\\\nas\\v\\a.mp4", "D:/x/y.m4v"]);
        let m = mutate(&mut rng, seed.as_bytes(), HOSTILE_STRINGS);
        let s = String::from_utf8_lossy(&m).into_owned();
        oracle("media_path", i, Duration::from_millis(10), || {
            if is_safe_media_path(&s) {
                let n = s.replace('/', "\\");
                assert!(!s.contains("://"), "{s:?}");
                assert!(!s.chars().any(|c| c.is_control()), "{s:?}");
                assert!(
                    !n.starts_with("\\\\.\\")
                        && !n.starts_with("\\\\?\\")
                        && !n.starts_with("\\??\\"),
                    "{s:?}"
                );
                assert!(s.matches(':').count() <= 1, "ADS smuggling: {s:?}");
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Liquid Glass field (custom videos control mask size & content)

#[test]
fn adv_glass_field_bounded_for_hostile_masks() {
    let mut rng = Rng(0x61A55);
    let dims = [
        (1, 1),
        (2, 3),
        (16, 16),
        (17, 9999),
        (8192, 16),
        (16, 8192),
        (1920, 1080),
        (333, 777),
    ];
    for i in 0..300 {
        let (w, h) = *rng.pick(&dims);
        let short = rng.below(4) == 0;
        let len = if short { rng.below(w * h) } else { w * h };
        let mode = rng.below(4);
        let mask: Vec<u8> = (0..len)
            .map(|k| match mode {
                0 => rng.next() as u8,
                1 => {
                    if (k / 7) % 2 == 0 {
                        255
                    } else {
                        0
                    }
                }
                2 => 255,
                _ => 0,
            })
            .collect();
        let strength = *rng.pick(&[0.0f32, 0.5, 1.0, 2.0, 50.0, -1.0, f32::NAN, f32::INFINITY]);
        oracle("glass", i, Duration::from_millis(400), || {
            if let Some(f) = glass::build_field(&mask, w, h, rng.below(2) == 0, strength) {
                assert!(!short, "short mask must be rejected");
                let cap = 64 * 256;
                assert!(f.dx.iter().chain(f.dy.iter()).all(|v| v.abs() <= cap));
                assert!(f.spec.iter().all(|v| v.abs() <= 255));
                let xs =
                    glass::build_grid_map((0..50).map(|x| x as f32 * w as f32 / 50.0), w, f.gw);
                let ys =
                    glass::build_grid_map((0..50).map(|y| y as f32 * h as f32 / 50.0), h, f.gh);
                for sy in &ys {
                    for sx in &xs {
                        let (dx, dy, _) = f.sample(sx, sy);
                        assert!(dx.abs() <= 64 && dy.abs() <= 64);
                    }
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Blur kernel (Windows-only module because it also owns the GDI capture)

#[cfg(windows)]
#[test]
fn adv_blur_handles_tiny_odd_and_short_buffers() {
    use crate::blur::blur_and_dim_bgra;
    let mut rng = Rng(0xB1);
    for i in 0..200 {
        let w = 1 + rng.below(70);
        let h = 1 + rng.below(70);
        let len = if rng.below(5) == 0 {
            rng.below(w * h * 4)
        } else {
            w * h * 4
        };
        let mut buf: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        let r = *rng.pick(&[0u32, 1, 5, 6, 16, 60, 1000, u32::MAX]);
        let dim = *rng.pick(&[0.0f32, 0.5, 2.0, -1.0, f32::NAN]);
        oracle("blur", i, Duration::from_millis(500), || {
            blur_and_dim_bgra(&mut buf, w, h, r, dim);
        });
    }
}

// ---------------------------------------------------------------------------
// Wallpaper fallback (secure-desktop background): hostile image sizes / layouts

#[test]
fn adv_wallpaper_compose_bounded() {
    use crate::wallpaper::{capture_looks_blank, compose, Canvas, WallStyle};
    let mut rng = Rng(0x00DE_5C70);
    let styles = [
        WallStyle::Fill,
        WallStyle::Fit,
        WallStyle::Stretch,
        WallStyle::Center,
        WallStyle::Tile,
        WallStyle::Span,
    ];
    let img_dims = [
        (1, 1),
        (1, 3000),
        (3000, 1),
        (7, 5),
        (640, 360),
        (15361, 2),
        (0, 10),
    ];
    let mon_dims = [(1, 1), (3, 2), (320, 180), (1366, 768), (17000, 10), (0, 5)];
    for i in 0..400 {
        let (iw, ih) = *rng.pick(&img_dims);
        let (mw, mh) = *rng.pick(&mon_dims);
        let style = *rng.pick(&styles);
        let need = iw * ih * 4;
        let len = if rng.below(4) == 0 {
            rng.below(need + 1)
        } else {
            need
        };
        let img: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        let canvas = Canvas {
            w: *rng.pick(&[0usize, 1, mw, mw * 2, 70000]),
            h: *rng.pick(&[0usize, 1, mh, mh * 3]),
            off_x: *rng.pick(&[0usize, mw, usize::MAX / 2]),
            off_y: *rng.pick(&[0usize, mh, 12345]),
        };
        let bg = [rng.next() as u8, rng.next() as u8, rng.next() as u8];
        oracle("wallpaper", i, Duration::from_millis(1500), || {
            if let Some(out) = compose(&img, iw, ih, style, mw, mh, canvas, bg) {
                assert_eq!(out.len(), mw * mh * 4, "iteration {i}");
                assert!(out.chunks_exact(4).all(|p| p[3] == 255));
                assert!(len >= need && iw > 0 && ih > 0);
            }
            let _ = capture_looks_blank(&img, iw, ih);
        });
    }
}

// ---------------------------------------------------------------------------
// Idle watcher: trigger rules and the autostart (HKCU\...\Run) command line

#[test]
fn adv_idle_trigger_never_fires_when_suppressed() {
    use crate::idle::{should_trigger, Arm, Suppress};
    let mut rng = Rng(0x1D1E);
    for i in 0..iters() * 4 {
        let sup = Suppress {
            display_required: rng.below(4) == 0,
            busy: rng.below(4) == 0,
            not_on_user_desktop: rng.below(4) == 0,
            windows_saver_running: rng.below(4) == 0,
        };
        let arm = Arm { armed: rng.below(3) != 0, launch_input_tick: rng.next() as u32 };
        let running = rng.below(4) == 0;
        let minutes = rng.next() as u32 % 300;
        let idle = rng.next() % (400 * 60_000);
        let fired = should_trigger(idle, minutes, &arm, running, &sup);
        if fired {
            assert!(!sup.any() && arm.armed && !running, "iteration {i}");
            assert!(idle >= minutes.clamp(1, 240) as u64 * 60_000, "iteration {i}");
        }
    }
}

#[test]
fn adv_run_key_command_is_always_safely_quoted() {
    use crate::idle::run_key_command;
    let mut rng = Rng(0x0A17);
    let seeds = [r"C:\Windows\System32\BadAppleScreenSaver-rs.scr", r"\\nas\s\a.scr", r"D:\x y\b.scr"];
    let helpers = [
        r"C:\Users\example\AppData\Local\BadAppleScreenSaver-rs\BadAppleScreenSaver-rs-autostart.exe",
        r"D:\x y\h.exe",
    ];
    let tokens = ["\"", " /s", "\u{0}", "\r\n", "&calc", "\\", "%PATH%", "^", "\u{202E}", "\u{e9}"];
    for i in 0..iters() * 2 {
        let seed = *rng.pick(&seeds);
        let m = mutate(&mut rng, seed.as_bytes(), &tokens);
        let p = String::from_utf8_lossy(&m).into_owned();
        let hseed = *rng.pick(&helpers);
        let hm = mutate(&mut rng, hseed.as_bytes(), &tokens);
        let h = if rng.below(2) == 0 {
            String::from_utf8_lossy(&hm).into_owned()
        } else {
            helpers[0].to_string()
        };
        oracle("run_key", i, Duration::from_millis(10), || {
            if let Some(cmd) = run_key_command(&h, &p) {
                assert_eq!(cmd, format!("\"{h}\" \"{p}\""), "{cmd:?}");
                assert_eq!(cmd.matches('"').count(), 4, "argument injection: {cmd:?}");
                assert!(!cmd.chars().any(|c| c.is_control()), "{cmd:?}");
                assert!(h.to_ascii_lowercase().ends_with(".exe"), "{cmd:?}");
                assert!(p.to_ascii_lowercase().ends_with(".scr"), "{cmd:?}");
            }
        });
    }
}

#[test]
fn adv_device_arrival_policy() {
    use crate::idle::{arrival_should_lock, classify_interface, DeviceKind};
    let mut rng = Rng(0xDE71CE);
    for i in 0..iters() * 4 {
        let g = ((rng.next() as u128) << 64) | rng.next() as u128;
        let kind = classify_interface(g);
        // Random GUIDs are "other" devices: they must lock whenever the option is on.
        if kind == DeviceKind::Other {
            assert!(arrival_should_lock(kind, true), "iteration {i}");
        }
        // Input devices lock regardless of the option (BadUSB defence).
        assert!(arrival_should_lock(DeviceKind::Input, rng.below(2) == 0));
    }
}
