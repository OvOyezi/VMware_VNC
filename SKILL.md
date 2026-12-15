---
name: vmware-vnc
description: Connect to VNC desktops, inspect native screenshots, operate keys and pointer, and verify the visible result through MCP.
---

# 虚拟机桌面操作

为每台桌面创建具名会话。调用 `vnc_connect(session_id=...)` 后保存返回的 `connection_id`，后续所有会话操作均需传入 `session_id` 和 `connection_id`（`vnc_status` 仅需 `session_id`）。先截图确认实际桌面、分辨率和目标控件，再按当前图像给出的坐标操作。若图像是裁剪区域，点击坐标要加上 `origin_x` 和 `origin_y`。操作后的截图、像素结果或应用读回值决定任务是否完成。

工作台可能以内联图片、图片附件或会话文件交付截图。先打开实际图像。精确取色可用 `vnc_inspect` 查询本帧的原始像素。当前模型无法查看图片时，暂停依赖画面定位的输入。

- `vnc_screenshot(remember=true)` 获得图像、`frame_id` 和 `reference_id`。用 `vnc_inspect(frame_id=...)` 可对刚才那一帧取色，无需刷新目标。另一次采样会更新当前帧。参考图保留到下一次记忆、桌面尺寸变化或连接终止。
- 弹窗、列表行或确认按钮可能在决策期间移动。用 `vnc_click_if_matches(x, y, reference_id, region)` 重新采样包含目标点的区域，匹配时立即发送一次点击（可选 `pixel_threshold` 容差，或在无悬停高亮区域传 `verify_after_move=true` 启用移入后二次比对）。若 `click_sent=false`，可直接用返回的 `frame_id` 查看本次比对画面，再决定下一步。点击后仍需观察应用结果。
- `vnc_inspect` 的原图、局部放大图和差异图有各自的坐标映射。精确颜色使用 PNG 和返回的 RGB8。差异增强图的颜色仅表示差异。比较时采用同一桌面的相交范围。
- `vnc_wait_for` 可检查 `changed`、`matches` 或 `stable`。前两种需要参考标识，稳定性检查自行采样。检查 `matched`、`timed_out` 和样本数。画面稳定仍需要结合目标控件判断。
- 需要文本内容时优先 `vnc_text`。状态中的 `literal_text_transport`、`guest_unicode`、`guest_ime` 描述可用通道。若 `profiles.toml` 中存在唯一匹配 `(host, port)` 的配置，连接会自动绑定。Windows 来宾助手支持 `method=guest`（系统剪贴板粘贴，可选提供 `focus_x`/`focus_y` 先点击聚焦，可跨 UAC 提权窗口）和 `method=guest-unicode`（`SendInput` 直接注入 Unicode，不覆盖剪贴板、绕过输入法，未传 `focus_x`/`focus_y` 时 `auto` 会优先选用）。检查 `clipboard_verified`、`unicode_verified`、`clipboard_data_sent`、`paste_sent`、`unicode_sent`。
- 需要模拟实际按键时使用 `vnc_type_keys` 或 `vnc_keypress`。先确认键盘布局、输入法和锁定状态。纯 VNC 连接 Windows 且无法使用 `vnc_text` 时，对可打印 ASCII、制表符和换行可使用 `entry_mode=win-alt`（通过 `Alt + 小键盘十进制码` 绕过中文输入法，依赖服务端上报的 `Num Lock` 状态）。已绑定 Windows 来宾配置时，`vnc_status(session_id=..., keyboard_fields=["ime_mode","character_width"])` 可直接查询前台窗口 IME 状态与键盘指示灯，`vnc_type_keys(ime_mode="alphanumeric")` 可在键入前切到英文模式并校验结果。需逐字保留标点、中文或重音时用 `vnc_text` 并核对目标应用。
- 配对释放已按下的按键和鼠标键。超时、取消、掉线或分辨率变化后先检查状态和新截图，再决定下一步输入。只关闭本任务创建的会话。

连接参数、来宾配置及 CLI 示例见 [接入说明](references/setup.md)。
