---
default: patch
area: macos
---

macOS now responds to kernel memory-pressure notifications by evicting off-screen and minimized-window caches, returning unused heap pages to the system, and isolating Metal atlas image pages (with exact-size dedicated textures above 512 px) and reused path buffers.

<!-- zh-TW -->
macOS 現會回應核心記憶體壓力通知，自動釋放畫面外與已最小化視窗的快取並將閒置堆積頁面歸還系統；Metal 圖集也將圖片與字形頁面分離（超過 512 px 使用精確大小專用紋理）並重複使用路徑緩衝區。

<!-- zh-CN -->
macOS 现会响应内核内存压力通知，自动释放屏幕外和已最小化窗口的缓存并将闲置堆页面归还系统；Metal 图集也将图片与字形页面分离（超过 512 px 使用精确大小专用纹理）并复用路径缓冲区。
