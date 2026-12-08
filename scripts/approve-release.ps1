#Requires -Version 5.1
<#
.SYNOPSIS
    用 YubiKey（GnuPG / OpenPGP）核准並發布 GitHub Actions 建好的草稿版本。

.DESCRIPTION
    CI 只會建立「草稿」Release（.scr、zip、已用 minisign 簽章的更新清單），使用者與更新器都看不到。
    這個腳本：
      1. 以 git verify-tag 確認標籤是你用 YubiKey 簽的
      2. 下載草稿裡的 .scr 與更新清單，核對產品、版本、檔名、大小與 SHA-256，顯示給你確認
      3. 你輸入 yes 後，用 YubiKey 對「版本＋.scr 的 SHA-256」簽章（gpg --detach-sign --armor，
         需要 OpenPGP PIN；若設了觸碰原則還要觸碰），並在本機驗證
      4. 用下載的這個版本本身執行 --verify-update --approval，確認它的更新器會接受這份核准
      5. 上傳 BadAppleScreenSaver-rs.approval.asc，然後把草稿改為正式發布

    更新器同時要求 CI 的 minisign 簽章與這份 YubiKey 核准，
    因此即使 GitHub 帳號、CI 或 minisign 私鑰外洩，也無法推送更新給使用者。

.PARAMETER Tag
    要核准的標籤，例如 v1.1.0。

.PARAMETER NoPublish
    只上傳核准簽章，不把草稿改為正式發布。

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\approve-release.ps1 -Tag v1.1.0
#>
param(
    [Parameter(Mandatory = $true)][string]$Tag,
    [string]$Repo = 'ppundsh/BadAppleScreenSaver-rs',
    [switch]$NoPublish
)

$ErrorActionPreference = 'Continue'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$Root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)

# Must match src/update/logic.rs and src/update/approval.rs.
$Namespace = 'badapple-rs-release'
$Product = 'BadAppleScreenSaver-rs'
$AssetScr = 'BadAppleScreenSaver-rs.scr'
$AssetManifest = 'BadAppleScreenSaver-rs.update.json'
$AssetSig = 'BadAppleScreenSaver-rs.update.json.sig'
$AssetApproval = 'BadAppleScreenSaver-rs.approval.asc'

function Fail([string]$msg) {
    Write-Host "`n[錯誤] $msg" -ForegroundColor Red
    exit 1
}
function Step([string]$msg) { Write-Host "`n==> $msg" -ForegroundColor Cyan }

if ($Tag -notmatch '^v(\d+\.\d+\.\d+)$') { Fail "標籤格式應為 vX.Y.Z：$Tag" }
$Version = $Matches[1]

# ---------------------------------------------------------------------------------------
Step '檢查工具與金鑰'
if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { Fail '找不到 GitHub CLI（winget install GitHub.cli，然後 gh auth login）' }
if (-not (Get-Command git -ErrorAction SilentlyContinue)) { Fail '找不到 git' }
$Gpg = ((& git -C $Root config gpg.program) -join '').Trim()
if (-not $Gpg -or -not (Test-Path -LiteralPath $Gpg)) {
    $Gpg = @("${env:ProgramFiles(x86)}\GnuPG\bin\gpg.exe", "$env:ProgramFiles\GnuPG\bin\gpg.exe") |
        Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
}
if (-not $Gpg) { Fail '找不到 GnuPG，請先執行 scripts\setup-gpg-signing.ps1' }
$GpgKey = ((& git -C $Root config user.signingkey) -join '').Trim().TrimEnd('!')
if (-not $GpgKey) { Fail '沒有設定 user.signingkey，請先執行 scripts\setup-gpg-signing.ps1' }
$ssh = ((& $Gpg --export-ssh-key "$GpgKey!" 2>$null) -join '').Trim()
if ($ssh -notmatch '^ssh-ed25519 (\S+)') { Fail "無法匯出 $GpgKey 的公開金鑰值（金鑰必須是 Ed25519）" }
$keyBody = "openpgp ssh-ed25519 $($Matches[1])"
$approvers = Join-Path $Root 'assets\release-approvers.pub'
if (-not (Select-String -LiteralPath $approvers -SimpleMatch $keyBody -Quiet)) {
    Fail "金鑰 $GpgKey 不在 assets\release-approvers.pub；已發行的版本不會接受它的核准。"
}
Write-Host "    簽章金鑰 $GpgKey"

# ---------------------------------------------------------------------------------------
Step "確認標籤 $Tag 有 YubiKey 簽章"
& git -C $Root fetch --quiet --no-tags origin "refs/tags/${Tag}:refs/tags/$Tag" 2>$null
& git -C $Root verify-tag $Tag
if ($LASTEXITCODE -ne 0) { Fail "git verify-tag $Tag 失敗：標籤未簽章或不是允許的金鑰（請用 git tag -s 建立）" }

# ---------------------------------------------------------------------------------------
Step "下載草稿 Release $Tag"
$work = Join-Path $env:TEMP "badapple-approve-$Version"
if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
New-Item -ItemType Directory -Path $work | Out-Null
& gh release download $Tag -R $Repo -p $AssetScr -p $AssetManifest -p $AssetSig -D $work
if ($LASTEXITCODE -ne 0) { Fail 'gh release download 失敗（Release 是否已由 CI 建立？）' }
$scr = Join-Path $work $AssetScr
$manifestPath = Join-Path $work $AssetManifest
foreach ($f in @($scr, $manifestPath, (Join-Path $work $AssetSig))) {
    if (-not (Test-Path -LiteralPath $f)) { Fail "草稿缺少 $(Split-Path -Leaf $f)" }
}

$m = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $scr).Hash.ToLowerInvariant()
$size = (Get-Item -LiteralPath $scr).Length
if ($m.product -ne $Product) { Fail "更新清單的 product 不符：$($m.product)" }
if ($m.version -ne $Version) { Fail "更新清單版本 $($m.version) 與標籤 $Tag 不符" }
if ($m.file -ne $AssetScr) { Fail "更新清單的 file 不符：$($m.file)" }
if ([int64]$m.size -ne $size) { Fail "更新清單的大小 $($m.size) 與下載的 .scr（$size）不符" }
if ("$($m.sha256)".ToLowerInvariant() -ne $sha) { Fail '更新清單的 SHA-256 與下載的 .scr 不符' }

$commit = (& git -C $Root rev-list -n 1 $Tag) -join ''
Write-Host ''
Write-Host "    版本      $Version"
Write-Host "    標籤提交  $commit"
Write-Host "    檔案      $AssetScr（$size 位元組）"
Write-Host "    SHA-256   $sha" -ForegroundColor Yellow
Write-Host ''
$answer = Read-Host '確認要核准並發布這個版本？輸入 yes 繼續'
if ($answer -ne 'yes') { Fail '已取消' }

# ---------------------------------------------------------------------------------------
Step '以 YubiKey 簽署核准（請輸入 OpenPGP PIN；若有設觸碰原則請觸碰）'
$statement = "$Namespace`nversion=$Version`nsha256=$sha`n"
$stmtPath = Join-Path $work 'approval.txt'
$approvalPath = Join-Path $work $AssetApproval
$utf8 = New-Object System.Text.UTF8Encoding($false)
[IO.File]::WriteAllText($stmtPath, $statement, $utf8)
# Binary-document signature (no --textmode): the updater hashes the exact bytes.
& $Gpg --batch --yes --armor --detach-sign --digest-algo SHA512 --local-user "$GpgKey!" -o $approvalPath $stmtPath
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $approvalPath)) { Fail 'gpg --detach-sign 失敗' }
& $Gpg --verify $approvalPath $stmtPath
if ($LASTEXITCODE -ne 0) { Fail '本機驗證核准簽章失敗' }

# ---------------------------------------------------------------------------------------
Step '用這個版本自己的更新器驗證（minisign 簽章＋YubiKey 核准）'
$p = Start-Process -FilePath $scr -ArgumentList '--verify-update', "`"$work`"", '--approval' -Wait -PassThru -NoNewWindow
if ($p.ExitCode -ne 0) {
    Fail "--verify-update 失敗（exit $($p.ExitCode)）。這個版本的更新器不會接受這份核准，已停止上傳。"
}
Write-Host '    驗證通過' -ForegroundColor Green

# ---------------------------------------------------------------------------------------
Step "上傳 $AssetApproval"
& gh release upload $Tag $approvalPath -R $Repo --clobber
if ($LASTEXITCODE -ne 0) { Fail 'gh release upload 失敗' }

if ($NoPublish) {
    Write-Host "`n已上傳核准；草稿尚未發布（-NoPublish）。" -ForegroundColor Green
} else {
    Step '發布 Release'
    & gh release edit $Tag -R $Repo --draft=false --latest
    if ($LASTEXITCODE -ne 0) { Fail 'gh release edit 失敗' }
    Write-Host "`n$Tag 已核准並發布。" -ForegroundColor Green
}
