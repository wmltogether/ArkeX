---
default: patch
area: macos
---

macOS development builds snapshot the application before building its archive extension and reject simulated UI test artifacts, preventing context menus from being placed off screen after overlapping test builds.

<!-- zh-TW -->
macOS 開發版會在建置壓縮擴充功能前保存應用程式，並拒絕模擬介面測試的產物，避免同時執行測試建置後將右鍵選單放到螢幕外。

<!-- zh-CN -->
macOS 开发版会在构建压缩扩展前保存应用程序，并拒绝模拟界面测试的产物，避免同时运行测试构建后将右键菜单放到屏幕外。
