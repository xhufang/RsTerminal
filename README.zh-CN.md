# RsTerminal

[English](README.md) | [简体中文](README.zh-CN.md)

RsTerminal 是一款用 Rust 开发的 Windows 桌面终端。你可以在同一个窗口里并排查看多个 SSH 会话，通过 SFTP 传输和编辑远程文件，也可以打开本地 PowerShell 和命令提示符。

[下载 Windows 安装包（x64 / ARM64）](https://github.com/xhufang/RsTerminal/releases)

![RsTerminal 分屏工作区，左侧跟踪 API 日志，右侧检查 Web 服务，底部显示 Web 服务器的文件](design/RsTerminal-Workspace.png)

*左侧的 Demo API 持续输出日志。选中右侧的 Demo Web 后，底部文件面板随之切换到该会话的 `/srv/demo/web` 目录。本文截图中的主机、命令和文件内容均为演示数据。*

## 连接与分屏

点击 **New connection**，填写主机、端口和用户名，选择密码或私钥认证。保存后，RsTerminal 会自动打开会话。首次连接时请核对主机指纹，之后 RsTerminal 会检测指纹变化。勾选 **Remember credentials** 可将密码或私钥口令保存到 Windows 凭据管理器。

| 操作 | 使用方法 |
| --- | --- |
| 查找主机 | 在侧边栏按名称或 IP 搜索，按连接状态筛选。常用主机可以按多级分组管理。 |
| 并排查看两个会话 | 打开两个标签页，右键点击其中一个，选择 **Move to new group right**。要上下分屏，选择 **Move to new group below**。 |
| 调整布局 | 跨组拖动标签页，拖动分隔栏调整大小。在 **Group** 菜单中可以最大化、均分或合并分组。 |
| 在同一台主机上另开终端 | 右键点击标签页，选择 **Duplicate session**。两个终端可以各自运行命令。 |
| 打开本地终端 | 展开 **local**，选择 PowerShell 或命令提示符。需要管理员权限时，选择 `admin:powershell` 或 `admin:cmd` 并确认 UAC 提示。 |

标签页支持固定、重命名和批量关闭。关闭前，如果有命令可能仍在运行、传输尚未完成或文件尚未保存，RsTerminal 会提示确认。

## 终端与搜索

- 支持 ANSI 颜色，内置 JetBrains Mono 字体，提供浅色和深色主题。再次启动时会恢复窗口位置、大小和最大化状态。
- 高亮显示 Shell 提示符、路径、`ls -l` 列表，以及日志中的时间戳、级别、HTTP 状态码、耗时和 IP 地址。
- 每个会话保留最近 20,000 条逻辑行，左侧显示行号。点击命令旁的箭头可以折叠或展开输出。
- 按 `Ctrl+F` 搜索终端输出，可选择区分大小写。按 `Enter` 跳到下一处，按 `Shift+Enter` 返回上一处。双击当前匹配序号可跳转到指定结果。
- 选中文本后按 `Ctrl+C` 复制。粘贴多行命令时，可在 **Send Text** 中检查内容，选择整块粘贴，或等待每次 Shell 提示符返回后再执行下一行。

## 命令历史与补全

在终端中右键选择 **Command History**，按 SSH 连接或本地 Shell 查看历史。输入关键词搜索命令，也可以按使用频率或最近使用时间排序。

![命令历史窗口，左侧选中 Demo API，右侧按最近使用时间排列命令，底部显示插入目标 Demo Web](design/RsTerminal-Command-History.png)

要在 Demo Web 上复用 Demo API 的健康检查命令，先在 Demo Web 终端打开历史窗口，再从左侧选择 Demo API。确认底部显示 **Insert into Demo Web** 后，点击 `curl` 命令右侧的终端图标。命令只会插入光标处，**不会自动执行**，你可以先修改地址或端口。

- 输入命令时，用 `↑` 和 `↓` 选择补全建议，按 `Enter` 接受选中的建议，按 `Esc` 收起列表。
- 命令历史保存在本地。可以复制命令、批量删除记录，或通过 **Storage location** 更改存储目录。

## SFTP 文件管理

- 文件面板显示当前 SSH 会话的远程目录，可自动跟随终端工作目录，也可手动输入路径。列表按目录优先排列，显示修改时间、类型、大小、权限和所有者。
- 从 Windows 文件资源管理器拖入文件或文件夹即可上传。上传和下载都支持多层目录、进度显示和取消操作。
- 选择 **Run in background** 后，传输会在后台继续，可以切换会话或继续输入命令。点击底部的 **Details** 可查看传输详情。
- 新建目录时可指定八进制权限。右键菜单支持重命名、移动、删除，以及将文件名或路径复制到剪贴板或发送到终端。

## 远程文件编辑

在文件面板中右键点击文本文件（如图中的 `app.toml`），选择 **Open**。编辑器默认以只读模式打开文件，按 `Ctrl+F` 可以查找配置项。

![远程编辑器以只读模式打开 UTF-8 配置文件 app.toml](design/RsTerminal-Remote-Editor.png)

点击 **Read-only** 并确认启用编辑。修改后按 `Ctrl+S`，可在保存前勾选 **Back up original file** 备份原文件。如果检测到远程文件已被改动，编辑器会停止保存并保留你的修改。

编辑器支持最大 **2 MiB** 的 UTF-8 纯文本文件。保存需要 SFTP 服务器支持原子替换。更大的文件可通过 **Download** 下载到本地处理。

## 许可证

项目采用 [Apache License 2.0](LICENSE)。内置的 JetBrains Mono 字体遵循 [SIL Open Font License 1.1](src/assets/JetBrainsMono-OFL.txt)。
