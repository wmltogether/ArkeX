---
default: patch
area: files
issues: [1032]
---

Deleting a big folder such as `node_modules` for good no longer keeps the drive so busy that other programs stall: ArkeX deletes on fewer threads at once when more of them would only queue up on the drive, on all of them where the drive keeps up, and lets other programs' disk work go first

<!-- zh-TW -->
永久刪除 `node_modules` 這類大資料夾時，不會再讓磁碟忙到其他程式卡住：多開執行緒只會在磁碟前排隊時，ArkeX 會同時用較少的執行緒刪除，磁碟跟得上時照樣全部用上，並讓其他程式的磁碟讀寫優先

<!-- zh-CN -->
永久删除 `node_modules` 这类大文件夹时，不会再让磁盘忙到其他程序卡住：多开线程只会在磁盘前排队时，ArkeX 会同时用较少的线程删除，磁盘跟得上时照样全部用上，并让其他程序的磁盘读写优先
