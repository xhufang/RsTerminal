use std::collections::HashSet;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::files::{ConflictChoice, ListingOptions};
use crate::i18n::{tr, tr_format};
use crate::style::{AppearanceSettings, ThemeChoice};

const VERSION: u32 = 1;
const CONNECTIONS: &str = "connections.json";
pub(crate) const COLLAPSED_GROUPS: &str = "collapsed-groups.json";
const CONNECTION_SIDEBAR: &str = "connection-sidebar";
pub(crate) const FILE_PANEL: &str = "file-panel.json";
pub(crate) const SFTP_SETTINGS: &str = "sftp.json";
pub(crate) const SSH_SETTINGS: &str = "ssh.json";
pub(crate) const EDITOR_SETTINGS: &str = "remote-editor.json";
pub(crate) const APPEARANCE: &str = "appearance.json";
pub(crate) const HISTORY_ORDER: &str = "command-history-order.json";
pub(crate) const HISTORY_SETTINGS: &str = "command-history-settings.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub(crate) enum Auth {
    Password,
    PrivateKey { path: PathBuf },
}

impl Auth {
    pub fn needs_secret(&self) -> bool {
        matches!(self, Self::Password)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Connection {
    pub id: Uuid,
    pub group_id: Option<Uuid>,
    pub name: String,
    pub host: String,
    pub port: u16,
    #[serde(rename = "username")]
    pub user: String,
    pub auth: Auth,
    pub credential_id: Option<Uuid>,
    #[serde(default)]
    pub follow_terminal_directory: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tunnels: Vec<Tunnel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalid_tunnels: Vec<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TunnelKind {
    Local,
    Remote,
    Dynamic,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Tunnel {
    pub id: Uuid,
    pub name: String,
    pub kind: TunnelKind,
    pub listen_port: u16,
    pub destination: Option<(String, u16)>,
    #[serde(default)]
    pub auto_start: bool,
}

impl Connection {
    pub fn address(&self) -> String {
        format!("{}@{}", self.user, authority(&self.host, self.port))
    }
}

pub(crate) fn authority(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Group {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub name: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Config {
    version: u32,
    revision: Option<Uuid>,
    pub groups: Vec<Group>,
    pub connections: Vec<Connection>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: VERSION,
            revision: None,
            groups: Vec::new(),
            connections: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Store {
    root: PathBuf,
    revision: Option<Uuid>,
}

impl Store {
    pub fn load() -> Result<(Self, Config), String> {
        let root = config_dir()?;
        let path = root.join(CONNECTIONS);
        let config = read_config(&path).map_err(|error| {
            tr_format!(
                "Could not load {}: {error}",
                "无法加载 {}：{error}",
                path.display()
            )
        })?;
        let revision = config.revision;
        Ok((Self { root, revision }, config))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn save(&mut self, config: Config) -> Result<(), String> {
        self.update_connections(|_| Ok(config))
    }

    #[cfg(windows)]
    pub fn forget_credentials(&mut self, selected: &HashSet<Uuid>) -> Result<(), String> {
        // Check the revision before touching Windows credentials. Keep references
        // on failure so even a partially completed batch can be retried.
        self.update_connections(|mut config| {
            for &id in selected {
                credentials::delete(id)?;
            }
            for connection in &mut config.connections {
                if connection
                    .credential_id
                    .is_some_and(|id| selected.contains(&id))
                {
                    connection.credential_id = None;
                }
            }
            Ok(config)
        })
    }

    fn update_connections(
        &mut self,
        change: impl FnOnce(Config) -> io::Result<Config>,
    ) -> Result<(), String> {
        let path = self.root.join(CONNECTIONS);
        let save = || -> io::Result<Uuid> {
            let _lock = lock(&self.root, "connections.lock")?;
            let current = read_config(&path)?;
            if current.revision != self.revision {
                return Err(io::Error::other(tr(
                    "The connection list changed in another window. Reopen RsTerminal to load it.",
                )));
            }
            let mut config = change(current)?;
            let revision = Uuid::new_v4();
            config.revision = Some(revision);
            let bytes = serde_json::to_vec_pretty(&config)?;
            replace(&path, &bytes)?;
            Ok(revision)
        };
        self.revision = Some(save().map_err(|error| {
            tr_format!(
                "Could not save connections: {error}",
                "无法保存连接：{error}"
            )
        })?);
        Ok(())
    }
}

fn read_config(path: &Path) -> io::Result<Config> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(error) => return Err(error),
    };
    // Decode tunnel entries separately so a bad field in one rule cannot
    // prevent the connection, or the rest of the workspace, from loading.
    let mut document: Value = serde_json::from_slice(&bytes)?;
    let mut rules = Vec::new();
    if let Some(connections) = document
        .get_mut("connections")
        .and_then(Value::as_array_mut)
    {
        for connection in connections {
            rules.push(take_tunnel_entries(connection));
        }
    }
    let mut config: Config = serde_json::from_value(document)?;
    if config.version != VERSION {
        return Err(io::Error::other(tr_format!(
            "Unsupported configuration version {}",
            "不支持配置版本 {}",
            config.version
        )));
    }
    let mut ids = HashSet::new();
    for (connection, (entries, invalid)) in config.connections.iter_mut().zip(rules) {
        // Keep rejected entries separate even if the original owner of a
        // duplicate ID is later deleted. They must never auto-start.
        connection.invalid_tunnels = invalid;
        for entry in entries {
            if entry.is_object()
                && let Ok(rule) = Tunnel::deserialize(&entry)
                && rule.valid()
                && ids.insert(rule.id)
            {
                connection.tunnels.push(rule);
            } else {
                connection.invalid_tunnels.push(entry);
            }
        }
    }
    Ok(config)
}

fn take_tunnel_entries(connection: &mut Value) -> (Vec<Value>, Vec<Value>) {
    let Some(fields) = connection.as_object_mut() else {
        return Default::default();
    };
    let mut invalid = match fields.remove("invalid_tunnels") {
        Some(Value::Array(entries)) => entries,
        Some(other) => vec![other],
        None => Vec::new(),
    };
    let entries = match fields.remove("tunnels") {
        Some(Value::Array(entries)) => entries,
        Some(other) => {
            invalid.push(other);
            Vec::new()
        }
        None => Vec::new(),
    };
    (entries, invalid)
}

pub(crate) fn lock(dir: &Path, name: &str) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(name))?;
    file.lock()?;
    Ok(file)
}

pub(crate) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .expect("configuration file has a parent directory");
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn config_dir() -> Result<PathBuf, String> {
    #[cfg(windows)]
    let dir = env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("RsTerminal"));

    #[cfg(target_os = "macos")]
    let dir = env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library/Application Support/RsTerminal"));

    #[cfg(not(any(windows, target_os = "macos")))]
    let dir = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|dir| dir.join("RsTerminal"));

    dir.filter(|dir| dir.is_absolute())
        .ok_or_else(|| tr("Could not locate the RsTerminal configuration directory").into())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HistoryOrder {
    #[default]
    Frequent,
    Recent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CommandSettings {
    pub record_history: bool,
    pub history_limit: usize,
    // The history manager also edits this preference independently.
    #[serde(skip)]
    pub order: HistoryOrder,
    pub autocomplete: bool,
    pub suggestion_limit: usize,
    pub visible_suggestion_rows: usize,
    pub suggest_builtins: bool,
    pub suggest_history: bool,
}

impl Default for CommandSettings {
    fn default() -> Self {
        Self {
            record_history: true,
            history_limit: 200,
            order: HistoryOrder::Frequent,
            autocomplete: true,
            suggestion_limit: 15,
            visible_suggestion_rows: 6,
            suggest_builtins: true,
            suggest_history: true,
        }
    }
}

impl CommandSettings {
    pub const MAX_HISTORY: usize = 10_000;
    pub const MAX_SUGGESTIONS: usize = 100;

    pub fn load(preferences: &mut Preferences) -> Self {
        let saved = preferences.load_with(HISTORY_SETTINGS, |bytes| {
            let settings: Self = decode_json(bytes)?;
            settings.validate()?;
            Ok(settings)
        });
        let mut settings = saved.unwrap_or_default();
        if preferences.failed(HISTORY_SETTINGS) {
            // Opening a session also trims existing history to this limit.
            settings.record_history = false;
            settings.suggest_history = false;
            settings.history_limit = Self::MAX_HISTORY;
        }
        settings.order = preferences.load(HISTORY_ORDER).unwrap_or_default();
        settings
    }

    pub fn validate(self) -> Result<(), String> {
        if !(1..=Self::MAX_HISTORY).contains(&self.history_limit) {
            return Err(tr_format!(
                "History per connection must be between 1 and {}.",
                "每个连接的历史记录上限必须介于 1 和 {} 之间。",
                Self::MAX_HISTORY
            ));
        }
        if !(1..=Self::MAX_SUGGESTIONS).contains(&self.suggestion_limit) {
            return Err(tr_format!(
                "Suggestion count must be between 1 and {}.",
                "补全建议总数必须介于 1 和 {} 之间。",
                Self::MAX_SUGGESTIONS
            ));
        }
        if !(1..=Self::MAX_SUGGESTIONS).contains(&self.visible_suggestion_rows) {
            return Err(tr_format!(
                "Visible suggestion rows must be between 1 and {}.",
                "补全建议的显示行数必须介于 1 和 {} 之间。",
                Self::MAX_SUGGESTIONS
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RetryInterval {
    Increasing,
    FiveSeconds,
    TenSeconds,
    ThirtySeconds,
    OneMinute,
}

impl RetryInterval {
    pub fn seconds(self, attempt: usize) -> u64 {
        match self {
            Self::Increasing => (1u64 << attempt.min(6)).min(60),
            Self::FiveSeconds => 5,
            Self::TenSeconds => 10,
            Self::ThirtySeconds => 30,
            Self::OneMinute => 60,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SshSettings {
    pub timeout_seconds: usize,
    pub keepalive_seconds: usize,
    pub keepalive_max: usize,
    pub auto_reconnect: bool,
    pub max_attempts: usize,
    pub retry_interval: RetryInterval,
    pub restore_directory: bool,
    pub keep_output: bool,
    pub show_separator: bool,
}

impl Default for SshSettings {
    fn default() -> Self {
        Self {
            timeout_seconds: 12,
            keepalive_seconds: 30,
            keepalive_max: 3,
            auto_reconnect: false,
            max_attempts: 5,
            retry_interval: RetryInterval::Increasing,
            restore_directory: true,
            keep_output: true,
            show_separator: true,
        }
    }
}

impl SshSettings {
    pub const MAX_TIMEOUT: usize = 600;
    pub const MAX_KEEPALIVE: usize = 3600;
    pub const MAX_MISSED: usize = 100;
    pub const MAX_ATTEMPTS: usize = 100;

    pub fn load(preferences: &mut Preferences) -> Self {
        preferences
            .load_with(SSH_SETTINGS, |bytes| {
                let settings: Self = decode_json(bytes)?;
                settings.validate()?;
                Ok(settings)
            })
            .unwrap_or_default()
    }

    pub fn validate(self) -> Result<(), String> {
        for (label, value, max) in [
            (
                "Network timeout (seconds)",
                self.timeout_seconds,
                Self::MAX_TIMEOUT,
            ),
            (
                "Keepalive interval (seconds)",
                self.keepalive_seconds,
                Self::MAX_KEEPALIVE,
            ),
            (
                "Maximum missed keepalives",
                self.keepalive_max,
                Self::MAX_MISSED,
            ),
            (
                "Maximum reconnect attempts",
                self.max_attempts,
                Self::MAX_ATTEMPTS,
            ),
        ] {
            if !(1..=max).contains(&value) {
                return Err(tr_format!(
                    "{} must be between 1 and {max}.",
                    "{}必须介于 1 和 {max} 之间。",
                    tr(label)
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RemoteEditorSettings {
    pub font_size: u8,
    pub line_spacing: u8,
    pub show_line_numbers: bool,
    pub wrap: bool,
    pub read_only: bool,
    pub backup: bool,
    pub tab_width: u8,
}

impl Default for RemoteEditorSettings {
    fn default() -> Self {
        Self {
            font_size: 13,
            line_spacing: 100,
            show_line_numbers: true,
            wrap: true,
            read_only: true,
            backup: false,
            tab_width: 4,
        }
    }
}

impl RemoteEditorSettings {
    pub const MAX_TAB_WIDTH: u8 = 8;

    pub fn load(preferences: &mut Preferences) -> Self {
        preferences
            .load_with(EDITOR_SETTINGS, |bytes| {
                let settings: Self = decode_json(bytes)?;
                settings.validate()?;
                Ok(settings)
            })
            .unwrap_or_default()
    }

    pub fn validate(self) -> Result<(), String> {
        use crate::style::{MAX_FONT_SIZE, MAX_LINE_SPACING, MIN_FONT_SIZE, MIN_LINE_SPACING};
        if !(MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&self.font_size)
            || !(MIN_LINE_SPACING..=MAX_LINE_SPACING).contains(&self.line_spacing)
            || !(1..=Self::MAX_TAB_WIDTH).contains(&self.tab_width)
        {
            return Err(tr("Editor font size, line spacing or tab width is out of range.").into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SftpSettings {
    pub download_folder: Option<PathBuf>,
    pub follow_terminal_directory: bool,
    pub listing: ListingOptions,
    pub max_concurrent: u8,
    pub conflict: Option<ConflictChoice>,
    pub confirm_delete: bool,
    pub directory_permissions: String,
}

impl Default for SftpSettings {
    fn default() -> Self {
        Self {
            download_folder: None,
            follow_terminal_directory: false,
            listing: ListingOptions::default(),
            max_concurrent: 3,
            conflict: None,
            confirm_delete: true,
            directory_permissions: "0755".into(),
        }
    }
}

impl SftpSettings {
    pub const MAX_CONCURRENT: u8 = 8;

    pub fn load(preferences: &mut Preferences) -> Self {
        let mut settings = preferences
            .load_with(SFTP_SETTINGS, |bytes| {
                let settings: Self = decode_json(bytes)?;
                settings.validate()?;
                Ok(settings)
            })
            .unwrap_or_default();
        if preferences.failed(SFTP_SETTINGS) {
            settings.listing.show_hidden = false;
        }
        settings
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=Self::MAX_CONCURRENT).contains(&self.max_concurrent) {
            return Err(tr_format!(
                "Choose 1 to {} concurrent transfers.",
                "并发传输数必须介于 1 和 {} 之间。",
                Self::MAX_CONCURRENT
            ));
        }
        if crate::files::directory_mode(&self.directory_permissions).is_none() {
            return Err(tr("Enter 3 or 4 octal digits for new folders, for example 0755.").into());
        }
        if self
            .download_folder
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(tr("Choose an absolute download folder path.").into());
        }
        Ok(())
    }
}

fn load_preference<T>(
    name: &str,
    decode: impl FnOnce(&[u8]) -> Result<T, String>,
) -> Result<Option<T>, String> {
    let path = config_dir()?.join(name);
    match fs::read(path) {
        Ok(bytes) => decode(&bytes).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(tr_format!(
            "Could not read the file. {error}",
            "无法读取文件。{error}"
        )),
    }
}

pub(crate) fn decode_json<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    serde_json::from_slice(bytes).map_err(|error| {
        // Deserialization errors can quote arbitrary file contents. Only show the location.
        let line = error.line();
        let column = error.column();
        if error.is_data() {
            tr_format!(
                "Invalid setting at line {line}, column {column}.",
                "第 {line} 行第 {column} 列的设置无效。"
            )
        } else {
            tr_format!(
                "Invalid JSON at line {line}, column {column}.",
                "第 {line} 行第 {column} 列的 JSON 格式错误。"
            )
        }
    })
}

// A failed read protects only that file for this workspace's lifetime. Dismissing
// the warning must never allow a later autosave to overwrite an unreadable file.
#[derive(Default)]
pub(crate) struct Preferences {
    errors: Vec<(&'static str, String)>,
    pub dismissed: bool,
}

impl Preferences {
    pub fn load<T: serde::de::DeserializeOwned>(&mut self, name: &'static str) -> Option<T> {
        self.load_with(name, decode_json)
    }

    pub fn load_with<T>(
        &mut self,
        name: &'static str,
        decode: impl FnOnce(&[u8]) -> Result<T, String>,
    ) -> Option<T> {
        if self.failed(name) {
            return None;
        }
        match load_preference(name, decode) {
            Ok(value) => value,
            Err(error) => {
                self.errors.push((name, error));
                self.dismissed = false;
                None
            }
        }
    }

    pub fn failed(&self, name: &str) -> bool {
        self.errors.iter().any(|(file, _)| *file == name)
    }

    pub fn warning(&self) -> Option<String> {
        if self.errors.is_empty() {
            return None;
        }
        let mut warning = String::new();
        for (name, error) in &self.errors {
            warning.push_str(&format!("{name} — {error}\n"));
        }
        if self.failed(HISTORY_SETTINGS) {
            warning.push_str(tr(
                "Command recording and automatic history suggestions are off.",
            ));
            warning.push(' ');
        }
        warning.push_str(tr(
            "The original files are protected. Fix the files or their permissions and restart RsTerminal.",
        ));
        Some(warning)
    }

    pub fn writable(&self, name: &'static str) -> Result<WritablePreference, String> {
        if let Some((_, error)) = self.errors.iter().find(|(file, _)| *file == name) {
            return Err(tr_format!(
                "Cannot change {name}. {error} Fix the file or its permissions and restart RsTerminal.",
                "无法更改 {name}。{error} 请修复文件或调整权限后重启 RsTerminal。"
            ));
        }
        Ok(WritablePreference(name))
    }

    pub fn save(&self, name: &'static str, value: &impl Serialize) -> Result<(), String> {
        self.writable(name)?.save(value)
    }

    pub fn load_appearance(&mut self) -> AppearanceSettings {
        if let Some(settings) = self.load_with(APPEARANCE, |bytes| {
            let settings: AppearanceSettings = decode_json(bytes)?;
            if settings != settings.normalized() {
                return Err(
                    tr("Interface scale, font size or line spacing is out of range.").into(),
                );
            }
            Ok(settings)
        }) {
            return settings;
        }
        let mut settings = AppearanceSettings::default();
        if self.failed(APPEARANCE) {
            return settings;
        }
        // Only migrate the separate theme and zoom when appearance.json is absent.
        if let Some(theme) = self.load_with("theme", |bytes| {
            match std::str::from_utf8(bytes).map(str::trim) {
                Ok("light") => Ok(ThemeChoice::Light),
                Ok("dark") => Ok(ThemeChoice::Dark),
                _ => Err(tr("Invalid theme.").into()),
            }
        }) {
            settings.theme = theme;
        }
        if let Some(size) = self.load("terminal-font-size.json") {
            settings.font_size = size;
        }
        settings.normalized()
    }
}

// The window placement writer runs on another thread after the workspace closes.
#[derive(Clone, Copy)]
pub(crate) struct WritablePreference(&'static str);

impl WritablePreference {
    pub fn save(self, value: &impl Serialize) -> Result<(), String> {
        let bytes = serde_json::to_vec(value).map_err(|error| {
            let name = self.0;
            tr_format!("Could not save {name}: {error}", "无法保存 {name}：{error}")
        })?;
        self.write(&bytes)
    }

    fn write(self, bytes: &[u8]) -> Result<(), String> {
        let name = self.0;
        let dir = config_dir()?;
        fs::create_dir_all(&dir)
            .and_then(|()| replace(&dir.join(name), bytes))
            .map_err(|error| {
                tr_format!("Could not save {name}: {error}", "无法保存 {name}：{error}")
            })
    }

    pub fn remove(self) -> Result<(), String> {
        let name = self.0;
        match fs::remove_file(config_dir()?.join(name)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(tr_format!(
                "Could not remove {name}: {error}",
                "无法删除 {name}：{error}"
            )),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SidebarState {
    pub expanded: bool,
    pub width: f32,
}

impl SidebarState {
    pub fn load(preferences: &mut Preferences, default_width: f32) -> Self {
        // Older releases stored only "expanded" or "collapsed".
        let legacy = |expanded| Self {
            expanded,
            width: default_width,
        };
        preferences
            .load_with(CONNECTION_SIDEBAR, |bytes| {
                match std::str::from_utf8(bytes).map(str::trim) {
                    Ok("expanded") => Ok(legacy(true)),
                    Ok("collapsed") => Ok(legacy(false)),
                    _ => decode_json(bytes),
                }
            })
            .unwrap_or_else(|| legacy(true))
    }

    pub fn save(preferences: &Preferences, expanded: bool, width: f32) -> Result<(), String> {
        preferences.save(CONNECTION_SIDEBAR, &Self { expanded, width })
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct FilePanelState {
    pub expanded: bool,
    pub height: f32,
}

#[cfg(windows)]
fn local_multiline_setting(shell: crate::terminal::WindowsShell) -> &'static str {
    use crate::terminal::WindowsShell;
    match shell {
        WindowsShell::Cmd => "multiline-cmd",
        WindowsShell::PowerShell => "multiline-powershell",
    }
}

#[cfg(windows)]
impl Preferences {
    pub fn local_multiline_enabled(&mut self, shell: crate::terminal::WindowsShell) -> bool {
        self.load_with(
            local_multiline_setting(shell),
            |bytes| match std::str::from_utf8(bytes).map(str::trim) {
                Ok("enabled") => Ok(true),
                Ok("disabled") => Ok(false),
                _ => Err(tr("Invalid multiline input setting.").into()),
            },
        )
        .unwrap_or(false)
    }

    pub fn enable_local_multiline(
        &self,
        shell: crate::terminal::WindowsShell,
    ) -> Result<(), String> {
        self.writable(local_multiline_setting(shell))?
            .write(b"enabled\n")
    }
}

#[cfg(windows)]
pub(crate) mod credentials {
    use std::{io, ptr, slice};

    use uuid::Uuid;
    use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
    use windows_sys::Win32::Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
        CredDeleteW, CredFree, CredReadW, CredWriteW,
    };

    fn target(id: Uuid) -> Vec<u16> {
        format!("RsTerminal/SSH/{id}")
            .encode_utf16()
            .chain([0])
            .collect()
    }

    pub fn write(id: Uuid, secret: &str) -> io::Result<()> {
        if secret.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err(io::Error::other(crate::i18n::tr(
                "The secret is too large for Windows Credential Manager",
            )));
        }
        let mut name = target(id);
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            CredentialBlobSize: secret.len() as u32,
            CredentialBlob: secret.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..CREDENTIALW::default()
        };
        // SAFETY: Both buffers remain valid for the duration of CredWriteW.
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn read(id: Uuid) -> io::Result<Option<String>> {
        let mut credential = ptr::null_mut();
        // SAFETY: CredReadW writes an owned credential pointer to the out parameter on success.
        if unsafe { CredReadW(target(id).as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        // SAFETY: The blob belongs to this credential and remains valid until CredFree.
        unsafe {
            let result = if (*credential).CredentialBlobSize == 0 {
                Ok(Some(String::new()))
            } else {
                let blob = slice::from_raw_parts(
                    (*credential).CredentialBlob,
                    (*credential).CredentialBlobSize as usize,
                );
                std::str::from_utf8(blob)
                    .map(|secret| Some(secret.to_owned()))
                    .map_err(io::Error::other)
            };
            CredFree(credential.cast());
            result
        }
    }

    pub fn delete(id: Uuid) -> io::Result<()> {
        // SAFETY: The target is a valid null-terminated UTF-16 buffer for this call.
        if unsafe { CredDeleteW(target(id).as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NOT_FOUND as i32) {
                return Err(error);
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
pub(crate) mod credentials {
    use std::io;
    use uuid::Uuid;

    pub fn write(_: Uuid, _: &str) -> io::Result<()> {
        Err(io::Error::other(crate::i18n::tr(
            "Remembering credentials is available on Windows",
        )))
    }

    pub fn read(_: Uuid) -> io::Result<Option<String>> {
        Ok(None)
    }

    pub fn delete(_: Uuid) -> io::Result<()> {
        Ok(())
    }
}
