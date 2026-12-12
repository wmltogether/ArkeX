---
default: minor
---

Linux: the background service for whole-computer search (Settings › Search › Live updates) comes to Linux: it follows each local disk as a whole from boot on, btrfs subvolumes included, so changes made while Arke is closed are found as soon as it opens, without walking the disk again; each user hears only of folders they can open. On NixOS, the module of Arke's flake turns it on (programs.arke.searchService)

<!-- zh-TW -->
Linux：全電腦搜尋的背景服務（設定 › 搜尋 › 即時更新）也支援 Linux 了：開機後就整顆追蹤每個本機磁碟（包括 btrfs 子卷），Arke 關閉時的變更在開啟時立刻就搜得到，不必重新掃描磁碟；每位使用者只會得知自己能開啟的資料夾裡的變更。NixOS 則由 Arke flake 的模組開啟（programs.arke.searchService）

<!-- zh-CN -->
Linux：全电脑搜索的后台服务（设置 › 搜索 › 实时更新）也支持 Linux 了：开机后就整盘跟踪每个本地磁盘（包括 btrfs 子卷），Arke 关闭时的更改在打开时立刻就能搜到，无需重新扫描磁盘；每位用户只会得知自己能打开的文件夹里的更改。NixOS 则由 Arke flake 的模块开启（programs.arke.searchService）
