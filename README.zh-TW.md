<p align="center"><img src="crates/app/assets/brand/arkex-macos.png" width="88" alt="ArkeX"></p>

<h1 align="center">ArkeX</h1>

<p align="center"><b>快速、現代化的 macOS Finder 替代工具，不讓你等待。以 Rust 與 GPUI 打造。</b><br>
ArkeX 是 <a href="https://github.com/Koimsurai/Arke">Arke</a> 的獨立分支，專注於 macOS。</p>

<p align="center"><strong>ArkeX 正在快速迭代中，暫時不提供穩定版本。</strong></p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <b>繁體中文</b> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-13%2B-18181b?logo=apple&logoColor=white" alt="macOS 13 or later">
  <img src="https://img.shields.io/badge/Apple_Silicon_%26_Intel-supported-c2410c" alt="Apple Silicon and Intel">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-52525b" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="#開始使用">開始使用</a> ·
  <a href="https://github.com/wmltogether/ArkeX/releases">版本發布</a> ·
  <a href="https://github.com/wmltogether/ArkeX/issues">意見回饋</a>
</p>

![ArkeX 的英文介面，顯示側邊欄、檔案清單與預覽面板](.github/assets/macos/overview.png)

## macOS 特色

- **現代化介面** GPU 加速繪製，支援主題切換，以及 macOS 26 及以上版本的 Liquid Glass（WIP）。
- **高效能索引** 針對 macOS 與 APFS 檔案系統最佳化的索引元件，結合中繼資料批次讀取與 Trigram 檔案名稱索引，加快檔案搜尋。
- **檔案搜尋** 依檔案名稱、拼音或首字母尋找檔案與資料夾，支援透過「這台 Mac」進行全域檔案名稱搜尋。
- **熟悉的操作方式** 位址列、檔案預覽、快速開啟終端機與屬性設定，兼顧跨平台桌面使用者的操作習慣。
- **內建壓縮工具** 直接建立、瀏覽及解壓縮常見格式的壓縮檔。
- **網路連線** 內建 SFTP、WebDAV 連線，支援瀏覽系統已掛載的 SMB 共用資料夾。

## 功能

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="把工具列的刪除按鈕拖進版面編輯器的垃圾桶"></picture><br><b>版面編輯器</b><br>直接在視窗上拖曳工具列的按鈕和側邊欄的區塊，用不到的可以隱藏。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="捲動相片檢視，旁邊標出月份和年份"></picture><br><b>相片檢視</b><br>照片照原本的長寬比排列，不裁切，旁邊標出月份和年份。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="分成左右兩個窗格的分頁，左邊詳細資料、右邊圖示"></picture><br><b>分割檢視</b><br>一個分頁裡放兩個窗格，同步瀏覽或比對兩邊的內容。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="快速預覽 Markdown 檔案"></picture><br><b>快速預覽</b><br>按空白鍵就能看圖片、相機 RAW 檔、PDF、Office、Markdown、程式碼、壓縮檔、影片和音訊。 <b>macOS 音訊與影片預覽為 WIP（開發中）。</b></td>
  </tr>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/macos/context-menu.png" alt="ArkeX 在 macOS 上的右鍵選單"><br><b>快速的右鍵選單</b><br>ArkeX 的右鍵選單。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="淺色與深色的主題和強調色設定"></picture><br><b>自己的配色</b><br>淺色、深色、深灰三種主題，可換強調色、背景色調或背景圖片。</td>
  </tr>
</table>

- **搜尋**：邊打邊找，範圍可以是資料夾或整台電腦，能依類型、大小、日期篩選，也能找檔案內容（[搜尋語法](docs/search.md)，英文）。
- **檔案操作**：工作會排隊、可以暫停，能復原與重做；一次重新命名多個檔案；用暫存架收集檔案。
- **位置** 網路位置離線時會迅速通知，並支援 Android MTP（**WIP**）、SFTP 和 WebDAV（實驗性），以及 zip、7z、tar、RAR 壓縮檔。
- **鍵盤與螢幕閱讀器**：全部都能用鍵盤操作，快速鍵都能改（[鍵盤指南](docs/keyboard.md)，英文）；支援螢幕閱讀器，已用 NVDA 檢查過。

## 開始使用

需要 **macOS 13.0 或更新版本**。

1. 前往 [Releases](https://github.com/wmltogether/ArkeX/releases)，Apple Silicon 機型請選擇檔名以 `macos-arm64.dmg` 結尾的版本，Intel 機型請選擇以 `macos-x64.dmg` 結尾的版本。
2. 開啟磁碟映像檔，將 **ArkeX.app** 拖至「應用程式」資料夾。
3. 首次開啟時，macOS 可能會封鎖使用臨時簽署（ad hoc）的版本。確認下載來源可信後，可在「系統設定 → 隱私權與安全性」允許開啟 ArkeX。

### 首次啟動遭到封鎖時

請先確認安裝檔來自本儲存庫的 [Releases](https://github.com/wmltogether/ArkeX/releases)。將應用程式拖至「應用程式」後，可開啟「終端機」，執行下列指令以移除下載隔離標記，再啟動 ArkeX。

```sh
xattr -dr com.apple.quarantine "/Applications/ArkeX.app"
open "/Applications/ArkeX.app"
```

`xattr` 指令只會移除 ArkeX.app 及其內部檔案的下載隔離標記。若安裝在其他位置，請改用實際路徑。也可依照 [Apple 的說明](https://support.apple.com/zh-tw/102445)，在「隱私權與安全性」允許開啟。

### 從原始碼建置

若沒有適用的安裝檔，可以從原始碼建置。請先安裝包含 macOS SDK 的 Xcode、CMake、Python 3 與 rustup，再執行以下指令。

```sh
git clone https://github.com/wmltogether/ArkeX.git
cd ArkeX
./script/build_and_run.sh
```

指令碼會建置並啟動 ArkeX。若要開啟特定資料夾，可在指令末尾加上其路徑。詳見[建置說明](CONTRIBUTING.md#macos)。

<details>
<summary><b>ArkeX 的資料儲存在哪裡？</b></summary>

- 設定與應用程式資料儲存於 `~/Library/Application Support/ArkeX`。
- 快取儲存於 `~/Library/Caches/ArkeX`。

</details>

## 授權

ArkeX 是 Arke 的修改版本，依照 [AGPL-3.0](LICENSE) 散布。著作權與再散布聲明見 [NOTICE](NOTICE)。第三方聲明與授權全文分別見 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) 與 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。

你可以 fork 並修改 Arke。公開發佈修改版時，請保留版權聲明、註明是修改版，並換上自己的名稱和標誌：見
[NOTICE](NOTICE) 和 [TRADEMARK.md](TRADEMARK.md)。

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
