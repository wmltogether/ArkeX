<p align="center"><img src="crates/app/assets/brand/arkex-macos.png" width="88" alt="ArkeX"></p>

<h1 align="center">ArkeX</h1>

<p align="center"><b>A fast, modern Finder alternative for macOS that never makes you wait. Built with Rust and GPUI.</b><br>
ArkeX 是 <a href="https://github.com/Koimsurai/Arke">Arke</a> 的独立分支，专注于 macOS。</p>

<p align="center"><strong>ArkeX 正在快速迭代中，暂时不提供稳定版本。</strong></p>

<p align="center"><a href="README.md">English</a> · <b>简体中文</b> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <a href="README.ru.md">Русский</a> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<p align="center">
  <img src="https://img.shields.io/badge/macOS-13%2B-18181b?logo=apple&logoColor=white" alt="macOS 13 or later">
  <img src="https://img.shields.io/badge/Apple_Silicon_%26_Intel-supported-c2410c" alt="Apple Silicon and Intel">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-52525b" alt="AGPL-3.0"></a>
</p>

<p align="center">
  <a href="#开始使用">开始使用</a> ·
  <a href="https://github.com/wmltogether/ArkeX/releases">版本发布</a> ·
  <a href="https://github.com/wmltogether/ArkeX/issues">反馈与建议</a>
</p>

![ArkeX 的英文界面，显示侧栏、文件列表和预览面板](.github/assets/macos/overview.png)

## macOS 特色

- **现代化界面**　GPU 加速渲染，支持主题切换，以及 macOS 26 及以上版本的 Liquid Glass（WIP）。
- **高性能索引**　针对 macOS 与 APFS 文件系统优化的索引组件，结合批量元数据读取与 Trigram 文件名索引，加速文件查找。
- **文件搜索**　按文件名、拼音或首字母查找文件和目录，支持通过“这台 Mac”进行全局文件名搜索。
- **熟悉的操作方式**　地址栏、文件预览、快捷开启终端和属性设置，兼顾跨平台桌面用户的使用习惯。
- **内置压缩工具**　直接压缩、浏览和解压常见格式的压缩包。
- **网络连接**　内置 SFTP、WebDAV 连接，支持浏览系统已挂载的 SMB 共享。

## 功能

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="把工具栏的删除按钮拖进布局编辑器的垃圾桶"></picture><br><b>布局编辑器</b><br>直接在窗口上拖动工具栏的按钮和侧边栏的区块，用不到的可以隐藏。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="滚动浏览照片视图，旁边标出月份和年份"></picture><br><b>照片视图</b><br>照片按原本的长宽比排列，不裁切，旁边标出月份和年份。</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="分成左右两个窗格的标签页，左边详细信息、右边图标"></picture><br><b>拆分视图</b><br>一个标签页里放两个窗格，同步浏览或比较两边的内容。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="快速预览 Markdown 文件"></picture><br><b>快速预览</b><br>按空格键就能查看图片、相机 RAW 文件、PDF、Office、Markdown、代码、压缩包、视频和音频。<b>macOS 音视频预览为 WIP（开发中）。</b></td>
  </tr>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/macos/context-menu.png" alt="ArkeX 在 macOS 上的右键菜单"><br><b>快速的右键菜单</b><br>Arke 自己的菜单。</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="浅色与深色的主题和强调色设置"></picture><br><b>自己的配色</b><br>浅色、深色、深灰三种主题，可以换强调色、背景色调或背景图片。</td>
  </tr>
</table>

- **搜索**：边打边找，范围可以是文件夹或整台电脑，能按类型、大小、日期筛选，也能搜索文件内容（[搜索语法](docs/search.md)，英文）。
- **文件操作**：任务会排队、可以暂停，能撤销和重做；批量重命名；用暂存架收集文件。
- **位置**：网络共享离线时马上告诉你，也支持 Android MTP（**WIP**）、SFTP 和 WebDAV（实验性），以及 zip、7z、tar、RAR 压缩包。
- **键盘与屏幕阅读器**：所有操作都能用键盘完成，快捷键都能更改（[键盘指南](docs/keyboard.md)，英文）；支持屏幕阅读器，已用 NVDA 检查过。

## 开始使用

需要 **macOS 13.0 或更高版本**。

1. 前往 [Releases](https://github.com/wmltogether/ArkeX/releases)，根据 Mac 的芯片选择安装包。搭载 Apple 芯片的机型请选择文件名以 `macos-arm64.dmg` 结尾的版本，Intel 机型请选择以 `macos-x64.dmg` 结尾的版本。
2. 打开磁盘映像，将 **ArkeX.app** 拖到“应用程序”文件夹。
3. 首次打开时，macOS 可能会拦截使用临时签名（ad hoc）的版本。确认下载来源可信后，可在“系统设置 → 隐私与安全性”中允许打开 ArkeX。

### 首次启动被拦截时

如果 macOS 阻止打开应用，请先确认安装包来自本仓库的 [Releases](https://github.com/wmltogether/ArkeX/releases)。将应用拖到“应用程序”后，可打开“终端”，运行以下命令移除下载隔离标记，再启动 ArkeX。

```sh
xattr -dr com.apple.quarantine "/Applications/ArkeX.app"
open "/Applications/ArkeX.app"
```

`xattr` 命令仅处理 ArkeX.app 及其内部文件的下载隔离标记。若应用安装在其他位置，请替换为实际路径。也可以按 [Apple 的说明](https://support.apple.com/zh-cn/102445)，在“隐私与安全性”中允许打开。

### 从源码构建

如果没有适用的安装包，可以从源码构建。先安装包含 macOS SDK 的 Xcode、CMake、Python 3 和 rustup，再运行以下命令。

```sh
git clone https://github.com/wmltogether/ArkeX.git
cd ArkeX
./script/build_and_run.sh
```

脚本会构建并启动 ArkeX。可在命令末尾加上要打开的文件夹路径。详见[构建说明](CONTRIBUTING.md#macos)。

<details>
<summary><b>应用数据保存在哪里？</b></summary>

- 设置和应用数据保存在 `~/Library/Application Support/ArkeX`。
- 缓存保存在 `~/Library/Caches/ArkeX`。

</details>

## 许可

ArkeX 是 Arke 的修改版，依照 [AGPL-3.0](LICENSE) 分发。版权和再分发声明见 [NOTICE](NOTICE)。第三方声明与许可全文分别见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) 和 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。

</details>

<details>
<summary><b>为什么 SmartScreen 或杀毒软件会警告？</b></summary>

exe 没有代码签名，新的未签名 exe 在 SmartScreen 那里没有信誉。每个版本都附 SHA-256 校验值和 VirusTotal 扫描结果；`gh attestation verify arke-<版本>.exe -R Koimsurai/Arke` 可以确认 exe 是由这个仓库的发布流程构建的，你也可以从源代码自己编译。

有些杀毒软件会拦截每个新版本，直到你允许为止。如果更新后新版本被拦截，Arke 会换回你原来的版本并告诉你；允许 `arke.exe` 后再更新一次即可。

</details>

<details>
<summary><b>会有 Linux 或 macOS 版吗？</b></summary>

Linux 已经有[预览版](#linux-预览版)。macOS 版会晚一些：第一轮研究确认 Arke 能在 Mac 上运行，但还没有时间表（[目前进展](https://github.com/Koimsurai/Arke/discussions/1314)）。

</details>

## Arke 不会做的事

这些需求经常被提出，答案也已经确定；[原因和替代做法](docs/what-arke-wont-do.md)（英文）。

- **在 Arke 里运行的插件。** 其他程序通过[集成 API](docs/integration.md)（英文）与它配合。
- **默认把代码放进其他程序。** 替换它们的“打开”和“保存”对话框就得这么做，[目前的情况看这里](https://github.com/Koimsurai/Arke/discussions/1288)。
- **自己以管理员身份运行。** 只有需要权限的那项操作才会询问。
- **为单个程序做专门支持。**
- **换成 Windows 原生的右键菜单。** 其他程序的项目在 Arke 的菜单里也有，想全部放在第一层，打开 设置 › 右键菜单 ›“直接在菜单中显示‘更多选项’的项目”。
- **你没要求的网络连接**，或遥测。
- **网页浏览器**。
- **每个偏好都有设置**，或**任何让 Arke 变慢的东西**。
- **Pull request**，大约到 1.0 才会开放。

## 反馈

**设置 › 关于与更新 › 反馈问题** 会填好版本信息、主要设置和最近的日志，账户、计算机、服务器和文件名都会先去掉。另外也会附上 Arke 的安装方式（文件夹名称去掉）和内存用量、Windows 安全中心列出的杀毒软件及是否开启、杀毒的文件系统筛选器，以及每个磁盘的类型、文件系统、是否为 Dev Drive、BitLocker 是否锁定和剩余空间（卷标去掉）。发送前会先看到完整内容。如果 Arke 打不开，日志文件在 `%LOCALAPPDATA%\Arke\arke.log`（Linux 上是 `~/.local/state/arke/arke.log`）。想法和翻译用词的指正也欢迎提交 [issue](https://github.com/Koimsurai/Arke/issues)。

## 支持 Arke

Arke 免费、开源，没有付费版，所有功能每个人都能用。如果想表达感谢，可以通过[爱发电](https://afdian.com/a/koimsurai)（微信支付、支付宝）或 [Ko-fi](https://ko-fi.com/koimsurai) 支持。收到的钱只会花在开发用的 AI 工具和测试用的机器上。赞助不会解锁任何东西，不赞助也完全没关系。

## 从源代码编译

需要 Windows 10 或 11、MSVC 生成工具和 rustup。

```bash
cargo arke                     # run
cargo nextest run --workspace  # tests
```

开发约定和发版流程见 [CONTRIBUTING.md](CONTRIBUTING.md)，代码结构见 [docs/architecture.md](docs/architecture.md)（均为英文）。

## 代码签名政策

Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/)（由 SignPath.io 免费提供代码签名，证书由 SignPath Foundation 颁发）。提交、审查与批准：[Koimsurai](https://github.com/Koimsurai)。只有本仓库的 GitHub Actions 发版流程从 tag 构建出的 exe 会被签名，并且每个版本签名前都经过人工批准。

## 隐私

Arke 不会收集或发送任何关于你或你的文件的数据。它只会在这些时候联网：到 GitHub 检查新版本（可以关闭）、下载新版，以及连接到你自己打开的网络位置（[详细说明](docs/system-changes.md#network-access)，英文）。

## 致谢

Arke 基于 Zed 编辑器的界面框架 [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui)。搜索语法参考了 [Everything](https://www.voidtools.com/)，外观深受 [Files](https://files.community/) 影响，标签页侧边栏则致敬了 Arc 浏览器。感谢 [LINUX DO](https://linux.do) 社区。

Arke 是播客 [Windows Weekly 第 1013 期](https://twit.tv/shows/windows-weekly/episodes/1013)的推荐应用，登上了[阮一峰《科技爱好者周刊》第 420 期](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html)，[Thurrott](https://www.thurrott.com/windows/windows-11/344630/tip-get-this-free-rust-based-file-explorer-replacement)、[Neowin](https://www.neowin.net/news/all-new-windows-11-file-explorer-shows-insane-speed-feats-vs-official-microsoft-app/)、[Wccftech](https://wccftech.com/this-free-rust-based-windows-11-file-explorer-alternative-sends-20000-files-to-the-recycle-bin-in-just-0-2-seconds-over-200x-faster-than-microsofts-own/)、日本的[窗之杜](https://forest.watch.impress.co.jp/docs/review/2163895.html)、德国的 [WinFuture](https://winfuture.de/news,163197.html) 和法国的 [IT-Connect](https://www.it-connect.fr/arke-alternative-explorateur-fichiers-windows/) 也介绍过它。Arke 还收录在 [awesome-rust](https://github.com/rust-unofficial/awesome-rust)、[awesome-gpui](https://github.com/zed-industries/awesome-gpui) 和 [AlternativeTo](https://alternativeto.net/software/arke/about/)。

## 名字的由来

在希腊神话里，Arke（读作 AR-kee）是彩虹女神、众神信使 Iris 的双胞胎姐妹。我一开始想叫它 Iris：快、漂亮，总是把东西从一个地方带到另一个地方。但 Iris 大家都认识了。Arke 原本也有闪着虹光的翅膀，后来她站到了泰坦那一边，翅膀被宙斯收走。也有人说，她就是姐妹身旁那道比较淡的第二道彩虹，下次看到双彩虹，不妨找找她。这个名字也是在向 Arc 浏览器致敬。

## Star 趋势

<a href="https://www.star-history.com/#Koimsurai/Arke&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date&theme=dark">
    <img src="https://api.star-history.com/svg?repos=Koimsurai/Arke&type=Date" alt="Arke 的 GitHub star 数变化">
  </picture>
</a>

## 许可证

[AGPL-3.0](LICENSE)。第三方声明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)，依赖项的许可证文本见 [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md)。

你可以 fork 并修改 Arke。公开发布修改版时，请保留版权声明、注明是修改版，并换上自己的名称和标志：见 [NOTICE](NOTICE) 和 [TRADEMARK.md](TRADEMARK.md)。

Copyright © 2026 Koimsurai ([NOTICE](NOTICE))
