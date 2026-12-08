fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/black_apple.ico");
    println!("cargo:rerun-if-changed=assets/black_apple_64.rgba");
    println!("cargo:rerun-if-changed=assets/bad_apple_4_3.mp4");
    println!("cargo:rerun-if-changed=assets/bad_apple_16_9.mp4");
    println!("cargo:rerun-if-changed=assets/bad_apple.mp3");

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
                "winhttp.dll",
                "opengl32.dll",
                "dwmapi.dll",
                "uxtheme.dll",
                "comdlg32.dll",
                "avrt.dll",
                "windowscodecs.dll",
                "powrprof.dll",
            ] {
                println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
            }
            println!("cargo:rustc-link-arg-bins=delayimp.lib");
        }
    }
}
