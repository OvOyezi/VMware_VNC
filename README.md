<h1 align="center">
  <picture>
    <source media="(max-width: 600px)" srcset="docs/media/cover-compact.png">
    <img src="docs/media/cover.png" alt="VMware VNC · 让 AI 助手操作虚拟机桌面" width="1440">
  </picture>
</h1>

<p align="center">
  <a href="https://github.com/OvOyezi/VMware_VNC/releases/download/v1.0.1/vmware-vnc-1.0.1-windows-x86_64.zip"><img src="docs/media/windows-download.png" alt="下载 Windows x64 便携版" width="245" height="46"></a>
</p>

<p align="center">
  <a href="https://github.com/OvOyezi/VMware_VNC/releases/tag/v1.0.1">v1.0.1 发行说明与校验文件</a> ·
  <a href="references/setup.md">接入指南</a> ·
  <a href="docs/COMPATIBILITY.md">支持范围</a>
</p>

VMware VNC 把 VMware 虚拟机的桌面接入 AI 助手。助手可以读取原始分辨率的截图，操作键盘和鼠标，再从下一帧确认窗口里的变化。Windows x64 便携版解压即可运行，基础截图和键鼠操作通过虚拟机的 VNC 连接完成。

## 点击之前，先核对画面

> 把虚拟机里的色卡从群青切换到珊瑚，告诉我新颜色的色号。

色卡示例运行在 Windows 10 虚拟机里。助手记住“珊瑚”按钮所在的区域，点击前再比对一次。如果弹窗遮住了按钮，条件点击会返回画面差异。选中珊瑚后，从新色块中读到的像素值是 `#F58268`，对应 `RGB(245, 130, 104)`。

<details>
<summary>查看虚拟机里点击前后的原始截图</summary>

<p>
  <img src="docs/media/swatch-blue.png" alt="点击前，色卡选中群青，色号为 #345BE7" width="320">
  <img src="docs/media/swatch-coral.png" alt="点击后，色卡选中珊瑚，色号为 #F58268" width="320">
</p>

</details>

## 接入你的工作流

**用 AI 助手操作桌面。** 在支持 MCP stdio 和图片结果的客户端中，用 `vmware-vnc.exe mcp` 启动服务。助手可以等待对话框出现或画面稳定，再继续输入。连接多台虚拟机时，每台桌面单独保存连接、参考图和按键状态。需要填写中文或多行文本时，可使用支持 Unicode 的剪贴板。

**在脚本中使用。** 同一个程序也提供命令行入口。把下面的地址和端口换成虚拟机的 VNC 端点，即可将桌面保存为 PNG。

```powershell
.\vmware-vnc.exe screenshot --host 127.0.0.1 --port 5900 --output desktop.png
```

[桌面操作指南](SKILL.md) · [可选来宾助手](references/setup.md#可选来宾文本输入) · [更新记录](CHANGELOG.md) · [Apache 2.0 许可证](LICENSE)
