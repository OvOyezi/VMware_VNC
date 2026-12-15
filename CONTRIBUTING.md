# 参与开发

本项目使用 Rust，宿主程序与可选的来宾助手位于同一个 Cargo 工作区。

## 实现结构

`src/mcp.rs` 接收外部 MCP 请求，经强类型 `api` 解析后交给多会话 `service`；`src/cli.rs` 对单次命令行任务直接操作单会话 `session::Desktop`。`config` 负责环境变量与来宾配置解析，`auth` 负责 RFB 认证密钥转换。MCP 使用单个进程承载多个桌面，会话注册表限制容量，连接标识防止重连后的旧调用继续输入；图像等待在两次采样之间释放桌面锁。

`transport` 负责原生、TLS 和 WebSocket 字节流；`rfb` 协商认证、像素布局和无损编码，经独立异步 writer 协程和帧缓冲收发完整更新；`pixel`、`codec`、`frame` 负责颜色转换、矩形解码和有效像素覆盖；`picture` 为屏幕区域、参考图和图像差异建立可核验的返回值。

`session` 持有单台桌面的连接、快照、参考图及键盘/IME 状态查询；`input` 在发送前检查坐标、键盘组合和时间预算；`clipboard` 管理每条连接的剪贴板所有权及请求；`guest` 通过端点绑定的配置调用 `vmrun` 并按版本指纹缓存部署 `guest/` 中的独立助手。基础截图及输入可以单独使用。

## 构建与检查

```sh
cargo build --release --workspace --locked
cargo fmt --all -- --check
cargo test --workspace --locked
```

Windows 上也可直接运行 `./scripts/Test.ps1`（自动清理 `VNC_*` 环境变量并复用标准 Cargo 缓存）。修改对外行为时，请覆盖正常请求和对应的失败路径。

## 打包

Windows x64 便携包包括宿主程序、Windows 与 Linux x86_64 来宾助手、配置脚本、使用文档和依赖许可。Linux 助手使用 `cargo build --release --locked -p vmware-vnc-guest --target x86_64-unknown-linux-musl` 构建，交叉编译需要目标标准库和链接器。

使用 `scripts/Package.ps1`，通过 `-App`、`-WindowsHelper`、`-LinuxHelper` 指定三个二进制，`-WindowsTarget` 默认为 `x86_64-pc-windows-msvc`（若使用其他 Windows Rust 目标请显式指定）。将对应工具链的 Rust 许可证、标准库版权表（`Rust-COPYRIGHT-library.html`）以及所链接的运行时许可放在 `-RuntimeLicenses` 指向的目录，脚本会将锁定依赖的许可一并打入 ZIP。
