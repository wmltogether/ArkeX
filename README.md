<p align="center"><img src="crates/app/assets/brand/arkex-macos.png" width="88" alt="ArkeX"></p>

<h1 align="center">ArkeX</h1>

<p align="center"><b>A fast, modern Finder alternative for macOS that never makes you wait. Built with Rust and GPUI.</b><br>
ArkeX is an independent macOS-focused fork of <a href="https://github.com/Koimsurai/Arke">Arke</a>.</p>

<p align="center"><strong>ArkeX is evolving rapidly. No stable release is available yet.</strong></p>

<p align="center"><b>English</b> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-13%2B-18181b?logo=apple&logoColor=white" alt="macOS 13 or later">
  <img src="https://img.shields.io/badge/Apple_Silicon_%26_Intel-supported-c2410c" alt="Apple Silicon and Intel">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-52525b" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="#get-started">Get started</a> ·
  <a href="https://github.com/wmltogether/ArkeX/releases">Releases</a> ·
  <a href="https://github.com/wmltogether/ArkeX/issues">Feedback</a>
</p>

![ArkeX on macOS in English, showing the sidebar, file list and preview pane](.github/assets/macos/overview.png)

## macOS highlights

- **Modern interface.** GPU-accelerated rendering, theme switching and Liquid Glass on macOS 26 and later (WIP).
- **High-performance indexing.** An index optimized for macOS and APFS, combining bulk metadata reads with trigram filename indexing for faster file searches.
- **File search.** Find files and folders by name, pinyin or initials, and use **This Mac** for global filename searches.
- **Familiar controls.** An address bar, file previews, quick access to a terminal and file properties, with controls familiar to desktop users across platforms.
- **Built-in archive tools.** Create, browse and extract archives in common formats.
- **Network connections.** Built-in SFTP and WebDAV connections, plus browsing of SMB shares mounted by the system.

## Features

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Dragging the Delete button from the toolbar into the layout editor's bin"></picture><br><b>Layout editor</b><br>Drag the toolbar's buttons and the sidebar's sections right on the window, and hide what you don't use.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Scrolling through the Photos view, the months and years beside it"></picture><br><b>Photos view</b><br>Pictures at their own shapes, none cropped, with the months and years beside them.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="A tab split into two panes, details on the left and icons on the right"></picture><br><b>Split view</b><br>Two panes in a tab that browse in sync or compare their contents.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Quick Look showing a Markdown file"></picture><br><b>Quick Look</b><br>Space previews images, camera raw files, PDF, Office, Markdown, code, archives, videos and audio. <b>Audio and video preview on macOS is WIP.</b></td>
  </tr>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/macos/context-menu.png" alt="ArkeX context menu on macOS"><br><b>A fast context menu</b><br>Arke's own context menu.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Theme and accent color settings, light and dark"></picture><br><b>Your colors</b><br>Light, dark and dark gray themes, accent colors, and a background tint or image.</td>
  </tr>
</table>

- **Search**: as you type, in a folder or the whole computer, with filters for type, size and date, and
  inside files ([search syntax](docs/search.md)).
- **Files**: a queue you can pause, undo and redo, batch rename, and a shelf for collecting files.
- **Places**: network shares that fail fast when offline, Android MTP support (**WIP**), SFTP and WebDAV
  (experimental), and zip, 7z, tar and RAR archives.
- **Keyboard and screen readers**: everything can be reached from the keyboard, every shortcut can be
  changed ([keyboard guide](docs/keyboard.md)), and it works with screen readers (checked with NVDA).

## Get started

Requires **macOS 13.0 or later**.

1. On the [Releases](https://github.com/wmltogether/ArkeX/releases) page, choose the download ending in `macos-arm64.dmg` for Apple silicon or `macos-x64.dmg` for Intel.
2. Open the disk image and drag **ArkeX.app** to **Applications**.
3. macOS may block an ad hoc–signed build the first time you open it. If you trust the download source, allow ArkeX to open in **System Settings → Privacy & Security**.

### If macOS blocks the first launch

First confirm that the installer came from this repository’s [Releases](https://github.com/wmltogether/ArkeX/releases). After moving the app to **Applications**, open **Terminal** and run the following commands to remove its download quarantine flag and launch ArkeX.

```sh
xattr -dr com.apple.quarantine "/Applications/ArkeX.app"
open "/Applications/ArkeX.app"
```

The `xattr` command removes only the download quarantine attribute from ArkeX.app and its contents. If you installed the app elsewhere, use its actual path. You can also follow [Apple’s instructions](https://support.apple.com/en-us/102445) to allow the app in **Privacy & Security**.

### Build from source

If there’s no package for your Mac, you can build ArkeX from source. Install Xcode with the macOS SDK, CMake, Python 3 and rustup, then run the following commands.

```sh
git clone https://github.com/wmltogether/ArkeX.git
cd ArkeX
./script/build_and_run.sh
```

The script builds and launches ArkeX. To open a specific folder, pass its path to the script. See the [build instructions](CONTRIBUTING.md#macos) for details.

<details>
<summary><b>Where does ArkeX store its data?</b></summary>

- Settings and application data live in `~/Library/Application Support/ArkeX`.
- Caches live in `~/Library/Caches/ArkeX`.

</details>

## License

ArkeX is a modified distribution of Arke licensed under [AGPL-3.0](LICENSE). See [NOTICE](NOTICE) for copyright and redistribution notices, [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party notices and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) for license texts.

You can fork and change Arke. If you publish a modified version, keep the copyright notice, say that
it is modified, and give it its own name and logo: see [NOTICE](NOTICE) and
[TRADEMARK.md](TRADEMARK.md).

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
