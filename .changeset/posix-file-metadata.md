---
default: patch
area: macos
---

macOS and Linux: apply native file metadata and dotfile visibility consistently in browsing, previews and search; Show POSIX permissions and actual allocated size where available; Preserve macOS Finder hidden flags and avoid reading dataless cloud files; Unsupported Windows attribute edits no longer silently succeed on Linux; macOS always conceals .DS_Store and .localized, including in archive previews, and excludes them from newly created ZIP archives.

<!-- zh-TW -->
macOS 與 Linux：瀏覽、預覽與搜尋一致套用原生檔案資訊及點檔案顯示規則；顯示 POSIX 權限及可取得的實際磁碟占用，保留 macOS Finder 隱藏標記並避免讀取尚未下載的雲端檔案；Linux 不再對不支援的 Windows 屬性修改回報成功；macOS 一律隱藏 .DS_Store 與 .localized，壓縮包預覽也套用此規則，新建 ZIP 壓縮包時亦會排除它們。

<!-- zh-CN -->
macOS 与 Linux：浏览、预览和搜索一致应用原生文件信息及点文件显示规则；显示 POSIX 权限及可获取的实际磁盘占用，保留 macOS Finder 隐藏标记并避免读取尚未下载的云端文件；Linux 不再对不支持的 Windows 属性修改报告成功；macOS 始终隐藏 .DS_Store 和 .localized，压缩包预览也应用此规则，创建 ZIP 压缩包时也会排除它们。
