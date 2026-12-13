#Requires -Version 5.1
<#
.SYNOPSIS
    Local build for Bad Apple!! rs. Produces dist\BadAppleScreenSaver-rs.scr (+ optional release
    package and minisign-signed update manifest).

.DESCRIPTION
    Output (relative to the repository root):
      target\release\BadAppleScreenSaver-rs.exe      raw cargo output
      dist\BadAppleScreenSaver-rs.scr                the screensaver (copy of the .exe)
      dist\uninstall.bat                             uninstaller
    With -Package (or -Sign) additionally:
      dist\BadAppleScreenSaver-rs-win64.zip
      dist\BadAppleScreenSaver-rs.update.json        update manifest (version, size, sha256)
      dist\SHA256SUMS.txt                            human-readable checksums
    With -Sign additionally:
      dist\BadAppleScreenSaver-rs.update.json.sig    minisign signature (verified afterwards
                                                     with the public key embedded in the .scr)

.PARAMETER SkipTests  Skip cargo test.
.PARAMETER SkipBuild  Reuse target\release\BadAppleScreenSaver-rs.exe.
.PARAMETER Package    Write zip, update manifest and SHA256SUMS.txt.
.PARAMETER Sign       Sign the manifest locally with -KeyPath (asks for the key password unless
                      TAURI_SIGNING_PRIVATE_KEY_PASSWORD is set). Implies -Package.
.PARAMETER KeyPath    Private key file (default: $HOME\.tauri\badapple.key).
.EXAMPLE
    .\scripts\build.ps1                 # test + build -> dist\BadAppleScreenSaver-rs.scr
    .\scripts\build.ps1 -Sign           # full local release package, signed
#>
param(
    [switch]$SkipTests,
    [switch]$SkipBuild,
    [switch]$Package,
    [switch]$Sign,
    [string]$KeyPath = (Join-Path $HOME '.tauri\badapple.key')
)

$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$Exe = Join-Path $Root 'target\release\BadAppleScreenSaver-rs.exe'
$Dist = Join-Path $Root 'dist'
$TauriCli = '@tauri-apps/cli@2.12.5'   # keep in sync with .github/workflows/release.yml
if ($Sign) { $Package = $true }

Push-Location $Root
$savedRustFlags = $env:RUSTFLAGS
try {
    if (-not $SkipTests) {
        Write-Host "==> cargo test" -ForegroundColor Cyan
        cargo test --locked -- --test-threads=1
        if ($LASTEXITCODE -ne 0) { throw "cargo test failed ($LASTEXITCODE)" }
    }

    if (-not $SkipBuild) {
        Write-Host "==> cargo build --release (path-remapped)" -ForegroundColor Cyan
        $remap = @()
        if ($env:USERPROFILE) { $remap += "--remap-path-prefix=$($env:USERPROFILE)=~" }
        $remap += "--remap-path-prefix=$Root=/src"
        $env:RUSTFLAGS = (@($savedRustFlags) + $remap | Where-Object { $_ }) -join ' '
        cargo build --release --locked
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed ($LASTEXITCODE)" }
    }
    if (-not (Test-Path $Exe)) { throw "Missing $Exe" }

    New-Item -ItemType Directory -Force -Path $Dist | Out-Null
    $scr = Join-Path $Dist 'BadAppleScreenSaver-rs.scr'

    # The tray watcher (/watch), a running screensaver or the settings window may be executing
    # dist\BadAppleScreenSaver-rs.scr; Windows will not overwrite a running image. Stop only the
    # processes started from THIS file, then restart the watcher after copying.
    $restartWatcher = $false
    if (Test-Path $scr) {
        $full = [IO.Path]::GetFullPath($scr)
        $running = @(Get-CimInstance Win32_Process -Filter "Name='BadAppleScreenSaver-rs.scr'" -ErrorAction SilentlyContinue |
            Where-Object { $_.ExecutablePath -and ([IO.Path]::GetFullPath($_.ExecutablePath) -ieq $full) })
        if ($running.Count -gt 0) {
            $restartWatcher = [bool]($running | Where-Object { $_.CommandLine -match '(?i)\s[/-]watch\b' })
            Write-Host "==> Stopping $($running.Count) running instance(s) of dist\BadAppleScreenSaver-rs.scr" -ForegroundColor Yellow
            $running | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
            for ($i = 0; $i -lt 20; $i++) {
                try { [IO.File]::Open($full, 'Open', 'ReadWrite', 'None').Dispose(); break } catch { Start-Sleep -Milliseconds 150 }
            }
        }
    }
    Copy-Item -Force $Exe $scr
    if ($restartWatcher) {
        Write-Host "==> Restarting the idle watcher (/watch)" -ForegroundColor Cyan
        # Not Start-Process: ShellExecute applies the .scr association ("%1" /S) and drops
        # /watch, starting the screensaver instead. CreateProcess keeps the argument.
        $psi = New-Object System.Diagnostics.ProcessStartInfo $scr, '/watch'
        $psi.UseShellExecute = $false
        [Diagnostics.Process]::Start($psi) | Out-Null
    }
    Copy-Item -Force (Join-Path $Root 'scripts\uninstall.bat') (Join-Path $Dist 'uninstall.bat')

    if ($Package) {
        Write-Host "==> Packaging" -ForegroundColor Cyan
        $version = (Select-String -Path (Join-Path $Root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
            Select-Object -First 1).Matches[0].Groups[1].Value
        $hash = (Get-FileHash -Algorithm SHA256 $scr).Hash.ToLowerInvariant()
        $size = (Get-Item $scr).Length
        # Exact bytes matter (they are what gets signed): compact JSON, UTF-8 without BOM, LF.
        $manifest = '{"product":"BadAppleScreenSaver-rs","version":"' + $version + '","file":"BadAppleScreenSaver-rs.scr","size":' + $size + ',"sha256":"' + $hash + '"}' + "`n"
        $utf8 = New-Object System.Text.UTF8Encoding($false)
        $manifestPath = Join-Path $Dist 'BadAppleScreenSaver-rs.update.json'
        [IO.File]::WriteAllText($manifestPath, $manifest, $utf8)
        Remove-Item -Force "$manifestPath.sig" -ErrorAction SilentlyContinue

        $zip = Join-Path $Dist 'BadAppleScreenSaver-rs-win64.zip'
        Compress-Archive -Force -Path $scr, (Join-Path $Dist 'uninstall.bat'), 'README.md', 'README.en.md', 'README.ja.md' -DestinationPath $zip
        $lines = foreach ($f in @($scr, $zip)) {
            "{0}  {1}" -f (Get-FileHash -Algorithm SHA256 $f).Hash.ToLowerInvariant(), (Split-Path -Leaf $f)
        }
        [IO.File]::WriteAllText((Join-Path $Dist 'SHA256SUMS.txt'), (($lines -join "`n") + "`n"), $utf8)
    }

    if ($Sign) {
        if (-not (Test-Path $KeyPath)) { throw "Private key not found: $KeyPath (see README: Publisher setup)" }
        Write-Host "==> Signing manifest with $KeyPath" -ForegroundColor Cyan
        npx --yes $TauriCli signer sign -f $KeyPath $manifestPath
        if ($LASTEXITCODE -ne 0 -or -not (Test-Path "$manifestPath.sig")) { throw "signing failed" }

        Write-Host "==> Verifying signature with the public key embedded in the .scr" -ForegroundColor Cyan
        $p = Start-Process -FilePath $scr -ArgumentList '--verify-update', "`"$Dist`"" -Wait -PassThru -NoNewWindow
        switch ($p.ExitCode) {
            0 { Write-Host "  signature OK" -ForegroundColor Green }
            3 { throw "assets/updater.pub contains no public key -- paste your .key.pub and rebuild" }
            7 { throw "signature does NOT verify: assets/updater.pub does not match $KeyPath (or files changed)" }
            default { throw "verify failed (exit $($p.ExitCode))" }
        }
    }

    Write-Host "`nOutput:" -ForegroundColor Green
    Get-ChildItem $Dist -File | ForEach-Object { "  {0,-45} {1,12:N0} bytes" -f $_.FullName, $_.Length }
}
finally {
    $env:RUSTFLAGS = $savedRustFlags
    Pop-Location
}
