# 接入与配置

下载并解压 Windows x64 便携包，保留 `helpers` 和 `scripts` 目录。在解压目录打开 PowerShell，运行以下命令可检查程序并获取第一张截图。请替换实际的 VNC 地址和端口；需要口令时加上 `--ask-password`。

```powershell
.\vmware-vnc.exe doctor
.\vmware-vnc.exe screenshot --host 127.0.0.1 --port 5900 --output desktop.png
```

## 接入 AI 助手

在工作台中添加本地 MCP 服务，命令选解压后的 `vmware-vnc.exe` 的绝对路径，参数填一个独立的 `mcp`。命令和参数分开填写，路径可以包含空格。服务名可以用 `vmware_vnc`。观察桌面需要当前模型支持图片输入。

| 工作台 | 如何接入 |
| --- | --- |
| Antigravity、Claude Code、Cursor | 在支持 `mcpServers` 的配置入口使用 `Get-McpConfig.ps1`（默认 `-Format McpServersJson`）的输出。 |
| DeepSeek Harness | 使用官方 `@deepseek-ai/dsh-mcp-client`，将 `serverName` 设为 `vmware_vnc`，`transport` 设为 `stdio`，填写上述 `command` 和 `args`。视觉会话还需要工作台的附件服务和声明支持图片输入的模型。 |
| VS Code | 使用 `Get-McpConfig.ps1 -Format VSCode` 生成 `servers` 配置。 |
| OpenCode | 使用 `Get-McpConfig.ps1 -Format OpenCode` 生成 `mcp` 配置。 |
| Codex | 使用 `Get-McpConfig.ps1 -Format CodexToml` 生成 TOML 配置。 |

配置脚本位于 `scripts` 目录，兼容 Windows PowerShell 5.1 与 PowerShell 7，会自动查找根目录、`bin/` 或 `target/release/` 下的可执行文件，且只向终端输出示例。其他 stdio 客户端可用 `-Format StdioJson` 查看通用进程参数。长时间的画面等待应短于工作台为单次工具调用设置的超时。

使用 `vnc_connect` 连接后先调用 `vnc_screenshot`。有些工作台为工具名加上服务前缀，或在首次调用时才加载工具。截图也可能出现在会话附件中。打开对应图片，以返回的原生尺寸和裁剪原点定位。每个具名桌面使用独立的 `session_id`，后续操作同时传入当次连接返回的 `connection_id`。CLI 的每次调用各自建立连接。

## 环境变量

| 环境变量 | 默认值及含义 |
| --- | --- |
| `VNC_HOST`、`VNC_PORT` | 可选的默认主机和端口 |
| `VNC_URL` | 也可指定 `vnc://`、`vnc+tls://`、`ws://` 或 `wss://` 地址 |
| `VNC_TLS_CA_FILE` | 额外信任的 PEM 证书文件，限当前连接器 |
| `VNC_PASSWORD_ENV` | 默认读取 `VNC_PASSWORD` |
| `VNC_TIMEOUT`、`VNC_ACTION_TIMEOUT` | 网络等待默认 15 秒，单次操作默认 20 秒（上限 600 秒）。画面条件等待使用调用指定的采样期限。 |
| `VNC_SCREENSHOT_MODE` | `auto` 先尝试刷新，必要时使用共享短连接。另有 `refresh` 和 `fresh` |
| `VNC_ENCODING` | `auto` 协商无损编码。可指定 `raw`、`hextile`、`tight`、`zrle` |
| `VNC_MAX_SESSIONS`、`VNC_MAX_PENDING` | 4 个桌面（上限 64），每个会话 16 个未完成调用（上限 256） |
| `VNC_IDLE_TIMEOUT` | 空闲 300 秒回收，0 关闭自动回收 |
| `VNC_PROFILES_FILE` | 可选 TOML 路径。空字符串关闭发现。Windows 默认查找 `%LOCALAPPDATA%\vmware-vnc\profiles.toml` |
| `VNC_VMRUN_PATH` | 官方 vmrun 可执行文件的可选路径，仅来宾通道使用 |

## 可选来宾文本输入

如果 VNC 服务端支持扩展 Unicode 剪贴板，`method=clipboard` 可在相应会话内提交文本。普通 RFB 剪贴板能传输 Latin-1。只想设置剪贴板内容时使用 `clipboard-set`。需要走 VMware Tools 的场景可以绑定来宾配置。将 VMX 路径换成实际文件，来宾临时目录应位于来宾内部。

```toml
version = 1

[profiles.desktop]
host = "127.0.0.1"
port = 5900
vmx = "machines/desktop.vmx"
guest_os = "windows"
guest_temp_dir = 'C:\Windows\Temp'
username_env = "DESKTOP_GUEST_USER"
password_env = "DESKTOP_GUEST_PASSWORD"
```

在 Windows 宿主上也可用 `windows_credential_target` 指定已有的凭据管理器条目，取代用户名和密码环境变量。VMX 加密口令可单独指定 `vm_password_env`。配置公开列表只显示绑定端点、系统和凭据类型。若 `profiles.toml` 中存在唯一匹配目标 `host` 与 `port` 且 `.vmx` 存在的条目，未显式传入 `profile` 时也会自动绑定。Linux x86_64 来宾可选择 `clipboard_backend = "x11"` 或 `"wayland"`，并按会话设置 `display`、`xauthority` 或 `wayland_display`；来宾需要相应的剪贴板工具。Windows 来宾助手支持 Unicode 剪贴板粘贴（`--method guest`，可选 `--focus X Y`）、`SendInput` 直接注入 Unicode（`--method guest-unicode`，不占用剪贴板，遇到提权窗口被 UIPI 拦截时改用 `guest`）及前台窗口 IME 状态查询/切换（`status --keyboard-field ime_mode` / `type-keys --ime-mode`）。纯 VNC 连接 Windows 需绕过中文输入法输入 ASCII 时，可使用 `type-keys --entry-mode win-alt`。来宾助手按版本指纹部署至来宾临时目录，同版本后续调用直接复用。

## CLI 示例

```powershell
.\vmware-vnc.exe inspect --host 127.0.0.1 --port 5900 --point 120 80 --output-dir evidence
.\vmware-vnc.exe type-keys "123" --host 127.0.0.1 --port 5900
.\vmware-vnc.exe text --profile desktop --text-file message.txt --focus 320 180
.\vmware-vnc.exe wait-for --host 127.0.0.1 --port 5900 --condition matches --reference-file expected.png --output observed.png
```

CLI 在画面条件超时时返回退出码 3，同时输出最后一次有效采样。网络或操作错误返回非零退出码。具名 MCP 会话可连续持有按键，CLI 的一次性连接会在命令结束时清理。

要在决策前后核对同一控件，可保存一个包含目标点的原始 PNG，再用相同桌面坐标调用条件点击。下例比较整块 140 × 54 区域，完全匹配时在 (730, 425) 发送一次点击。

```powershell
.\vmware-vnc.exe screenshot --host 127.0.0.1 --port 5900 --region 700 400 140 54 --output button.png
.\vmware-vnc.exe click-if-matches 730 425 --host 127.0.0.1 --port 5900 --reference-file button.png --region 700 400 140 54
```

返回的 `click_sent` 表示是否发送点击。默认先比对目标区域，匹配后立即发送点击（避免正常按钮悬停高亮导致误拒）；如需移入指针后再二次比对，可显式加上 `--verify-after-move`（或通过 `--pixel-threshold` 设置像素容差）。区域变化时退出码为 3，网络、坐标或参考图错误时返回常规错误。使用 CLI 时，由调用方保证文件来自同一桌面和同一区域。MCP 的参考标识则与当前连接绑定。画面在最后采样与来宾处理鼠标事件之间仍可能变化。

输出文件的 `saved_sha256` 是编码后文件内容的 SHA-256。使用 `inspect --unique --output-dir <目录>` 可以为每次采样独立发布整组图像，适合并发调用和保留多帧。复用固定目录时，以本次响应的 `saved` 清单选择图像。
