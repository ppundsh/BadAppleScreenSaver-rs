# 安全性審查與對抗性檢查（v1.1.0）

本文件記錄 v1.0.0 → v1.1.0 的安全性審查結果、修補方式，以及對抗性檢查（adversarial check）的設計。
架構與慣例參考姊妹專案 CBXShell-RS（`doc/security.md`、`cbx-core/src/adversarial_tests.rs`）。

## 威脅模型

| 輸入來源 | 信任等級 | 說明 |
| --- | --- | --- |
| 命令列參數（`/s` `/p` `/c` `--apply-update`） | 不可信 | 任何程式皆可啟動 `.scr` |
| `%APPDATA%\BadAppleScreenSaver-rs\config.json` | 不可信 | 使用者可寫，可能被手動或其他軟體改壞 |
| 自訂影片／音訊檔 | 不可信 | 由 Media Foundation / symphonia 解碼 |
| 剪貼簿文字（色碼貼上） | 不可信 | 來自其他行程 |
| 網路（GitHub API、Release 下載） | 不可信 | 僅設定介面會連線 |
| `.scr` 所在資料夾 | 不可信 | 可能位於「下載」或 USB 隨身碟（DLL 植入） |

## 審查發現與修補

| # | 嚴重度 | 問題 | 修補 |
| --- | --- | --- | --- |
| 1 | 高 | **DLL 植入（binary planting）**：`.scr` 靜態匯入 `dwmapi.dll`、`mfplat.dll`、`mfreadwrite.dll` 等非 KnownDLLs，從「下載」資料夾執行時會先載入同資料夾內的同名惡意 DLL。 | `build.rs` 加入 `/DEPENDENTLOADFLAG:0x800`（靜態匯入僅搜尋 System32）；`main()` 第一行 `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)`。與 CBXShell-RS 相同。 |
| 2 | 中 | **剪貼簿越界讀取**：`read_clipboard_text` 以「最多 256 個 UTF-16 直到 NUL」掃描，但未檢查實際配置大小；其他行程放入未以 NUL 結尾的小資料時會讀出界。 | 以 `GlobalSize()` 限制掃描長度。 |
| 3 | 中 | **影片尺寸／stride 未驗證**：`MF_MT_DEFAULT_STRIDE` 為有號 INT32，負值（bottom-up）被當成 u32 約 4 GiB；寬高為 0 時後續 `src_h - 1` 下溢 panic，超大尺寸則耗盡記憶體。 | 尺寸限制 `16..=8192`、stride 取絕對值並檢查合理範圍、`saturating_mul`；自訂影片開啟失敗時退回內建影片，避免黑屏。 |
| 4 | 中 | **`app.manifest` 從未嵌入**：`build.rs` 只監看檔案變更，未呼叫 `set_manifest_file`，執行檔沒有 `asInvoker`、`supportedOS`。資源編譯失敗也被 `let _ =` 靜默忽略。 | 嵌入 manifest（新增 `asInvoker`、Win10/11 `supportedOS`、`longPathAware`）；Windows 主機上資源編譯失敗即中止建置。 |
| 5 | 中 | **CI 供應鏈**：第三方 Actions 未鎖定 commit SHA、預設 `contents: write`、`persist-credentials` 預設保留 token、`workflow_dispatch` 的 `inputs.tag` 直接內插進 PowerShell（script injection）。 | Actions 鎖定 SHA、預設權限 `read`（僅 release job 可寫）、`persist-credentials: false`、輸入改以 `env:` 傳遞並以 `^v\d+\.\d+\.\d+$` 驗證、tag 必須等於 `Cargo.toml` 版本。 |
| 6 | 低 | **設定檔自訂路徑未過濾**：可填入 URL、`\\.\` / `\\?\` 裝置命名空間、NTFS ADS（`a.mp4:stream`）或超長字串。 | `config::is_safe_media_path()` 於 `sanitize()` 中過濾，不合格者重設為內建素材。 |
| 7 | 低 | **模糊半徑未在核心內限制**：`blur_and_dim_bgra` 若收到極大半徑會溢位並長時間卡住（目前呼叫端已限制，屬縱深防禦）。 | 核心內 `radius.min(200)`；對抗性測試以 `u32::MAX` 驗證時間預算。 |
| 8 | 低 | **`uninstall.bat` 路徑錯誤**：刪除 `%APPDATA%\BadAppleScreenSaver`，實際設定在 `...\BadAppleScreenSaver-rs`；`%LOCALAPPDATA%` 約 80 MB 影片快取未清；以其他管理員帳號提權（over-the-shoulder UAC）時 `%APPDATA%` 指向管理員而非原使用者。 | 新版 `scripts/uninstall.bat` 修正路徑、清除快取與暫存更新，並把原使用者的 `%APPDATA%`/`%LOCALAPPDATA%` 傳給提權後的行程。 |
| 9 | 低 | **建置機器路徑外洩**：release 執行檔內含 `C:\Users\<name>\.cargo\...` 等路徑。 | CI 以 `--remap-path-prefix` 建置、連結器 `/PDBALTPATH:%_PDB%`，並由對抗性腳本掃描 ASCII/UTF-16 字串。 |
| 10 | 資訊 | 自訂影片以 Media Foundation 解碼（攻擊面與檔案總管縮圖相同）；UNC 路徑（`\\server\share`）會觸發 SMB/NTLM 驗證；內建 MP4 解壓至 `%LOCALAPPDATA%` 後以路徑開啟（同使用者 TOCTOU，不跨權限邊界）。 | 保留 UNC 以支援 NAS，於文件註明；其餘維持現狀。 |

> 開發期間對抗性測試抓到一個問題：早期版本的 `SHA256SUMS.txt` 解析器遇到第 64 個位元組落在多位元組 UTF-8 字元中間時會 panic。改為 minisign 模式後客戶端已不再解析該檔。

## 版本檢測與更新的安全設計（minisign 簽章＋YubiKey 核准）

1. **只有設定介面會連線**；`/s`、`/p` 永不連線（腳本以原始碼掃描強制）。
2. 透過系統 **WinHTTP**（系統憑證庫、TLS 1.2/1.3），**手動**處理轉址（最多 5 次），每一跳的主機都必須在允許清單：`api.github.com`、`github.com`、`objects.githubusercontent.com`、`release-assets.githubusercontent.com`。
3. 所有回應有硬性大小上限（API 1 MiB、清單 16 KiB、簽章 4 KiB、`.scr` 256 MiB），並核對 `Content-Length`。
4. Release JSON 逐欄驗證：tag 必須是嚴格 `vX.Y.Z`；草稿／預覽版忽略；下載網址必須**完全等於** `https://github.com/ppundsh/BadAppleScreenSaver-rs/releases/download/<tag>/<asset>`；發行說明移除控制字元與 BiDi 覆寫字元。
5. **真實性來自 minisign，不是 GitHub**：每個 Release 附 `BadAppleScreenSaver-rs.update.json`（product、version、file、size、sha256）與其 `.sig`。私鑰只存在受保護的 `release` Environment（需人工核准、只限 `v*` 標籤），簽章 job 不 checkout、不執行 cargo；公鑰由 `assets/updater.pub` 編譯進程式。客戶端要求：
   - 簽章為 prehashed Ed25519 且由內建公鑰之一簽出（不接受 legacy 演算法）；
   - `product`、`file` 相符，`version` 等於 Release tag **且大於目前版本**（防降版／重放）；
   - 下載的 `.scr` 大小與 SHA-256 符合已簽清單，且為 x64 PE32+ 映像。
   GitHub 帳號遭入侵時，攻擊者沒有私鑰也無法讓客戶端接受更新。
5b. **第二道簽章：維護者 YubiKey 核准**（與 CBXShell-RS 相同）。只靠 CI 的 minisign 私鑰時，GitHub 帳號、Actions 工作流程或 Secrets 任何一處被入侵都可能推送「簽章正確」的惡意更新，因此每個版本還需要 `BadAppleScreenSaver-rs.approval.asc`：維護者在自己電腦上以 YubiKey（OpenPGP 卡片，私鑰無法匯出；PIN，設定 `set-touch sig on` 後還要觸碰）對下列文字做的分離式簽章：
   ```
   badapple-rs-release
   version=<版本>
   sha256=<.scr 的 SHA-256>
   ```
   - 客戶端以**下載內容自己算出的** SHA-256 與已簽清單的版本重組這段文字，因此核准無法挪用到其他版本或其他檔案；
   - 只接受 `assets/release-approvers.pub` 列出的 Ed25519 金鑰（`gpg --export-ssh-key` 的公開金鑰值，不含 email），只接受二進位文件簽章（拒絕 `--textmode`／`--clearsign`），雜湊限 SHA-256／SHA-512；
   - 只要 `release-approvers.pub` 有金鑰就**一定要**核准（下載、提權 helper、`--verify-update --approval` 三處都驗證）；
   - CI 只建立**草稿** Release（不會出現在 `releases/latest`），由 `scripts\approve-release.ps1` 在本機確認 SHA-256、簽核准、以該版本自身的更新器驗證後才上傳並發布；
   - CI 也要求標籤是 `release-approvers.pub` 裡的金鑰以 `git tag -s` 簽的，`pre-push` hook 擋下未簽章的 commit／tag。
6. 套用：已驗證的位元組留在記憶體，以「重新命名舊檔 → 寫入新檔 → 失敗則回滾」取代目前執行檔。需要系統管理員權限時以 UAC 執行**目前已安裝**的執行檔 `--apply-update <暫存資料夾>`；提權行程**不信任命令列**，以自己內建的公鑰重新驗證簽章與雜湊、檢查防降版，且**只寫入自己的路徑**。
7. 未設定公鑰的建置只能檢查更新、無法安裝；Release CI 以 `BA_REQUIRE_UPDATER_KEY=1` 阻擋未設定公鑰的發行，`publish` job 也會用建好的執行檔自我驗證簽章後才發佈。
8. 換金鑰：在 `assets/updater.pub`（或 `assets/release-approvers.pub`）追加新金鑰（可同時信任多把）→ 以舊私鑰發行過渡版 → 再改用新私鑰。

## 閒置偵測模式與「結束後自動鎖定電腦」

背景：從 Windows 8 起，由 Windows 自動啟動的螢幕保護程式一律在隔離的 `Screen-saver` 桌面執行（在使用者的 Windows 11 上，未勾選「繼續執行後，顯示登入畫面」也一樣），無法擷取使用者桌面，只能用桌布當背景。要真透明，需由本程式的閒置監看程式（`/watch`，預設關閉、使用者自行開啟）在一般桌面啟動螢幕保護程式。

| 風險 | 說明 | 對策 |
| --- | --- | --- |
| Ctrl+Alt+Del | 安全注意序列無法攔截，會切到 Winlogon 安全畫面；此時 session 尚未鎖定，可從那裡開工作管理員結束螢幕保護程式。 | 鎖定模式下每 100 ms 檢查輸入桌面，一離開 `Default` 即視為有人操作並 `LockWorkStation()`。 |
| Win 鍵、Alt+Tab、彈出視窗搶走焦點 | 開始功能表等 shell UI 可能蓋過螢幕保護程式。 | `WM_ACTIVATEAPP(false)` 視為有人操作並鎖定。 |
| 前景鎖定規則導致視窗不是前景 | 鍵盤輸入可能送到底下的程式。 | 鍵盤改用 Raw Input（`RIDEV_INPUTSINK`），不需前景也能偵測；第一個按鍵即鎖定。 |
| 其他程式的視窗或通知跳到保護畫面上方 | 置頂視窗、通知（toast）不必取得前景就能蓋在保護畫面上，內容會被看到，滑鼠也可能點到它。 | 保護期間安裝低階滑鼠攔截（`WH_MOUSE_LL`），所有滑鼠事件一律吞掉，移動或按鍵即鎖定；每 100 ms 檢查 Z 順序，有開始保護時不存在的其他程式視窗出現在上方就立即鎖定（可關閉；關閉時改為取消該視窗的置頂、保護結束後恢復，但 Windows 通知等系統層級視窗與以系統管理員執行的程式無法被壓下），並把保護視窗重新置頂（`HWND_TOPMOST`，不搶焦點）。會主動搶前景的視窗由 `WM_ACTIVATEAPP` 處理。 |
| 偽裝成鍵盤的惡意 USB（BadUSB / Rubber Ducky） | 插上後以極快速度打字，可能在鎖定完成前把指令送進桌面程式。 | 保護期間安裝低階鍵盤攔截（`WH_KEYBOARD_LL`），所有按鍵一律吞掉、不送進任何程式；鍵盤／滑鼠／HID 介面一插入（`DBT_DEVICEARRIVAL`）就立即鎖定，通常在它開始打字前。 |
| 插入其他 USB 或外接裝置 | 保護模式下理論上就應是鎖定狀態。 | 設定「插入任何 USB 或外接裝置時也鎖定」，預設開啟；螢幕、顯示卡與 HDMI/DP 音訊端點的重新列舉（螢幕休眠或喚醒時常見）不會觸發。 |
| 程式當掉或被同使用者的程式強制結束 | 不會鎖定（Windows 原生模式由 Winlogon 保證）。 | 無法完全避免；能做到這點的程式本來就以使用者身分執行。建議另以「動態鎖定」或群組原則「互動式登入：電腦閒置限制」作後備。公用／受管理電腦建議維持 Windows 原生的「繼續執行後，顯示登入畫面」。 |
| 開機自動執行（`HKCU\...\Run`） | Explorer 以檔案關聯啟動 Run 項目，`.scr` 會被改成 `"%1" /S` 而丟掉 `/watch`，因此改指向 `%LOCALAPPDATA%\BadAppleScreenSaver-rs\BadAppleScreenSaver-rs-autostart.exe`（僅使用標準函式庫的小型啟動器，內嵌於主程式、啟動監看時自動寫入或更新）。它位於使用者可寫入的資料夾，同使用者的惡意程式可替換；但這類程式本來就能直接改寫 Run 機碼，權限沒有擴大。 | 只寫目前使用者機碼、不需系統管理員；兩個路徑都加引號並拒絕含引號、控制字元、相對路徑與錯誤副檔名（對抗性測試驗證無法注入參數）；啟動器只接受一個絕對路徑的 `.scr` 參數，以 CreateProcess 執行 `/watch`。停用時刪除 Run 值與啟動器。建議 `.scr` 安裝到 `System32`。 |
| 關閉螢幕 | 只讓螢幕斷電。 | 只對自己的視窗送 `SC_MONITORPOWER`，不廣播；斷電期間任何輸入仍會結束並鎖定。 |
| 多重啟動 | Windows 與監看程式可能同時啟動螢幕保護程式。 | `/s` 與 `/watch` 皆有 session 範圍的單一執行個體 mutex；設定頁可一鍵把 Windows 螢幕保護程式設為「(無)」。 |

其他：監看程式不連網、不讀寫使用者檔案，只讀閒置時間、電源要求、通知狀態與輸入桌面名稱；播放影片（要求螢幕保持開啟）、全螢幕程式、簡報時不啟動。先前為排查問題暫時加入的 `last-run.log` 已移除，不再寫入任何診斷檔。

## 對抗性檢查

### `src/adversarial_tests.rs`（`cargo test` 自動執行）

| Oracle | 捕捉的問題類型 |
| --- | --- |
| 不得 panic（`catch_unwind`） | 越界切片、溢位、對惡意資料 `unwrap` |
| 每案例時間預算 | 演算法爆炸、無窮迴圈 |
| 允許清單不變式 | 更新網址／主機／tag 夾帶、路徑過濾繞過 |
| 簽章不變式 | 已簽清單或簽章的**任何**變異都必須被拒絕 |
| 數值不變式 | NaN/inf 外洩、折射位移無上限 |
| 串流 == 一次性 | SHA-256 緩衝錯誤 |

變異器：位元翻轉、截斷、區塊重複放大、插入惡意字串（UNC、裝置路徑、ADS、BiDi、`github.com@evil`…）與邊界數字（`4294967296`、`1e308`、`NaN`…）。PRNG 固定種子，失敗會印出迭代編號可重現；`BA_FUZZ_ITERS=100000 cargo test` 可長時間執行。

### `scripts/adversarial-check.ps1`（發佈前與 CI 執行）

1. 單元 + 對抗性測試
2. 路徑重映射的 release 建置
3. PE 強化檢查：ASLR / HIGH_ENTROPY_VA / NX、`DependentLoadFlags == 0x800`、嵌入 manifest（asInvoker、PerMonitorV2）、x64
4. 隱私掃描：執行檔不得含使用者目錄、使用者名稱、專案路徑（ASCII + UTF-16LE）
5. 原始碼政策：離線模組不得含網路程式碼、無明文 `http://`、無個人路徑／e-mail、Actions 鎖 SHA、預設唯讀權限、`run:` 不得直接內插不可信輸入
6. 執行期惡意輸入（隔離的 `%APPDATA%`/`%LOCALAPPDATA%`）：8 種惡意 `config.json`、無效 `/p` HWND、偽造更新（以不受信任金鑰簽章的清單、超大簽章檔、多餘參數）呼叫 `--apply-update` / `--verify-update`；判定標準為逾時內結束、無當機代碼（`0xC0000005`、`0xC0000409`、`0xC00000FD`），且執行檔雜湊不變

```powershell
.\scripts\adversarial-check.ps1                    # 完整檢查
.\scripts\adversarial-check.ps1 -FuzzIters 100000  # 長時間模糊測試
```


## 供應鏈（cargo-deny）
`deny.toml` 定義依賴套件規則，CI 的 `deny` job 與 `scripts\adversarial-check.ps1` 都會執行 `cargo deny check`，沒通過就不會進入簽章：
- **advisories**：比對 RustSec 漏洞資料庫，已知漏洞與被撤回（yanked）的版本一律擋下；
- **sources**：套件只能來自 crates.io，不允許 git 或其他 registry；
- **bans**：禁止 `*` 版本需求；禁止 reqwest、hyper、curl、openssl 等 HTTP/TLS 套件出現（程式唯一的網路功能是 src/update 的 WinHTTP）；
- **licenses**：只允許清單內的授權。
所有建置都使用 `--locked`，只採用 `Cargo.lock` 記錄的版本。
