# RsTerminal

[English](README.md) | [简体中文](README.zh-CN.md)

RsTerminal is a desktop terminal built with Rust that brings SSH sessions and SFTP file management together in a single window, alongside local PowerShell and Command Prompt tabs. It currently supports Windows desktop only.

![RsTerminal interface with the connection tree, an SSH terminal, and the remote file browser](design/RsTerminal-Demo.png)

The screenshot shows demo data.

## Features

### Connections

- Organize hosts in nested groups, with a sidebar that searches by name or IP and filters by connected or disconnected state.
- Authenticate with a password or a private key. Optionally store passwords in Windows Credential Manager instead of plain config files.
- Verify the server's host key on first connection and detect key changes afterwards.
- Open several tabs in one window, each with its own terminal and file browser. Tabs can be duplicated, closed, or closed in bulk from the tab context menu.

### Terminal

- Full ANSI color support with a built-in JetBrains Mono font and light or dark themes.
- Syntax highlighting for shell prompts, paths, `ls -l` listings, and common log output such as timestamps, log levels, HTTP status codes, durations, and IP addresses.
- Long command output can be collapsed per command, and logical line numbers run down the left side of the grid.
- Mouse selection and copy, plus a multi-line paste confirmation that lets you paste as a block or run the lines one by one, waiting for each shell prompt.
- Each session keeps up to 20,000 logical lines of scrollback.

### Files

- Browse remote directories over SFTP with name, modified time, type, size, permissions, and owner columns. Directories are listed first.
- Upload and download files and folders, including nested directory trees, with progress and the ability to cancel.
- Create folders (with octal permissions), rename, move, and delete items. Right-click to copy a name or path, either to the clipboard or straight into the terminal.
- Drag and drop files from Explorer into the file browser to upload them.
- The file browser can follow the terminal's current directory automatically.

### Local shells

- Open local PowerShell and Command Prompt tabs next to SSH sessions.
- Launch elevated (administrator) PowerShell and Command Prompt tabs through a UAC prompt without running the whole application as administrator.

## License

This project is licensed under the [Apache License 2.0](LICENSE). The bundled JetBrains Mono font is licensed under the [SIL Open Font License 1.1](src/assets/JetBrainsMono-OFL.txt).
