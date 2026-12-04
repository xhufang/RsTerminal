# RsTerminal

RsTerminal 是一款使用 Rust 开发的桌面终端，面向 Windows 日常运维，在同一个窗口管理 SSH 会话和 SFTP 文件。

![RsTerminal 演示界面，包含连接树、SSH 终端和远端文件列表](design/RsTerminal-Demo.png)

图中使用演示数据。

## 主要功能

- SSH 支持密码和私钥认证、主机指纹校验、连接分组和多标签会话。
- 终端支持 ANSI 颜色、日志高亮、鼠标选中复制和多行粘贴确认，每个会话可回滚最近 20,000 条逻辑行。
- SFTP 支持浏览目录、上传下载、重命名、移动和删除文件。
- 支持 Windows 本地 PowerShell 和命令提示符。

## 快速开始

安装 Rust 稳定版的 Windows MSVC 工具链和 Visual Studio C++ Build Tools。 [Rust 安装指南](https://rust-lang.org/install)

在项目目录启动应用。

```powershell
cargo run
```

点击 **New connection**，填写主机、端口和用户名，选择密码或私钥认证。首次连接时核对服务器指纹。

## 许可证

项目采用 [Apache License 2.0](LICENSE)。内置的 JetBrains Mono 字体遵循 [SIL Open Font License 1.1](src/assets/JetBrainsMono-OFL.txt)。
