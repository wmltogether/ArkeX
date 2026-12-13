---
default: minor
---

Copying to and from Windows network shares is much faster: many small files are copied four at a time (2,000 small files in about 14 s instead of 75), and files that aren't compressed already are sent compressed when Windows supports it, so text, code and disk images go across a slow network in a fraction of the time

<!-- zh-TW -->
複製到網路共用資料夾或從共用複製回來快很多：大量小檔案改成一次 4 個（2,000 個小檔約 14 秒，原本要 75 秒）；Windows 支援時，還沒壓縮過的檔案會壓縮後再傳，文字、程式碼、磁碟映像檔在慢速網路上只要原本的一小部分時間

<!-- zh-CN -->
复制到网络共享文件夹或从共享复制回来快很多：大量小文件改成一次 4 个（2,000 个小文件约 14 秒，原本要 75 秒）；Windows 支持时，还没压缩过的文件会压缩后再传，文本、代码、磁盘映像文件在慢速网络上只要原本的一小部分时间
