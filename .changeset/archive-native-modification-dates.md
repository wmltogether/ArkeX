---
default: patch
area: files
---

Extracted RAR files and folders and standalone gzip files keep their stored modification dates through the bundled native readers; On macOS and Linux, restoring folder dates skips symlinks and non-directory entries.

<!-- zh-TW -->
透過內建原生讀取器解壓縮的 RAR 檔案與資料夾、獨立 gzip 檔案會保留原本的修改日期；在 macOS 與 Linux，還原資料夾日期時會略過符號連結與非目錄項目。

<!-- zh-CN -->
通过内置原生读取器解压的 RAR 文件与文件夹、独立 gzip 文件会保留原本的修改日期；在 macOS 与 Linux，恢复文件夹日期时会跳过符号链接与非目录项目。
