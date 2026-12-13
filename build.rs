fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/black_apple.ico");
    println!("cargo:rerun-if-changed=assets/black_apple_64.rgba");
    println!("cargo:rerun-if-changed=assets/bad_apple_4_3.mp4");
    println!("cargo:rerun-if-changed=assets/bad_apple_16_9.mp4");
    println!("cargo:rerun-if-changed=assets/bad_apple.mp3");
    println!("cargo:rerun-if-changed=autostart/helper.rs");
    build_autostart_helper();

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/black_apple.ico");
        // Previously app.manifest was tracked but never embedded: no supportedOS, no asInvoker.
        res.set_manifest_file("app.manifest");
        res.set("FileDescription", "Bad Apple!! rs");
        res.set("ProductName", "Bad Apple!! rs");
        res.set("OriginalFilename", "BadAppleScreenSaver-rs.scr");
        res.set("LegalCopyright", "GNU General Public License v3.0 or later");
        res.append_rc_content("STRINGTABLE\nBEGIN\n    1 \"Bad Apple!! rs\"\nEND\n");
        if let Err(e) = res.compile() {
            // On a Windows host a missing rc.exe must not silently ship a binary without
            // icon / manifest. (Cross-host `cargo check` has no resource compiler: warn only.)
            if std::env::var("HOST").map(|h| h.contains("windows")).unwrap_or(false) {
                panic!("failed to compile Windows resources: {e}");
            }
            println!("cargo:warning=Windows resources not compiled: {e}");
        }

        // Same hardening as CBXShell-RS (build_res.rs::harden_exe_linker):
        // * /DEPENDENTLOADFLAG:0x800 = LOAD_LIBRARY_SEARCH_SYSTEM32 for *static* imports, so a
        //   planted dwmapi.dll / mfplat.dll / winhttp.dll next to the .scr (Downloads, USB stick)
        //   is never loaded (binary planting / DLL search-order hijacking).
        // * /PDBALTPATH keeps the build machine's absolute path out of the PE.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
            println!("cargo:rustc-link-arg-bins=/PDBALTPATH:%_PDB%");
            // Delay-load DLLs that only some modes need, so the resident tray watcher (/watch)
            // never maps video decoding, networking or GL into its process. They load on first
            // use, after main() has called SetDefaultDllDirectories(System32), so binary-planting
            // protection still applies. (/DELAYLOAD of a DLL the binary does not import only
            // produces a harmless LNK4199 warning.)
            for dll in [
                "mfplat.dll",
                "mfreadwrite.dll",
                "opengl32.dll",
                "dwmapi.dll",
                "uxtheme.dll",
            ] {
                println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
            }
            println!("cargo:rustc-link-arg-bins=delayimp.lib");
        }
    }
}

/// Compiles autostart/helper.rs (std only) into OUT_DIR/autostart-helper.exe, embedded by
/// src/watcher.rs. Explorer launches Run-key `.scr` entries via the `scrfile` association
/// (`"%1" /S`), which drops `/watch`; the helper is an `.exe` that starts `"<scr>" /watch`.
/// Off a Windows host (cross-checks only) an empty placeholder is written instead and
/// enabling autostart reports an error at runtime.
fn build_autostart_helper() {
    use std::path::PathBuf;
    use std::process::Command;
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("autostart-helper.exe");
    let target = std::env::var("TARGET").unwrap_or_default();
    let host_windows = std::env::var("HOST").map(|h| h.contains("windows")).unwrap_or(false);
    if !(host_windows && target.contains("windows")) {
        std::fs::write(&out, b"").unwrap();
        return;
    }
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let mut cmd = Command::new(rustc);
    cmd.args([
        "--edition=2021",
        "--crate-type=bin",
        "--crate-name=ba_autostart",
        "-C",
        "opt-level=z",
        "-C",
        "panic=abort",
        "-C",
        "codegen-units=1",
        "-C",
        "debuginfo=0",
        "-C",
        "strip=symbols",
        "--target",
        &target,
    ]);
    cmd.arg(format!("--remap-path-prefix={manifest_dir}=."));
    if target.contains("msvc") {
        for a in [
            "/DEPENDENTLOADFLAG:0x800",
            "/MANIFEST:EMBED",
            "/MANIFESTUAC:level='asInvoker' uiAccess='false'",
            "/PDBALTPATH:%_PDB%",
        ] {
            cmd.arg("-C").arg(format!("link-arg={a}"));
        }
    }
    cmd.arg("-o").arg(&out).arg("autostart/helper.rs");
    let status = cmd.status().expect("run rustc for autostart helper");
    assert!(status.success(), "failed to build autostart/helper.rs");
}
