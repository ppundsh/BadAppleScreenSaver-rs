#Requires -Version 5.1
<#
.SYNOPSIS
    Adversarial / hardening gate for Bad Apple!! rs (modelled on CBXShell-RS build.ps1 gates).

.DESCRIPTION
    1. Rust adversarial + unit tests  (src/adversarial_tests.rs; BA_FUZZ_ITERS = -FuzzIters)
    2. Release build with --remap-path-prefix (no build-machine paths in the PE)
    3. PE hardening checks on the release binary:
         ASLR (DYNAMIC_BASE + HIGH_ENTROPY_VA), DEP (NX_COMPAT),
         DependentLoadFlags == 0x800 (LOAD_LIBRARY_SEARCH_SYSTEM32, anti DLL-planting),
         embedded manifest with asInvoker + PerMonitorV2, x64 machine type
    4. Privacy scan: user profile / user name / repo path must not appear (ASCII + UTF-16LE)
    5. Source policy scan:
         network code unreachable from /s and /p modules, no plain http:// endpoints,
         no absolute user paths / e-mail addresses, workflow actions pinned to commit SHAs,
         workflow default permissions read-only
    6. Runtime hostile-input smoke tests (isolated %APPDATA%/%LOCALAPPDATA%):
         hostile config.json files, invalid /p HWNDs, forged / malformed --apply-update and
         --verify-update calls (forged manifest signed by an untrusted key, oversized files).
         Oracle: process exits within the time budget, no crash exit codes
         (0xC0000005 access violation, 0xC0000409 stack buffer overrun / fail-fast, 0xC00000FD
         stack overflow), and the binary is never modified.

.PARAMETER SkipTests     Skip step 1.
.PARAMETER SkipBuild     Skip step 2 (use an existing target\release build).
.PARAMETER SkipRuntime   Skip step 6.
.PARAMETER FuzzIters     Iterations per fuzz target (default 3000).
.EXAMPLE
    .\scripts\adversarial-check.ps1
    .\scripts\adversarial-check.ps1 -FuzzIters 100000 -SkipBuild
#>
param(
    [switch]$SkipTests,
    [switch]$SkipBuild,
    [switch]$SkipRuntime,
    [int]$FuzzIters = 3000
)

$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$Exe = Join-Path $Root 'target\release\BadAppleScreenSaver-rs.exe'
$script:Failures = New-Object System.Collections.Generic.List[string]
$script:Warnings = New-Object System.Collections.Generic.List[string]

function Pass([string]$m) { Write-Host "  [PASS] $m" -ForegroundColor Green }
function Fail([string]$m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failures.Add($m) }
function Warn([string]$m) { Write-Host "  [WARN] $m" -ForegroundColor Yellow; $script:Warnings.Add($m) }
function Step([string]$m) { Write-Host "`n==> $m" -ForegroundColor Cyan }

Push-Location $Root
$savedRustFlags = $env:RUSTFLAGS
$savedIters = $env:BA_FUZZ_ITERS
try {
    # ------------------------------------------------------------------ 1. tests
    if (-not $SkipTests) {
        Step "Rust unit + adversarial tests (BA_FUZZ_ITERS=$FuzzIters)"
        $env:BA_FUZZ_ITERS = "$FuzzIters"
        cargo test --locked -- --test-threads=1
        if ($LASTEXITCODE -ne 0) { Fail "cargo test failed ($LASTEXITCODE)" } else { Pass "cargo test" }
    }

    # ------------------------------------------------------------------ 1b. supply chain
    Step 'Supply chain: cargo deny check (deny.toml)'
    if (Get-Command cargo-deny -ErrorAction SilentlyContinue) {
        cargo deny check
        if ($LASTEXITCODE -ne 0) { Fail "cargo deny check failed ($LASTEXITCODE)" } else { Pass 'cargo deny: advisories, licenses, bans, sources' }
    } else {
        Warn 'cargo-deny not installed (cargo install cargo-deny --locked); CI still runs it'
    }

    # ------------------------------------------------------------------ 2. build
    if (-not $SkipBuild) {
        Step "Release build (path-remapped)"
        $remap = @()
        if ($env:USERPROFILE) { $remap += "--remap-path-prefix=$($env:USERPROFILE)=~" }
        $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } elseif ($env:USERPROFILE) { Join-Path $env:USERPROFILE '.cargo' } else { $null }
        if ($cargoHome) { $remap += "--remap-path-prefix=$cargoHome=/cargo" }
        $remap += "--remap-path-prefix=$Root=/src"
        $env:RUSTFLAGS = (@($savedRustFlags) + $remap | Where-Object { $_ }) -join ' '
        cargo build --release --locked
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed ($LASTEXITCODE)" }
        Pass "release build"
    }
    if (-not (Test-Path $Exe)) { throw "Release binary not found: $Exe (run without -SkipBuild)" }
    $bytes = [IO.File]::ReadAllBytes($Exe)
    $exeHash = (Get-FileHash -Algorithm SHA256 $Exe).Hash

    # ------------------------------------------------------------------ 3. PE hardening
    Step "PE hardening checks ($([math]::Round($bytes.Length / 1MB, 1)) MB)"
    function U16([int]$o) { [BitConverter]::ToUInt16($bytes, $o) }
    function U32([int]$o) { [BitConverter]::ToUInt32($bytes, $o) }
    $peOff = [int](U32 0x3C)
    if ((U32 $peOff) -ne 0x00004550) { throw "Not a PE file" }
    $coff = $peOff + 4
    $machine = U16 $coff
    $numSections = U16 ($coff + 2)
    $optSize = U16 ($coff + 16)
    $opt = $coff + 20
    if ((U16 $opt) -ne 0x20B) { Fail "not PE32+ (64-bit)" }
    if ($machine -eq 0x8664) { Pass "machine x64" } else { Fail ("machine 0x{0:X}" -f $machine) }

    $dllChars = U16 ($opt + 70)
    if ($dllChars -band 0x0040) { Pass "ASLR (DYNAMIC_BASE)" } else { Fail "ASLR missing" }
    if ($dllChars -band 0x0020) { Pass "HIGH_ENTROPY_VA" } else { Fail "HIGH_ENTROPY_VA missing" }
    if ($dllChars -band 0x0100) { Pass "DEP (NX_COMPAT)" } else { Fail "NX_COMPAT missing" }
    if ($dllChars -band 0x4000) { Pass "Control Flow Guard" } else { Warn "CFG not enabled (optional: -C control-flow-guard needs nightly std rebuild)" }

    # Section table for RVA -> file offset
    $secTable = $opt + $optSize
    $sections = for ($i = 0; $i -lt $numSections; $i++) {
        $s = $secTable + 40 * $i
        [pscustomobject]@{ VA = U32 ($s + 12); VSize = U32 ($s + 8); Raw = U32 ($s + 20); RawSize = U32 ($s + 16) }
    }
    function RvaToOff([uint32]$rva) {
        foreach ($s in $sections) {
            $size = [math]::Max($s.VSize, $s.RawSize)
            if ($rva -ge $s.VA -and $rva -lt ($s.VA + $size)) { return [int]($rva - $s.VA + $s.Raw) }
        }
        return -1
    }
    # Data directory 10 = Load Config (PE32+: directories start at opt+112)
    $lcRva = U32 ($opt + 112 + 8 * 10)
    $lcOff = if ($lcRva) { RvaToOff $lcRva } else { -1 }
    if ($lcOff -lt 0) {
        Fail "no Load Config directory (DependentLoadFlags cannot be set)"
    } else {
        $lcSize = U32 $lcOff
        $dlf = if ($lcSize -ge 0x50) { U16 ($lcOff + 0x4E) } else { 0 }
        if ($dlf -eq 0x800) { Pass "DependentLoadFlags = 0x800 (System32-only static imports)" }
        else { Fail ("DependentLoadFlags = 0x{0:X} (expected 0x800; see build.rs /DEPENDENTLOADFLAG)" -f $dlf) }
    }

    $ascii = [Text.Encoding]::ASCII.GetString($bytes)
    if ($ascii -match 'requestedExecutionLevel\s+level="asInvoker"') { Pass "manifest: asInvoker" } else { Fail "embedded manifest with asInvoker not found" }
    if ($ascii -match 'PerMonitorV2') { Pass "manifest: PerMonitorV2" } else { Fail "manifest PerMonitorV2 not found" }

    # ------------------------------------------------------------------ 4. privacy
    Step "Privacy scan of the release binary"
    $utf16 = [Text.Encoding]::Unicode.GetString($bytes)
    $needles = @()
    if ($env:USERPROFILE) { $needles += $env:USERPROFILE }
    if ($env:USERNAME -and $env:USERNAME.Length -ge 3) { $needles += "\Users\$($env:USERNAME)\" }
    $needles += $Root
    $leak = $false
    foreach ($n in $needles) {
        foreach ($hay in @($ascii, $utf16)) {
            if ($hay.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0) { $leak = $true; Fail "binary contains build-machine path: $n" ; break }
        }
    }
    if (-not $leak) { Pass "no build-machine paths / user names embedded" }

    # ------------------------------------------------------------------ 5. source policy
    Step "Source policy scan"
    $src = Get-ChildItem -Path (Join-Path $Root 'src') -Recurse -Filter *.rs
    $offline = 'screensaver.rs', 'media.rs', 'audio.rs', 'blur.rs', 'glass.rs', 'watcher.rs', 'idle.rs', 'desktop_env.rs', 'wallpaper.rs'
    $bad = $src | Where-Object { $offline -contains $_.Name } | Select-String -Pattern 'update::|WinHttp|reqwest|TcpStream' -SimpleMatch:$false
    if ($bad) { $bad | ForEach-Object { Fail "network code in offline module: $($_.Filename):$($_.LineNumber)" } }
    else { Pass "/s and /p modules contain no network code" }

    # Production code only (everything before the first #[cfg(test)]); comments ignored.
    $httpHits = 0
    foreach ($f in ($src | Where-Object { $_.Name -ne 'adversarial_tests.rs' })) {
        $text = Get-Content -Raw $f.FullName
        $cut = $text.IndexOf('#[cfg(test)]')
        if ($cut -ge 0) { $text = $text.Substring(0, $cut) }
        $n = 0
        foreach ($line in ($text -split "`n")) {
            $n++
            if ($line -match 'http://' -and $line -notmatch '^\s*//') {
                $httpHits++; Fail "plain http:// in $($f.Name):$n"
            }
        }
    }
    if ($httpHits -eq 0) { Pass "no plain http:// endpoints in production code" }

    $privacy = Get-ChildItem -Path $Root -Recurse -File -Include *.rs, *.toml, *.md, *.yml, *.ps1, *.bat |
        Where-Object { $_.FullName -notmatch '\\target\\|\\\.git\\' } |
        Select-String -Pattern '[A-Za-z]:\\Users\\[^\\<%$ ]+\\|/home/[a-z_][a-z0-9_-]+/|[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}' |
        Where-Object { $_.Line -notmatch 'noreply@|example|evil|attacker|github\.com@|://user@' }
    if ($privacy) { $privacy | ForEach-Object { Warn "possible personal path/e-mail: $($_.Filename):$($_.LineNumber)" } } else { Pass "no personal paths / e-mail addresses in sources" }

    $pub = Get-Content -Raw (Join-Path $Root 'assets\updater.pub') -ErrorAction SilentlyContinue
    $keyLines = @(($pub -split "`n") | ForEach-Object { $_.Trim() } | Where-Object { $_ -and -not $_.StartsWith('#') })
    if ($keyLines.Count -gt 0) { Pass "assets/updater.pub contains $($keyLines.Count) key line(s)" }
    else { Warn "assets/updater.pub has no public key: this build can check but NOT install updates (release CI will fail)" }
    $appr = Get-Content -Raw (Join-Path $Root 'assets\release-approvers.pub') -ErrorAction SilentlyContinue
    $apprLines = @(($appr -split "`n") | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^openpgp ssh-ed25519 [A-Za-z0-9+/=]+' })
    if ($apprLines.Count -gt 0) { Pass "assets/release-approvers.pub lists $($apprLines.Count) YubiKey approver key(s)" }
    else { Warn "assets/release-approvers.pub has no YubiKey approver: updates would need only the CI minisign key (release CI will fail)" }
    if ($appr -match '@') { Fail "assets/release-approvers.pub contains an e-mail address (export with gpg --export-ssh-key only)" }
    $priv = Get-ChildItem -Path $Root -Recurse -File -Include *.key, *.minisign, *.secret -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -notmatch '\\target\\' }
    if ($priv) { $priv | ForEach-Object { Fail "possible PRIVATE key inside the repository: $($_.FullName)" } }
    else { Pass "no private key files inside the repository" }

    $wf = Get-ChildItem -Path (Join-Path $Root '.github\workflows') -Filter *.yml -ErrorAction SilentlyContinue
    foreach ($f in $wf) {
        $text = Get-Content -Raw $f.FullName
        $unpinned = [regex]::Matches($text, 'uses:\s*([^\s#]+)') | Where-Object { $_.Groups[1].Value -notmatch '@[0-9a-f]{40}$' }
        if ($unpinned) { $unpinned | ForEach-Object { Fail "$($f.Name): action not pinned to a commit SHA: $($_.Groups[1].Value)" } }
        else { Pass "$($f.Name): all actions pinned to commit SHAs" }
        if ($text -match '(?m)^permissions:\s*\r?\n\s+contents:\s*read') { Pass "$($f.Name): default permissions read-only" }
        else { Fail "$($f.Name): top-level permissions should be 'contents: read'" }
        if ($text -match 'run:[^\n]*\$\{\{\s*(inputs|github\.event\.|github\.head_ref)') { Fail "$($f.Name): untrusted expression interpolated into run: (use env:)" }
        else { Pass "$($f.Name): no direct interpolation of untrusted inputs into scripts" }
    }

    # ------------------------------------------------------------------ 6. runtime
    if (-not $SkipRuntime) {
        Step "Runtime hostile-input smoke tests"
        $sandbox = Join-Path ([IO.Path]::GetTempPath()) ("ba-adv-" + [guid]::NewGuid().ToString('N'))
        $appData = Join-Path $sandbox 'Roaming'
        $localData = Join-Path $sandbox 'Local'
        $cfgDir = Join-Path $appData 'BadAppleScreenSaver-rs'
        New-Item -ItemType Directory -Force -Path $cfgDir, (Join-Path $localData 'BadAppleScreenSaver-rs\update') | Out-Null
        $crashCodes = @{ -1073741819 = 'ACCESS_VIOLATION'; -1073740791 = 'STACK_BUFFER_OVERRUN/FAIL_FAST'; -1073741571 = 'STACK_OVERFLOW'; -1073741676 = 'INTEGER_DIVIDE_BY_ZERO' }

        function Invoke-Case([string]$name, [string[]]$argList, [int]$timeoutMs = 8000, [int[]]$expectCodes = $null) {
            $psi = New-Object System.Diagnostics.ProcessStartInfo
            $psi.FileName = $Exe
            $psi.Arguments = ($argList | ForEach-Object { if ($_ -match '[\s"]') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ } }) -join ' '
            $psi.UseShellExecute = $false
            $psi.EnvironmentVariables['APPDATA'] = $appData
            $psi.EnvironmentVariables['LOCALAPPDATA'] = $localData
            $p = [Diagnostics.Process]::Start($psi)
            if (-not $p.WaitForExit($timeoutMs)) {
                try { $p.Kill() } catch {}
                Fail "$name : did not exit within $timeoutMs ms (hang / UI opened unexpectedly)"
                return
            }
            $code = $p.ExitCode
            if ($crashCodes.ContainsKey($code)) { Fail ("$name : crashed with {0}" -f $crashCodes[$code]); return }
            if ($expectCodes -and ($expectCodes -notcontains $code)) { Fail "$name : exit code $code (expected $($expectCodes -join '/'))"; return }
            Pass "$name (exit $code)"
        }

        # Hostile config.json variants, exercised through Config::load() + /p with an invalid HWND
        $hostileConfigs = [ordered]@{
            'empty'          = ''
            'not-json'       = [string]([char]0xFEFF) + "\u0000\u0001garbage{{{"
            'deep-nesting'   = ('[' * 200000)
            'huge-numbers'   = '{"blur_radius":4294967295,"glass_strength":1e308,"bg_dim_opacity":-1e308,"audio_volume":1e400}'
            'wrong-types'    = '{"blur_radius":"x","background_mode":42,"language":null,"foreground_color":[999,-1]}'
            'hostile-paths'  = '{"custom_video_path":"\\\\.\\PhysicalDrive0","custom_audio_path":"http://127.0.0.1:1/x.mp3"}'
            'long-strings'   = '{"custom_video_path":"' + ('A' * 200000) + '"}'
            'big-file'       = '{"x":"' + ('B' * (8MB)) + '"}'
        }
        foreach ($k in $hostileConfigs.Keys) {
            [IO.File]::WriteAllText((Join-Path $cfgDir 'config.json'), $hostileConfigs[$k])
            Invoke-Case "config:$k + /p:1" @('/p:1') 15000
        }
        Remove-Item -Force (Join-Path $cfgDir 'config.json') -ErrorAction SilentlyContinue

        # Invalid preview parents (must refuse, not draw into random windows)
        foreach ($a in @(@('/p:0'), @('/p:-1'), @('/p', '1'), @('/p:4096'), @('-P:3'))) {
            Invoke-Case ("preview " + ($a -join ' ')) $a 8000
        }

        # Idle watcher must exit immediately when it is disabled in config (default), and a
        # second instance must not start (single-instance mutex).
        Invoke-Case 'watch: disabled in config -> exits' @('/watch') 5000 @(0)

        # Elevated-updater entry point with malformed / malicious input. None may modify the exe.
        # The helper must trust nothing from argv: only a manifest signed by the embedded key.
        $upd = Join-Path $localData 'BadAppleScreenSaver-rs\update'
        $evilDir = Join-Path $upd '99.0.0'
        New-Item -ItemType Directory -Force -Path $evilDir | Out-Null
        $mz = [byte[]](0x4D, 0x5A) + (New-Object byte[] 1024)
        [IO.File]::WriteAllBytes((Join-Path $evilDir 'BadAppleScreenSaver-rs.scr'), $mz)
        $evilHash = (Get-FileHash -Algorithm SHA256 (Join-Path $evilDir 'BadAppleScreenSaver-rs.scr')).Hash.ToLowerInvariant()
        $evilManifest = '{"product":"BadAppleScreenSaver-rs","version":"99.0.0","file":"BadAppleScreenSaver-rs.scr","size":1026,"sha256":"' + $evilHash + '"}'
        [IO.File]::WriteAllText((Join-Path $evilDir 'BadAppleScreenSaver-rs.update.json'), $evilManifest)
        # A syntactically valid signature from the repository's *test* key (not trusted by release builds)
        Copy-Item (Join-Path $Root 'src\update\testdata\fixture.update.json.sig') (Join-Path $evilDir 'BadAppleScreenSaver-rs.update.json.sig')

        Invoke-Case 'verify-update: unknown flag' @('--verify-update', $evilDir, '--force') 5000 @(2)
        Invoke-Case 'apply-update: no args' @('--apply-update') 5000 @(2)
        Invoke-Case 'apply-update: extra args' @('--apply-update', $evilDir, 'C:\Windows\System32\x.scr') 5000 @(2)
        Invoke-Case 'apply-update: missing dir' @('--apply-update', (Join-Path $sandbox 'nope')) 5000 @(4)
        Invoke-Case 'apply-update: forged manifest + untrusted signature' @('--apply-update', $evilDir) 5000 @(7)
        Invoke-Case 'apply-update: overlong path' @('--apply-update', ('C:\' + ('a' * 5000))) 5000 @(2)
        [IO.File]::WriteAllText((Join-Path $evilDir 'BadAppleScreenSaver-rs.update.json.sig'), ('A' * 100000))
        Invoke-Case 'apply-update: oversized signature' @('--apply-update', $evilDir) 5000 @(4)
        Invoke-Case 'verify-update: forged release' @('--verify-update', $evilDir) 5000 @(3, 4, 7)

        if ((Get-FileHash -Algorithm SHA256 $Exe).Hash -eq $exeHash) { Pass "binary unchanged after hostile updater calls" }
        else { Fail "binary was MODIFIED by a hostile --apply-update call" }

        Remove-Item -Recurse -Force $sandbox -ErrorAction SilentlyContinue
    }
}
finally {
    $env:RUSTFLAGS = $savedRustFlags
    $env:BA_FUZZ_ITERS = $savedIters
    Pop-Location
}

Write-Host ""
if ($script:Warnings.Count) { Write-Host "$($script:Warnings.Count) warning(s)" -ForegroundColor Yellow }
if ($script:Failures.Count) {
    Write-Host "ADVERSARIAL CHECK FAILED: $($script:Failures.Count) issue(s)" -ForegroundColor Red
    $script:Failures | ForEach-Object { Write-Host "  - $_" -ForegroundColor Red }
    exit 1
}
Write-Host "Adversarial check passed." -ForegroundColor Green
exit 0
