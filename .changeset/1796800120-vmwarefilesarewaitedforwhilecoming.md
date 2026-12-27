---
default: patch
area: files
issues: [678]
---

Pasting files copied outside a virtual machine waits as long as they are still coming, also when the virtual machine writes them under another name first

<!-- zh-TW -->
在虛擬機器裡貼上從外面複製的檔案時，只要檔案還在傳就會繼續等，虛擬機器先用別的名稱寫入也一樣

<!-- zh-CN -->
在虚拟机里粘贴从外面复制的文件时，只要文件还在传输就会继续等待，虚拟机先用其他名称写入也一样
