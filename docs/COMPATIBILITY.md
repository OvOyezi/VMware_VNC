# 兼容性

| 组件 | 支持范围和使用条件 |
| --- | --- |
| 宿主 | 便携版适用于 Windows x64。MCP 客户端需支持 stdio 和图片结果。CLI 可独立运行。 |
| VMware 桌面 | 支持 VMware Workstation 的 Windows 10、Windows 11 和 Ubuntu GNOME 桌面。基础截图和键鼠操作需要可达的 VNC 端点、有效认证和可用的帧缓冲。 |
| 其他 VNC 服务端 | 实际可用功能取决于 RFB 协商结果。可以通过 `vnc_status` 查看当前连接的能力。 |
| 连接方式 | 支持 TCP、TLS、WebSocket 和加密 WebSocket。TLS 会校验证书，可指定额外信任的 CA。 |
| 可选来宾助手 | 通过 VMware Tools 输入文本时，宿主需要 vmrun 和绑定端点的来宾凭据。Windows 助手使用系统 Unicode 剪贴板。Linux x86_64 助手在 X11 下使用 xclip 或 xsel，在 Wayland 下使用 wl-copy 和 wl-paste。 |

## 画面与输入

坐标采用服务端桌面的原生像素。桌面分辨率变化后，请先获取新尺寸的完整截图再继续操作。截图刷新超时后，`refresh` 会先等待上一次请求的响应。若服务端丢弃了请求，可显式重连，默认的 `auto` 模式也可使用共享短连接取图。

物理按键的效果取决于来宾键盘布局、输入法和应用焦点。Windows 中文输入法可能转换标点，Ubuntu 上的 IBus 可能截获 GTK 的十六进制输入序列。独立重音键的交付取决于服务端。需要原样输入字符时，可使用扩展 Unicode 剪贴板或来宾助手，再从目标应用核对内容。
