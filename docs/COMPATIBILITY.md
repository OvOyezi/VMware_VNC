# 兼容性

| 组件 | 支持范围和使用条件 |
| --- | --- |
| 宿主 | 便携版适用于 Windows x64。MCP 客户端需支持 stdio 和图片结果。CLI 可独立运行。 |
| VMware 桌面 | 支持 VMware Workstation 的 Windows 10、Windows 11 和 Ubuntu GNOME 桌面。基础截图和键鼠操作需要可达的 VNC 端点、有效认证和可用的帧缓冲。 |
| 其他 VNC 服务端 | 实际可用功能取决于 RFB 协商结果。可以通过 `vnc_status` 查看当前连接的能力。 |
| 连接方式 | 支持 TCP、TLS、WebSocket 和加密 WebSocket。TLS 会校验证书，可指定额外信任的 CA。 |
| 可选来宾助手 | 通过 VMware Tools 输入文本时，宿主需要 vmrun 和绑定端点的来宾凭据。Windows 助手支持系统 Unicode 剪贴板粘贴（`method=guest`）、`SendInput(KEYEVENTF_UNICODE)` 直接注入（`method=guest-unicode`）及前台窗口 IME 状态查询/切换。Linux x86_64 助手在 X11 下使用 xclip 或 xsel，在 Wayland 下使用 wl-copy 和 wl-paste。 |

## AI 工作台

各工作台使用同一组 25 个 MCP 工具。截图、等待结果和局部对比通过标准 PNG 或 JPEG 图片块交付。支持结构化结果的客户端还可以直接读取 `connection_id`、`frame_id`、原生尺寸和像素值。旧版客户端可以从第一个文本块读取相同的 JSON。

| 客户端 | 画面与调用 |
| --- | --- |
| Google Antigravity | 官方本地运行时可按需发现和调用工具。截图可能以会话文件呈现，支持视觉的 Gemini 路由可接收图片。 |
| DeepSeek Harness | 官方 MCP 客户端可将截图和多张对比图交给附件服务。所选模型需声明图片输入能力。纯文本路由会提示图片不可用。 |
| Claude Code、OpenCode | 两者均可连续调用桌面工具，在下一轮模型请求中携带截图、局部图和工具错误。 |
| Cursor CLI | 可发现全部 25 个工具与参数；视觉操作需使用支持图片输入的模型会话。 |
| VS Code | 可通过 `Get-McpConfig.ps1 -Format VSCode` 生成并导入 stdio 服务定义。 |

宿主可能缩放预览，也可能为模型重新编码附件。定位时使用返回的原生桌面尺寸和裁剪原点，精确取色用 `vnc_inspect` 的 `points`。同一轮收到多张图时，按 `image_kind` 区分原图、细节图和差异图。各工作台的配置入口见[接入指南](../references/setup.md#接入-ai-助手)。

## 画面与输入

坐标采用服务端桌面的原生像素。桌面分辨率变化后，请先获取新尺寸的完整截图再继续操作。截图刷新超时后，`refresh` 会先等待上一次请求的响应。若服务端丢弃了请求，可显式重连，默认的 `auto` 模式也可使用共享短连接取图。

物理按键的效果取决于来宾键盘布局、输入法和应用焦点。Windows 中文输入法会拦截普通按键及 `richedit-hex` 中的十六进制字母 `a–f`，Ubuntu 上的 IBus 可能截获 GTK 的十六进制输入序列。独立重音键的交付取决于服务端。需要原样输入字符时，优先使用扩展 Unicode 剪贴板或来宾助手（Windows 支持剪贴板粘贴与 `SendInput` Unicode 注入，且可查询/切换前台窗口 IME）；无来宾助手的纯 VNC Windows 场景下，可打印 ASCII 可使用 `vnc_type_keys(entry_mode="win-alt")` 绕过输入法（依赖 VNC 服务端上报 `Num Lock` 状态，部分 Chromium/Electron 菜单或 ConPTY 终端可能存在 `Alt` 焦点兼容差异），提交后仍需从目标应用核对内容。
