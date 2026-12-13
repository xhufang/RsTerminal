# RsTerminal

[English](README.md) | [简体中文](README.zh-CN.md)

RsTerminal is a Windows desktop terminal built with Rust. Run SSH sessions side by side, transfer and edit remote files over SFTP, and open local PowerShell and Command Prompt tabs in the same window.

[Download for Windows (x64 / ARM64)](https://github.com/xhufang/RsTerminal/releases)

![RsTerminal with API logs on the left, a web server health check on the right, and the web server's files below](design/RsTerminal-Workspace.png)

*Demo API keeps streaming logs on the left. Selecting Demo Web on the right switches the file panel to that session's `/srv/demo/web` directory. The screenshots use sample hosts, commands, and file contents.*

## Connections and split panes

Select **New connection**, enter the host, port, and username, and choose password or private key authentication. Saving the connection opens a session. Verify the host key fingerprint the first time you connect. RsTerminal checks for changes on subsequent connections. Select **Remember credentials** to store the password or key passphrase in Windows Credential Manager.

| Task | How to do it |
| --- | --- |
| Find a host | Search the sidebar by name or IP, filter by connection status, or organize hosts in nested groups. |
| View two sessions side by side | Open two tabs, right-click one, and choose **Move to new group right**. To stack them vertically, choose **Move to new group below**. |
| Adjust the layout | Drag tabs between groups or drag a divider to resize them. Use the **Group** menu to maximize, balance, or merge groups. |
| Open another shell on the same host | Right-click a tab and select **Duplicate session**. Each shell can run its own commands. |
| Open a local shell | Expand **local** and select PowerShell or Command Prompt. To run as administrator, choose `admin:powershell` or `admin:cmd` and accept the UAC prompt. |

You can pin and rename tabs or close several at once. RsTerminal asks for confirmation before closing if a command may still be running, a transfer is in progress, or a file has unsaved changes.

## Terminal and search

- Use ANSI colors, the bundled JetBrains Mono font, and light or dark themes. RsTerminal remembers the window position, size, and maximized state across launches.
- Highlight shell prompts, paths, `ls -l` listings, and log fields such as timestamps, log levels, HTTP status codes, durations, and IP addresses.
- Each session keeps up to 20,000 logical lines of scrollback. The left margin shows line numbers and arrows to collapse or expand each command's output.
- Press `Ctrl+F` to search terminal output, with optional case matching. Use `Enter` for the next match and `Shift+Enter` for the previous one. Double-click the current match number to jump to a specific result.
- Select text and press `Ctrl+C` to copy it. When pasting multiple lines, review them in **Send Text** and paste as a block or run one line at a time, waiting for each shell prompt.

## Command history and completion

Right-click in the terminal and choose **Command History** to browse commands by SSH connection or local shell. Search by keyword and sort by frequency or recency.

![Command History showing recent commands from Demo API with Demo Web as the insertion target](design/RsTerminal-Command-History.png)

To reuse the Demo API health check on Demo Web, open the history window from the Demo Web terminal and select Demo API on the left. Check that the footer says **Insert into Demo Web**, then click the terminal icon next to the `curl` command. RsTerminal inserts it at the cursor **without running it**, so you can change the host or port first.

- As you type, use `↑` and `↓` to select a suggestion, `Enter` to accept it, or `Esc` to dismiss the list.
- Command history stays on your computer. Copy commands, delete multiple entries, or use **Storage location** to change the history folder.

## SFTP file management

- The file panel shows the active SSH session's remote directory. Follow the shell's working directory or enter a path manually. Directories appear first, with columns for modification time, type, size, permissions, and owner.
- Drag files or folders from Windows File Explorer to upload them. Uploads and downloads support nested directories, progress reporting, and cancellation.
- Choose **Run in background** to keep working in the terminal or switch sessions during a transfer. Select **Details** at the bottom of the window to check progress.
- Set octal permissions when creating a directory. Right-click an item to rename, move, or delete it, copy its name or path to the clipboard, or send it to the terminal.

## Remote file editing

Right-click a text file such as `app.toml` in the file panel and choose **Open**. Files open in read-only mode. Press `Ctrl+F` to find a setting.

![Remote editor showing the UTF-8 file app.toml in read-only mode](design/RsTerminal-Remote-Editor.png)

Click **Read-only** and confirm to enable editing. Press `Ctrl+S` to save and optionally select **Back up original file**. If the editor detects that the remote file has changed, it stops the save and keeps your edits.

The editor supports UTF-8 text files up to **2 MiB**. Saving requires an SFTP server that supports atomic file replacement. Use **Download** to work on larger files locally.

## License

This project is licensed under the [Apache License 2.0](LICENSE). The bundled JetBrains Mono font is licensed under the [SIL Open Font License 1.1](src/assets/JetBrainsMono-OFL.txt).
