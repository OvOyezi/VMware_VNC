# 参与开发

本项目使用 Rust，宿主程序与可选的来宾助手位于同一个 Cargo 工作区。[实现结构](docs/DESIGN.md) 介绍了协议、会话与输入模块的职责。

## 构建与检查

```sh
cargo build --release --workspace --locked
cargo fmt --all -- --check
cargo test --workspace --locked
```

Windows 上也可使用 PowerShell 7 运行 `./scripts/Test.ps1`。修改对外行为时，请覆盖正常请求和对应的失败路径。

## 打包

Windows x64 便携包包括宿主程序、Windows 与 Linux x86_64 来宾助手、配置脚本、使用文档和依赖许可。Linux 助手使用 `cargo build --release --locked -p vmware-vnc-guest --target x86_64-unknown-linux-musl` 构建，交叉编译需要目标标准库和链接器。

使用 `scripts/Package.ps1`，通过 `-App`、`-WindowsHelper`、`-LinuxHelper` 指定三个二进制，通过 `-WindowsTarget` 指定实际使用的 Windows Rust 目标。将对应工具链的 Rust 许可证、标准库版权表（`Rust-COPYRIGHT-library.html`）以及所链接的 C 库和编译器运行时许可放在 `-RuntimeLicenses` 指向的目录。脚本收集锁定依赖的许可并生成 ZIP 和 SHA-256 校验文件。
