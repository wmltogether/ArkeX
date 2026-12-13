---
default: patch
---

Cancelling a copy, move or delete that hangs on a drive that doesn't answer (a network drive gone quiet, a cloud drive such as RaiDrive) no longer leaves it "Stopping…" for good: Arke cuts short what Windows is waiting on, and if the drive still doesn't let go, the job shows as cancelled after a few seconds, the jobs queued behind it start, and quitting Arke no longer waits for it

<!-- zh-TW -->
複製、移動或刪除卡在沒有回應的磁碟上時（斷線的網路磁碟、RaiDrive 這類雲端磁碟），按取消不再一直停在「正在停止…」：Arke 會中斷 Windows 正在等待的讀寫；磁碟還是不放手的話，幾秒後作業就顯示已取消，排在後面的作業照常開始，退出 Arke 也不會再等它

<!-- zh-CN -->
复制、移动或删除卡在没有响应的磁盘上时（断线的网络磁盘、RaiDrive 这类云盘），按取消不再一直停在“正在停止…”：Arke 会中断 Windows 正在等待的读写；磁盘还是不放手的话，几秒后作业就显示已取消，排在后面的作业照常开始，退出 Arke 也不会再等它
