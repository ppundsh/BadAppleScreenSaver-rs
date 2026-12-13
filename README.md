[繁體中文](README.md) | [English](README.en.md) | [日本語](README.ja.md)

# Bad Apple!! rs

適用於 **Windows 11** 的原生 64-bit Rust **Bad Apple!! rs** 螢幕保護程式（`.scr`），支援透明桌面模糊、液態玻璃（Liquid Glass）動態背景折射與 16:9 / 4:3 雙對齊版本播放。

## 效果預覽

![Bad Apple!! rs 預覽動畫](docs/preview.webp)

![Bad Apple!! rs 設定介面](docs/settings_cht.webp)

---

## 架構調整

- **從舊版 32-bit `.NET Framework` 全面重構為原生 64-bit Rust**：
  - 舊版 `BadApple!!.scr`（.NET 4.0 WinForms `UpdateLayeredWindow` + 176 MB 資源 DLL）與 `BadApple.scr`（.NET 2.0/3.0 WPF）在 Windows 11 上有高 DPI 錯位、依賴舊版執行環境與透明區域缺乏模糊等問題。
  - 新版以純 Rust 開發，產出單一獨立執行檔 `BadAppleScreenSaver-rs.scr`，無須安裝任何 `.NET` 或外部解碼器 DLL。
- **Windows Media Foundation 硬體解碼**：
  - 採用 `IMFSourceReader`（`MFVideoFormat_NV12`）直接硬體解碼 H.264 MP4 亮度平面作為剪影遮罩，並支援任意解析度（1080p / 2K / 4K）與 TV-range（`16–235`）抗鋸齒擴展。
- **Windows 11 原生螢幕保護程式協定與高 DPI**：
  - 完整支援 `/s`（全螢幕）、`/c`（設定介面）、`/p <HWND>`（系統小視窗預覽），並啟用 `PerMonitorV2` DPI 感知與多螢幕獨立輸出控制。

---

## 設計特色

- **透明與背景風格**：
  - **模糊桌面**：啟動時擷取各螢幕桌面，經下採樣 + 3-pass 高斯近似盒狀模糊與雙線性上採樣產生背景，並支援暗化程度調整。
  - **液態玻璃（Liquid Glass）**：剪影本體維持純淨銳利，依東方角色剪影生成平滑 3D 高度場，以雙線性內插的連續折射位移、輕微色散與方向性邊緣高光折射周圍模糊桌面（v1.1.0 修正舊版方格狀毛玻璃瑕疵）。
  - **清晰桌面 / 純色背景**：保留透明直透與純色背景模式。
- **抗閃爍左右動態填滿（預設開啟）**：
  - 透過 16 幀未來幀預讀與超過 1/2 畫面亮度遲滯追蹤，分別控制左右兩側外圍區域跟隨主畫面轉場，徹底消除閃爍。
- **16:9 / 4:3 雙對齊版本與抗鋸齒縮放**：
  - 內建已對齊時間軸與畫質的 **16:9（AI 延伸滿版 · 1920×1080）** 與 **4:3（高畫質裁切 · 1440×1080）** 雙版本 MP4 及同步音軌，並支援雙線性銳化縮放、多螢幕同步輸出與自訂外部 `.mp4` 影片／`.mp3`、`.wav`、`.ogg` 音訊。

- **版本檢測與更新（v1.1.0）**：
  - 標題列顯示 `版本 • ● 狀態`（與 CBXShell-RS 一致）；只在你按下「關於」頁的檢查更新時才連線，有新版可直接下載並安裝。更新僅自 GitHub Releases 以 HTTPS 取得，且必須通過內建公鑰的 **minisign 簽章**、維護者 **YubiKey 核准簽章**與 SHA-256 比對才會取代；螢幕保護模式 (`/s`、`/p`) 永不連線。安全設計詳見 [docs/security.zh-TW.md](docs/security.zh-TW.md)。

---

## 原始來源與致謝

- **原始 PV 來源**：`sm8628149 - 【東方】Bad Apple!!　ＰＶ【影繪】`（https://www.nicovideo.jp/watch/sm8628149）
- **原始桌布／螢幕保護程式設計者**：
  - `jun`（`BadApple!!_1.0.3`）
  - `Grey_Lee`（`BadAppleScr2` / http://blog.bcse.tw/bad-apple-screensaver-2）
- **4:3 影片來源**：https://www.bilibili.com/video/BV1x5411o7Kn/
- **16:9 影片來源**：https://www.youtube.com/watch?v=DeYs_ZTzMzA

---

## 建置與安裝

### 本地建置
```powershell
.\scripts\build.ps1                    # 測試 + 建置 → dist\BadAppleScreenSaver-rs.scr
.\scripts\build.ps1 -Sign              # 另產生 zip、更新清單並以私鑰簽章（需先完成「發行者設定」）
.\scripts\adversarial-check.ps1        # 對抗性 / 強化檢查
```

| 檔案 | 說明 |
| --- | --- |
| `target\release\BadAppleScreenSaver-rs.exe` | cargo 原始輸出 |
| `dist\BadAppleScreenSaver-rs.scr` | 螢幕保護程式本體（即上面的 exe 改名） |
| `dist\uninstall.bat` | 移除工具 |
| `dist\BadAppleScreenSaver-rs-win64.zip`、`dist\SHA256SUMS.txt` | `-Package` / `-Sign` 時產生 |
| `dist\BadAppleScreenSaver-rs.update.json`（`.sig`） | 更新清單（及 `-Sign` 時的 minisign 簽章） |

### 使用與安裝
- **開啟設定**：雙擊 `dist\BadAppleScreenSaver-rs.scr`，或在檔案上按右鍵選擇「設定」。
- **立即執行螢幕保護程式**：`dist\BadAppleScreenSaver-rs.scr /s`。
- **安裝至 Windows 11**：在 `BadAppleScreenSaver-rs.scr` 按右鍵選擇「安裝」，或將檔案複製到 `C:\Windows\System32\` 後於 Windows「變更螢幕保護程式」設定中選取。「閒置偵測」模式登入時一律啟動**已安裝的那份**：右鍵「安裝」不會複製檔案，而是直接使用檔案目前所在的位置，所以請先把 `.scr` 放到固定的資料夾再安裝（之後不要移動或刪除）；或複製到 `C:\Windows\System32\`。

### 系統觸發時沒有透明效果？
從 Windows 8 起，由 Windows 自動啟動的螢幕保護程式會在獨立的畫面執行，任何程式都擷取不到你的桌面（內建的「泡泡」也一樣；與「繼續執行後，顯示登入畫面」有沒有勾無關），所以會自動改用**模糊桌布**當背景，「預覽測試」則不受影響。要在自動啟動時也有真正的透明效果，請在設定的「**啟動模式**」分頁選擇「**閒置偵測**」：
- 由本程式在登入後常駐於系統匣，閒置達設定分鐘數時在一般桌面啟動（播放影片、全螢幕程式、簡報時不啟動）。
- 系統匣圖示右鍵：**進入保護**／**設定**／**退出**（只結束這次登入的監看）。
- 可選「結束後鎖定電腦」（預設開啟）與「啟動後關閉螢幕」。鎖定模式下所有按鍵都會被攔截；插入鍵盤、滑鼠等輸入裝置會立即鎖定，插入其他 USB 或外接裝置也會鎖定（可關閉）。公用或公司管理的電腦，建議改用「Windows 啟動」並勾選 Windows 的「繼續執行後，顯示登入畫面」。
- 「啟動模式」分頁會偵測與 Windows 螢幕保護程式的衝突，並提供「停用 Windows 螢幕保護程式」與「開啟 Windows 設定」按鈕。安全性取捨見 [docs/security.zh-TW.md](docs/security.zh-TW.md)。

### 移除方式
- **自動移除（建議）**：執行 `dist\uninstall.bat`（會自動請求系統管理員權限、停止執行中程式、刪除 `System32` / `SysWOW64` 內的 `BadAppleScreenSaver-rs.scr`、清除登錄檔 `SCRNSAVE.EXE` 、`%APPDATA%\BadAppleScreenSaver-rs` 設定檔與 `%LOCALAPPDATA%\BadAppleScreenSaver-rs` 影片快取／暫存更新）。
- **手動移除**：
  1. 在 Windows「變更螢幕保護程式」中將螢幕保護裝置切回「(無)」。
  2. 刪除 `C:\Windows\System32\BadAppleScreenSaver-rs.scr`。
  3. 刪除設定資料夾 `%APPDATA%\BadAppleScreenSaver-rs` 與影片快取 `%LOCALAPPDATA%\BadAppleScreenSaver-rs`。

---

## 發行者設定（一次性）

自動更新需要**兩道獨立簽章**都通過才會安裝：

| 簽章 | 誰持有 | 證明什麼 |
|---|---|---|
| minisign（`.update.json.sig`） | GitHub `release` Environment 的 Secret | 更新清單是 CI 建置出來的 |
| YubiKey 核准（`.approval.asc`） | 你的 YubiKey（OpenPGP，私鑰無法匯出） | 你親自確認了**這個版本號＋這個 .scr 的 SHA-256** |

因此即使 GitHub 帳號、Actions 或 minisign 私鑰被入侵，也無法推送更新給使用者。做法與 CBXShell-RS 相同。

1. **YubiKey（GnuPG）**：GnuPG 金鑰已用 `keytocard` 放進 YubiKey 的情況下，在專案根目錄執行：

   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\setup-gpg-signing.ps1
   ```

   它不會建立或修改金鑰，只會：找出 YubiKey 上可簽章的 Ed25519 金鑰；把這個 repo 的 commit／tag 設為一律簽章；啟用 `.githooks/pre-push`（未簽章的 commit／tag 不能推送）；確認公開金鑰值已在 `assets/release-approvers.pub`（目前已列入 `0x411F3603EC032043`）；最後實際簽一次測試。建議再執行 `ykman openpgp keys set-touch sig on`，讓每次簽章都必須觸碰。你的 GPG 公鑰必須已上傳到 GitHub（CI 會從 `https://github.com/ppundsh.gpg` 取得來驗證標籤）。
2. **minisign 金鑰**（CI 用，建議設定密碼）：

   ```powershell
   npx @tauri-apps/cli@2 signer generate -w "$HOME\.tauri\badapple.key"
   ```

   把 `badapple.key.pub` 的內容貼到 `assets/updater.pub` 並提交。**私鑰不可提交**（`.gitignore` 已排除 `*.key`），請另外離線備份私鑰與密碼。
3. **GitHub Secrets**：在 **Settings › Environments** 建立名為 `release` 的 Environment，勾選 **Required reviewers**（你自己），「Deployment branches and tags」選 *Selected* 並只加入標籤規則 `v*`，再加入 Environment secrets：
   - `BA_UPDATER_KEY`：私鑰檔案 `badapple.key` 的**內容**
   - `BA_UPDATER_KEY_PASSWORD`：私鑰密碼（產生金鑰時有設密碼才需要建；GitHub 不接受空白的 secret）
4. 建議在 **Settings › Rules › Rulesets** 對 `refs/tags/v*` 限制只有管理員能建立或刪除標籤，並對預設分支開啟 **Require signed commits**、禁止 force push。
5. 安裝 GitHub CLI 並登入（核准腳本要用）：`winget install GitHub.cli`，然後 `gh auth login`。

### 發行新版本
1. 修改 `Cargo.toml` 的 `version`，執行一次 `cargo build` 讓 `Cargo.lock` 同步，提交（會自動以 YubiKey 簽章）。
2. 建立**簽章標籤**並推送（需要 YubiKey PIN）：

   ```powershell
   git tag -s vX.Y.Z -m "vX.Y.Z"
   git push origin main
   git push origin vX.Y.Z
   ```

3. GitHub Actions：`build`（驗證標籤是 `release-approvers.pub` 裡的 YubiKey 簽的、測試、建置、對抗性檢查）→ `sign`（等待你在 Actions 頁面按 **Approve**，以 minisign 私鑰簽章）→ `publish`（用執行檔內嵌公鑰自我驗證後建立**草稿** Release）。草稿不會出現在 `releases/latest`，使用者收不到。
4. 本機執行核准腳本：

   ```powershell
   powershell -ExecutionPolicy Bypass -File scripts\approve-release.ps1 -Tag vX.Y.Z
   ```

   它會驗證標籤簽章、下載草稿並核對更新清單、顯示 `.scr` 的 SHA-256 讓你確認，輸入 `yes` 後用 YubiKey 簽核准，再用這個版本自己的更新器驗證一次，最後上傳 `BadAppleScreenSaver-rs.approval.asc` 並發布。

> 公鑰（minisign 或 YubiKey）一旦隨版本發佈就不要直接更換：舊版只認得舊金鑰。必須更換時，把新金鑰**加在**對應檔案（`assets/updater.pub` 或 `assets/release-approvers.pub`）的下一行，先以舊金鑰發行這個過渡版本，之後再改用新金鑰並移除舊的。建議準備一支備用 YubiKey 並一起列入 `release-approvers.pub`，避免遺失唯一的金鑰後無法再發行更新。

---

## 授權條款

- **程式原始碼授權**：本專案之程式原始碼採用 **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)** 授權（完整條款請見 [GNU GPL v3.0](https://www.gnu.org/licenses/gpl-3.0.html)）。
- **影音與素材權利聲明**：本程式所內建、隨附或引用之影片、音軌、音樂及相關角色／二次創作內容，其著作權與相關權利均歸各自原始創作者與原始來源所有，**不適用** `GPL-3.0-or-later` 授權。
- **免責聲明**：本程式依「現狀」提供，不附帶任何明示或默示之擔保（包含但不限於適售性或特定用途適用性）。
