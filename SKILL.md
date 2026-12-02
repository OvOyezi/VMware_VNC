---
name: vmware-vnc
description: Connect to VNC desktops, inspect native screenshots, operate keys and pointer, and verify the visible result through MCP.
---

# 虚拟机桌面操作

为每台桌面创建具名会话。保存 `vnc_connect` 返回的两个标识。先截图，确认实际桌面、分辨率和目标控件，再按当前图像给出的坐标操作。若图像是裁剪区域，点击坐标要加上 `origin_x` 和 `origin_y`。操作后的截图、像素结果或应用读回值决定任务是否完成。

工作台可能以内联图片、图片附件或会话文件交付截图。先打开实际图像。精确取色可用 `vnc_inspect` 查询本帧的原始像素。当前模型无法查看图片时，暂停依赖画面定位的输入。

- `vnc_screenshot(remember=true)` 获得图像、`frame_id` 和 `reference_id`。用 `vnc_inspect(frame_id=...)` 可对刚才那一帧取色，无需刷新目标。另一次采样会更新当前帧。参考图保留到下一次记忆、桌面尺寸变化或连接终止。
- 弹窗、列表行或确认按钮可能在决策期间移动。用 `vnc_click_if_matches(x, y, reference_id, region)` 重新采样包含目标点的区域，只有 RGB 逐像素匹配才发送一次点击。选取能辨认按钮或行内容的区域，并避开无关动画。若 `click_sent=false`，可直接用返回的 `frame_id` 查看本次比对画面，再决定下一步。点击后仍需观察应用结果。
- `vnc_inspect` 的原图、局部放大图和差异图有各自的坐标映射。精确颜色使用 PNG 和返回的 RGB8。差异增强图的颜色仅表示差异。比较时采用同一桌面的相交范围。
- `vnc_wait_for` 可检查 `changed`、`matches` 或 `stable`。前两种需要参考标识，稳定性检查自行采样。检查 `matched`、`timed_out` 和样本数。画面稳定仍需要结合目标控件判断。
- 需要文本内容时优先 `vnc_text`。状态中的 `literal_text_transport` 描述可用通道。使用来宾助手时需提供截图中目标输入框的 `focus_x`、`focus_y`。检查 `clipboard_verified`、`clipboard_data_sent`、`paste_sent` 所描述的具体阶段。
- 需要模拟实际按键时使用 `vnc_type_keys` 或 `vnc_keypress`。先确认键盘布局、输入法和锁定状态。`vnc_inspect(keyboard_fields=[...])` 可返回协议报告的 LED 及供人工或模型辨认的画面。未知字段保留未知。需逐字保留标点、中文或重音时用 `vnc_text` 并核对目标应用。启用拼音的 GTK 控件可能截获 `gtk-hex` 组合键。
- 配对释放已按下的按键和鼠标键。超时、取消、掉线或分辨率变化后先检查状态和新截图，再决定下一步输入。只关闭本任务创建的会话。

连接参数、来宾配置及 CLI 示例见 [接入说明](references/setup.md)。
