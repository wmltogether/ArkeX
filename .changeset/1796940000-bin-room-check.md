---
default: patch
---

Deleting to a Recycle Bin no longer deletes older items for good to make room when the bin isn't really full: Arke could still count items that had left the bin without it seeing (for example, a bin emptied while Arke was closed), and the first delete then spent a minute removing items Windows would have kept. The bin is now checked before any room is made (#1163)

<!-- zh-TW -->
刪除到資源回收筒時，若回收筒其實沒滿，不會再為了騰出空間而永久刪除較舊的項目：Arke 可能還把它沒看到就離開回收筒的項目（例如在 Arke 關著時清空回收筒）算在內，第一次刪除就花了一分鐘刪掉 Windows 本來會留著的項目。現在騰出空間前會先核對回收筒 (#1163)

<!-- zh-CN -->
删除到回收站时，若回收站其实没满，不会再为了腾出空间而永久删除较旧的项目：Arke 可能还把它没看到就离开回收站的项目（例如在 Arke 关着时清空回收站）算在内，第一次删除就花了一分钟删掉 Windows 本来会留着的项目。现在腾出空间前会先核对回收站 (#1163)
