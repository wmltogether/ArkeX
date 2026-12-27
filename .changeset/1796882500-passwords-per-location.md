---
default: patch
area: network
---

Remembered passwords for SFTP and WebDAV locations are saved for the location's scheme, user name, server and port, not the server alone; One saved before is kept for the only saved location on its server; otherwise it is asked for once more

<!-- zh-TW -->
SFTP 與 WebDAV 位置記住的密碼，改成依通訊協定、使用者名稱、伺服器和連接埠分別儲存，不再只看伺服器；之前存的密碼，如果那台伺服器只有一個已儲存的位置就沿用，否則會再詢問一次

<!-- zh-CN -->
SFTP 与 WebDAV 位置记住的密码，改为按协议、用户名、服务器和端口分别保存，不再只看服务器；之前保存的密码，如果那台服务器只有一个已保存的位置就沿用，否则会再询问一次
