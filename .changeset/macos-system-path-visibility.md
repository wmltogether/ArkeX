---
default: patch
area: macos
---

macOS: Always hide /.file and /.vol at the system root and Spotlight/FSEvents metadata at verified volume roots; Exclude these locations from new ZIP archives while preserving ordinary files and folders with the same names.

<!-- zh-TW -->
macOS：一律隱藏系統根目錄的 /.file、/.vol，以及經核實卷根目錄的 Spotlight/FSEvents 中繼資料；新建 ZIP 壓縮包時排除這些位置，保留普通目錄中的同名檔案與資料夾。

<!-- zh-CN -->
macOS：始终隐藏系统根目录的 /.file、/.vol，以及经过核验的卷根目录中的 Spotlight/FSEvents 元数据；创建 ZIP 压缩包时排除这些位置，保留普通目录中的同名文件和文件夹。
