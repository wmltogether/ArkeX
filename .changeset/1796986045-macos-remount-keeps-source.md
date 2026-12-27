---
default: patch
area: macos
---

On macOS, staged file transfers verify the destination before publishing a copy; Cross-volume moves verify the published copy again before removing the source; If the destination has changed at either check, the operation stops and reports the failure.

<!-- zh-TW -->
在 macOS 上，分段檔案傳輸會在發佈副本前驗證目的地；跨卷移動會在移除來源前再次驗證已發佈的副本；若任一次檢查發現目的地已變更，操作會停止並回報失敗。

<!-- zh-CN -->
在 macOS 上，分段文件传输会在发布副本前验证目标；跨卷移动会在移除源文件前再次验证已发布的副本；若任一次检查发现目标已更改，操作会停止并报告失败。
