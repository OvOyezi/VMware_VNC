# 更新记录

## 1.0.4

- 根治 Windows 中文输入法环境下英文键入变成中文乱码的问题：重构 RFB 组合键与键入时序，为修饰键建立/释放及连续击键补足稳定间隔，并在 `direct` 模式合并连续上档字符的 `Shift_L` 持有以消除反复抖动。
- `vnc_type_keys`（CLI `type-keys`）新增纯 RFB 协议下的 `entry_mode=win-alt`（`Alt + Numpad`）Windows ASCII 输入法绕过模式，结合 VMware `LED_VM` 主动探针确认并自动开关/恢复 `Num Lock`。
- 升级 Windows 来宾助手：改为 GUI 子系统避免 `vmrun -interactive` 弹出控制台抢占焦点，新增 `SendInput(KEYEVENTF_UNICODE)` 直接注入通道（`vnc_text` 的 `method=guest-unicode`）及前台窗口 IME 状态查询与切换（`vnc_inspect` 的 `ime_mode`/`character_width` 与 `vnc_type_keys` 的 `ime_mode`）；`profiles.toml` 中存在唯一匹配 `(host, port)` 的条目时连接自动绑定。
- 精简 MCP 工具集为 25 个（移除冗余的 `vnc_type` 别名，统一使用 `vnc_text` 与 `vnc_type_keys`），并优化配置脚本对 Windows PowerShell 5.1 与 PowerShell 7 的兼容性。

## 1.0.3

- 显著提升高分辨率桌面的截图、区域对比与细节放大速度，多图检查与像素差异计算改为并行执行，同时保持无损 PNG 输出与原有返回格式。
- 全面优化 Raw、Hextile、ZRLE 和 Tight 编码的帧接收与解码流水线，减少整帧内存拷贝与临时分配；在支持 Fence 扩展的 VNC 服务端上自动启用增量同步，减少静止或局部变化画面的重复传输。
- 单次命令行截图、视觉检查及变化等待直接复用建连时已取得的首帧，避免重复抓屏，缩短脚本端到端响应时间。
- 图像编码与比对工作从网络收发线程分离，高负载视觉操作不会阻塞同一进程内其他桌面会话的响应；Windows 发布包体积进一步精简。

## 1.0.2

- 截图区域和像素点的参数直接列出坐标和尺寸，使用简化参数格式的 AI 工作台也能读取完整工具定义。
- 支持结构化结果的 MCP 客户端可直接取得连接标识、截图尺寸和像素值。图片附件和文本结果继续随调用返回。
- 接入指南增加 Antigravity、DeepSeek Harness、Claude Code、Cursor、VS Code 和 OpenCode 的本地 stdio 接入方式。

## 1.0.1

- 重复截取静止区域时复用已有像素，减少整帧内存复制。每次截图仍对应一次新的画面更新。
- 慢速连接上的剪贴板回传和桌面尺寸更新可以与画面接收并行。延迟交付的剪贴板文本在写出后才标记为已发送。
- WebSocket 连接直接传输 RFB 数据。关闭连接时一并回收读写资源，自定义 CA 文件改为异步加载。
- 缩短 VNC 和来宾凭据在内存中的保留时间，连接结束时清理待处理的请求，减少单个会话异常对其他会话的影响。

## 1.0.0

- 提供 Windows x64 便携版，同一个程序支持 MCP 服务和命令行。
- 支持具名桌面会话、全屏与区域截图、像素取样、参考图比较，以及等待画面改变或稳定。
- 支持按参考图点击。发送点击前会再次检查目标区域，发现变化时返回比对结果。
- 支持键鼠、组合键、物理键入和剪贴板文本输入。便携包附带可选的 Windows 和 Linux x86_64 来宾剪贴板助手。
