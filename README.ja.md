[繁體中文](README.md) | [English](README.en.md) | [日本語](README.ja.md)

# Bad Apple!! rs

**Windows 11** 向けのネイティブ 64-bit Rust 製 **Bad Apple!! rs** スクリーンセーバー（`.scr`）です。透過デスクトップぼかし、リキッドグラス（Liquid Glass）動的背景屈折、16:9 / 4:3 同期済みデュアルフォーマット再生に対応しています。

## プレビュー

![Bad Apple!! rs プレビュー](docs/preview.webp)

![Bad Apple!! rs 設定画面](docs/settings_jp.webp)

---

## アーキテクチャ刷新

- **旧来の 32-bit `.NET Framework` からネイティブ 64-bit Rust へ全面刷新**：
  - 旧版 `BadApple!!.scr`（.NET 4.0 WinForms `UpdateLayeredWindow` + 176 MB リソース DLL）および `BadApple.scr`（.NET 2.0/3.0 WPF）は、Windows 11 における高 DPI ズレ、旧ランタイム依存、透過領域のぼかし非対応などの課題がありました。
  - 純粋な Rust で開発し、`.NET` や外部コーデック DLL を一切必要としない単一実行ファイル `BadAppleScreenSaver-rs.scr` を生成します。
- **Windows Media Foundation ハードウェアデコード**：
  - `IMFSourceReader`（`MFVideoFormat_NV12`）を用いて H.264 MP4 の輝度プレーンを直接ハードウェアデコードし、任意の解像度（1080p / 2K / 4K）および TV-range（`16–235`）アンチエイリアス拡張に対応しています。
- **Windows 11 標準スクリーンセーバープロトコル・高 DPI 対応**：
  - `/s`（全画面）、`/c`（設定）、`/p <HWND>`（システムプレビュー）に完全対応し、`PerMonitorV2` DPI スケーリングおよびマルチモニター個別出力制御を備えています。

---

## 設計の特徴

- **透過と背景スタイル**：
  - **ぼかしデスクトップ**：起動時に各モニターのデスクトップをキャプチャし、ダウンサンプル + 3-pass ガウス近似ボックスぼかしとバイリニアアップサンプルで背景を生成し、暗さの調整も可能です。
  - **リキッドグラス（Liquid Glass）**：キャラクターのシルエット本体の輪郭をくっきり保ちながら、東方キャラクターの 3D ハイトフィールド法線マップを生成して周囲のぼかし背景を動的に屈折・揺らぎ表現します。
  - **クリアデスクトップ / 単色背景**：透過スルー表示と単色背景モードにも対応しています。
- **フリッカー防止の左右動的フィル（初期設定で有効）**：
  - 16 フレーム先読みと画面 1/2 超の輝度ヒステリシス追跡により、左右の外周領域が本編の場面転換に滑らかに追従し、ちらつきを完全に防ぎます。
- **16:9 / 4:3 同期再生とアンチエイリアス拡大**：
  - タイムラインと画質を揃えた **16:9（AI 拡張フル · 1920×1080）** と **4:3（高画質クロップ · 1440×1080）** の 2 バージョン MP4 および同期音声を内蔵し、シャープ化バイリニア拡大、マルチモニター同期、外部 `.mp4` 動画・`.mp3` / `.wav` / `.ogg` 音声再生に対応しています。

---

## オリジナル出典・クレジット

- **オリジナル PV**：`sm8628149 - 【東方】Bad Apple!!　ＰＶ【影繪】`（https://www.nicovideo.jp/watch/sm8628149）
- **オリジナル壁紙／スクリーンセーバー制作者**：
  - `jun`（`BadApple!!_1.0.3`）
  - `Grey_Lee`（`BadAppleScr2` / http://blog.bcse.tw/bad-apple-screensaver-2）
- **4:3 動画出典**：https://www.bilibili.com/video/BV1x5411o7Kn/
- **16:9 動画出典**：https://www.youtube.com/watch?v=DeYs_ZTzMzA

---

## ビルドとインストール

### ビルド
```powershell
cargo test --locked
cargo build --release --locked
.\scripts\adversarial-check.ps1   # adversarial / hardening gate
New-Item -ItemType Directory -Force -Path dist | Out-Null
Copy-Item -Force target\release\BadAppleScreenSaver-rs.exe dist\BadAppleScreenSaver-rs.scr
```

### 使用方法とインストール
- **設定を開く**：`dist\BadAppleScreenSaver-rs.scr` をダブルクリックするか、右クリックして「構成」を選択します。
- **今すぐスクリーンセーバーを起動**：`dist\BadAppleScreenSaver-rs.scr /s`
- **Windows 11 へのインストール**：`BadAppleScreenSaver-rs.scr` を右クリックして「インストール」を選択するか、`C:\Windows\System32\` にコピーして Windows の「スクリーンセーバーの変更」から選択してください。「アイドル検出」モードはサインイン時に常に**インストール済みのファイル**を起動します。右クリック「インストール」はファイルをコピーせず、その場所のまま使用するため、先に `.scr` を固定のフォルダーに置いてからインストールしてください（後で移動・削除しないこと）。`C:\Windows\System32\` にコピーしても構いません。

### アンインストール方法
- **自動削除（推奨）**：`dist\uninstall.bat` を実行してください（管理者権限を取得し、実行中のプロセス終了、`System32` / `SysWOW64` 内の `BadAppleScreenSaver-rs.scr` 削除、レジストリ `SCRNSAVE.EXE` の解除、`%APPDATA%\BadAppleScreenSaver-rs` と `%LOCALAPPDATA%\BadAppleScreenSaver-rs`（動画キャッシュ・更新の一時ファイル）の削除を行います）。
- **手動削除**：
  1. Windows の「スクリーンセーバーの変更」で `(なし)` に切り替えます。
  2. `C:\Windows\System32\BadAppleScreenSaver-rs.scr` を削除します。
  3. `%APPDATA%\BadAppleScreenSaver-rs` と動画キャッシュ `%LOCALAPPDATA%\BadAppleScreenSaver-rs` を削除します。

---

### システム起動時に透明にならない場合
Windows 8 以降、Windows が自動起動したスクリーンセーバーは別の画面で実行され、どのアプリもデスクトップをキャプチャできません（標準の「バブル」も同様。「再開時にログオン画面に戻る」の設定とは無関係）。そのため**ぼかした壁紙**を背景に使います（「プレビュー」には影響しません）。本当の透明効果が必要な場合は、設定の「**起動モード**」ページで「**アイドル検出**」を選んでください。サインイン後に通知領域に常駐し、通常のデスクトップ上で自分で起動します（動画再生中・全画面アプリ・プレゼンテーション中は起動しません）。右クリックで「保護を開始／設定／終了」、終了時の自動ロックと N 分後の画面オフも設定できます。「起動モード」ページは Windows のスクリーンセーバーとの競合を検出し、無効化ボタンと Windows 設定を開くボタンを表示します。共有 PC や会社管理の PC では、Windows モードで「再開時にログオン画面に戻る」を使ってください。

## 発行者設定（初回のみ）とリリース

更新は **2 つの独立した署名**が両方とも検証できた場合のみインストールされます。CI の **minisign** 署名（秘密鍵は保護された GitHub `release` Environment、公開鍵は `assets/updater.pub` から組み込み）と、メンテナーの **YubiKey（OpenPGP）承認署名**（バージョン＋`.scr` の SHA-256 に対する `BadAppleScreenSaver-rs.approval.asc`、承認者の鍵は `assets/release-approvers.pub` から組み込み）です。GitHub アカウント・ワークフロー・minisign 鍵のいずれかが侵害されても、それだけでは更新を配信できません。CBXShell-RS と同じ方式です。

1. YubiKey：`powershell -ExecutionPolicy Bypass -File scripts\setup-gpg-signing.ps1`（YubiKey 上の既存 Ed25519 GnuPG 鍵を使用し、コミット／タグ署名、`pre-push` フック、`assets/release-approvers.pub` を設定）。推奨：`ykman openpgp keys set-touch sig on`。GPG 公開鍵を GitHub に登録しておく必要があります。
2. `npx @tauri-apps/cli@2 signer generate -w "$HOME\.tauri\badapple.key"`（パスワード設定推奨）→ `badapple.key.pub` の内容を `assets/updater.pub` に貼り付けてコミット。**秘密鍵はコミットしない**でください。
3. **Settings › Environments** で `release` を作成し、**Required reviewers** を有効化、デプロイ対象をタグ `v*` に限定、シークレット `BA_UPDATER_KEY`（`badapple.key` の内容）と `BA_UPDATER_KEY_PASSWORD`（パスワードを設定した場合のみ。GitHub は空のシークレットを受け付けません）を追加。
4. 推奨：`refs/tags/v*` を管理者のみに制限する Ruleset、既定ブランチの **Require signed commits** と force push 禁止。GitHub CLI をインストール（`gh auth login`）。
5. リリース：`Cargo.toml` の `version` を更新してコミット → `git tag -s vX.Y.Z -m vX.Y.Z` → `main` とタグを push → Actions で `sign` を承認（CI は**下書き** Release を作成）→ `scripts\approve-release.ps1 -Tag vX.Y.Z` で YubiKey 承認署名を付けて公開。

ローカルビルドの出力：`dist\BadAppleScreenSaver-rs.scr`（`.\scripts\build.ps1`、`-Sign` で署名付き更新マニフェストも生成）。公開済みの鍵は直接置き換えず、新しい鍵を追記した版を旧鍵で署名・承認して配布してから切り替えてください。予備の YubiKey も承認者として登録しておくことを推奨します。

---

## ライセンス

- **プログラムソースコード**：本プロジェクトのソースコードは **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)** のもとでライセンスされています（全文は [GNU GPL v3.0](https://www.gnu.org/licenses/gpl-3.0.html) をご参照ください）。
- **映像・音声等の権利について**：本プログラムに内蔵または参照される映像・音源・音楽および関連キャラクター・二次創作物の著作権その他一切の権利は、それぞれの原著作者および出典元に帰属し、`GPL-3.0-or-later` の適用対象**外**です。
- **免責事項**：本プログラムは無保証（商品性や特定目的への適合性を含む一切の明示・黙示の保証なし）で提供されます。
