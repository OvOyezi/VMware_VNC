# VMware VNC

VMware VNC 让 AI 助手通过 VNC 查看和操作 VMware 虚拟机桌面。它可以按原始分辨率截图、操作键鼠，并在画面变化后核对结果。支持 MCP 和命令行，基础操作只需虚拟机开放 VNC 连接。

**[下载 Windows x64 便携版](https://github.com/OvOyezi/VMware_VNC/releases/download/v1.0.0/vmware-vnc-1.0.0-windows-x86_64.zip)** · [版本与校验文件](https://github.com/OvOyezi/VMware_VNC/releases)

- **看清桌面**　截取全屏或指定区域，逐像素比较两帧，等待弹窗出现或画面稳定。
- **核对后点击**　点击前再比对目标区域。按钮或列表内容发生变化时，返回差异供助手重新判断。
- **操作多台虚拟机**　每个桌面独立保存连接、截图和输入状态。支持组合键、拖动、滚动，以及通过剪贴板输入中文等 Unicode 文本。

解压即可运行。接入 AI 助手时，将 MCP 启动命令设为 `vmware-vnc.exe mcp`。在终端运行 `vmware-vnc.exe --help` 可查看命令。

[接入与配置](references/setup.md) · [桌面操作指南](SKILL.md) · [兼容性](docs/COMPATIBILITY.md) · [Apache 2.0 许可证](LICENSE)
