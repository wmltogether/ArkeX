<p align="center"><img src="crates/app/assets/brand/arkex-macos.png" width="88" alt="ArkeX"></p>

<h1 align="center">ArkeX</h1>

<p align="center"><b>待たせない、速くてモダンな macOS 向け Finder 代替アプリ。Rust と GPUI で開発。</b><br>
ArkeX は <a href="https://github.com/Koimsurai/Arke">Arke</a> の独立したフォークで、macOS に注力しています。</p>

<p align="center"><strong>ArkeX は急速に開発を進めています。安定版はまだ提供していません。</strong></p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <b>日本語</b> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-13%2B-18181b?logo=apple&logoColor=white" alt="macOS 13 or later">
  <img src="https://img.shields.io/badge/Apple_Silicon_%26_Intel-supported-c2410c" alt="Apple Silicon and Intel">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-52525b" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="#使い始める">使い始める</a> ·
  <a href="https://github.com/wmltogether/ArkeX/releases">リリース</a> ·
  <a href="https://github.com/wmltogether/ArkeX/issues">フィードバック</a>
</p>

![英語表示の macOS 版 ArkeX。サイドバー、ファイル一覧、プレビューを表示](.github/assets/macos/overview.png)

## macOS 向けの特徴

- **モダンな UI** GPU による描画の高速化、テーマの切り替え、macOS 26 以降の Liquid Glass に対応（WIP）。
- **高速なインデックス** macOS と APFS に最適化したインデックス。メタデータの一括読み取りとトライグラムによるファイル名の索引で、検索を高速化します。
- **ファイル検索** 名前、ピンイン、頭文字でファイルやフォルダーを検索。「この Mac」でファイル名を横断検索できます。
- **使い慣れた操作** アドレスバー、ファイルプレビュー、ターミナルへの素早いアクセス、プロパティ設定など、複数の OS に慣れたユーザーにも使いやすい操作を備えています。
- **圧縮・展開ツールを内蔵** 一般的な形式のアーカイブを作成、閲覧、展開できます。
- **ネットワーク接続** SFTP と WebDAV の接続機能を内蔵。システムでマウントした SMB 共有も閲覧できます。

## 機能

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="ツール バーの削除ボタンをレイアウト エディターのごみ箱へドラッグしている様子"></picture><br><b>レイアウト エディター</b><br>ツール バーのボタンやサイドバーのセクションをウィンドウ上で直接ドラッグして並べ替え、使わないものは非表示にできます。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="写真表示をスクロールしている様子。横に月と年が表示されている"></picture><br><b>写真表示</b><br>写真を元の縦横比のまま、切り抜かずに並べ、横に月と年を表示します。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="2 つのペインに分割したタブ。左は詳細表示、右はアイコン表示"></picture><br><b>分割表示</b><br>1 つのタブに 2 つのペインを置き、同期して閲覧したり、内容を比較したりできます。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Markdown ファイルを表示しているクイックルック"></picture><br><b>クイックルック</b><br>スペース キーで、画像、カメラの RAW ファイル、PDF、Office、Markdown、コード、アーカイブ、動画、音声をプレビューできます。 <b>macOS の音声・動画プレビューは開発中です（WIP）。</b></td>
  </tr>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/macos/context-menu.png" alt="macOS 版 ArkeX のコンテキストメニュー"><br><b>高速なコンテキスト メニュー</b><br>ArkeX のコンテキストメニュー。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="ライトとダークのテーマとアクセント カラーの設定"></picture><br><b>好みの配色</b><br>ライト、ダーク、ダーク グレーのテーマ、アクセント カラー、背景の色合いや画像。</td>
  </tr>
</table>

- **検索**：入力に合わせて、フォルダーまたは PC 全体を検索します。種類、サイズ、日付でのフィルターや、ファイルの中身の検索にも対応します（[検索構文](docs/search.md)、英語）。
- **ファイル**：一時停止、元に戻す、やり直しができるジョブ キュー、一括名前変更、ファイルを集めておくシェルフ。
- **場所** オフライン時にすぐ通知するネットワーク共有、Android MTP 対応（**WIP**）、SFTP と WebDAV（試験的）、zip、7z、tar、RAR のアーカイブ。
- **キーボードとスクリーン リーダー**：すべての操作をキーボードで行え、ショートカットはすべて変更できます（[キーボード ガイド](docs/keyboard.md)、英語）。スクリーン リーダーにも対応しています（NVDA で確認済み）。

## 使い始める

**macOS 13.0 以降**が必要です。

1. [Releases](https://github.com/wmltogether/ArkeX/releases) で、Apple Silicon は末尾が `macos-arm64.dmg`、Intel は `macos-x64.dmg` のファイルを選びます。
2. ディスクイメージを開き、**ArkeX.app** を「アプリケーション」にドラッグします。
3. ad hoc 署名のビルドは初回起動時に macOS にブロックされることがあります。配布元を信頼できる場合は、**システム設定 → プライバシーとセキュリティ**で ArkeX の起動を許可してください。

### 初回起動がブロックされた場合

まず、このリポジトリの [Releases](https://github.com/wmltogether/ArkeX/releases) から入手したことを確認してください。アプリを「アプリケーション」に移した後、「ターミナル」で次のコマンドを実行すると、ダウンロードの隔離属性を削除して ArkeX を起動できます。

```sh
xattr -dr com.apple.quarantine "/Applications/ArkeX.app"
open "/Applications/ArkeX.app"
```

`xattr` コマンドは、ArkeX.app とその内部ファイルのダウンロード隔離属性だけを削除します。別の場所にインストールした場合は、実際のパスに置き換えてください。[Apple の説明](https://support.apple.com/ja-jp/102445)に従い、「プライバシーとセキュリティ」から許可することもできます。

### ソースからビルド

お使いの Mac 向けのパッケージがない場合は、ソースからビルドできます。macOS SDK を含む Xcode、CMake、Python 3、rustup をインストールして、次のコマンドを実行してください。

```sh
git clone https://github.com/wmltogether/ArkeX.git
cd ArkeX
./script/build_and_run.sh
```

スクリプトは ArkeX をビルドして起動します。特定のフォルダーを開くには、そのパスを引数に渡してください。詳しくは[ビルド手順](CONTRIBUTING.md#macos)をご覧ください。

<details>
<summary><b>ArkeX のデータの保存先</b></summary>

- 設定とアプリデータは `~/Library/Application Support/ArkeX` に保存します。
- キャッシュは `~/Library/Caches/ArkeX` に保存します。

</details>

## ライセンス

ArkeX は Arke の改変版で、[AGPL-3.0](LICENSE) に基づいて配布しています。著作権と再配布に関する告知は [NOTICE](NOTICE) をご覧ください。第三者に関する告知とライセンス全文は [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) と [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) にあります。

Arke はフォークして変更できます。変更版を公開する場合は、著作権表示を残し、変更版であることを明記し、独自の名前とロゴを付けてください。詳しくは [NOTICE](NOTICE) と [TRADEMARK.md](TRADEMARK.md) をご覧ください。

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
