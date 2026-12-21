use std::collections::HashSet;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::style::{Appearance, TERMINAL_FONT_SIZE};

const VERSION: u32 = 1;
const CONNECTIONS: &str = "connections.json";
const COLLAPSED_GROUPS: &str = "collapsed-groups.json";
const CONNECTION_SIDEBAR: &str = "connection-sidebar";
const FILE_PANEL: &str = "file-panel.json";
const TERMINAL_FONT_SIZE_FILE: &str = "terminal-font-size.json";
const THEME: &str = "theme";
const HISTORY_ORDER: &str = "command-history-order.json";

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

pub(crate) struct Store {
    root: PathBuf,
    revision: Option<Uuid>,
}

impl Store {
    pub fn load() -> Result<(Self, Config), String> {
        let root = config_dir()?;
        let path = root.join(CONNECTIONS);
        let config = read_config(&path)
            .map_err(|error| format!("Could not load {}: {error}", path.display()))?;
        let revision = config.revision;
        Ok((Self { root, revision }, config))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn load_collapsed_groups(&self) -> HashSet<Uuid> {
        fs::read(self.root.join(COLLAPSED_GROUPS))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save_collapsed_groups(&self, groups: &[Uuid]) -> io::Result<()> {
        let bytes = serde_json::to_vec(groups)?;
        fs::create_dir_all(&self.root)?;
        replace(&self.root.join(COLLAPSED_GROUPS), &bytes)
    }

    pub fn save(&mut self, mut config: Config) -> Result<(), String> {
        let path = self.root.join(CONNECTIONS);
        let mut save = || -> io::Result<Uuid> {
            let _lock = lock(&self.root, "connections.lock")?;
            if read_config(&path)?.revision != self.revision {
                return Err(io::Error::other(
                    "The connection list changed in another window. Reopen RsTerminal to load it.",
                ));
            }
            let revision = Uuid::new_v4();
            config.revision = Some(revision);
            let bytes = serde_json::to_vec_pretty(&config)?;
            replace(&path, &bytes)?;
            Ok(revision)
        };
        self.revision =
            Some(save().map_err(|error| format!("Could not save connections: {error}"))?);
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
        return Err(io::Error::other(format!(
            "Unsupported configuration version {}",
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

fn config_dir() -> Result<PathBuf, String> {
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
        .ok_or_else(|| "Could not locate the RsTerminal configuration directory".into())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HistoryOrder {
    #[default]
    Frequent,
    Recent,
}

impl HistoryOrder {
    pub fn load() -> Self {
        load_preference(HISTORY_ORDER).unwrap_or_default()
    }

    pub fn save(self) -> Result<(), String> {
        save_preference(HISTORY_ORDER, &self)
    }
}

pub(crate) fn load_preference<T: serde::de::DeserializeOwned>(name: &str) -> Option<T> {
    let bytes = fs::read(config_dir().ok()?.join(name)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn save_preference(name: &str, value: &impl Serialize) -> Result<(), String> {
    let dir = config_dir()?;
    let save = || -> io::Result<()> {
        fs::create_dir_all(&dir)?;
        replace(&dir.join(name), &serde_json::to_vec(value)?)
    };
    save().map_err(|error| format!("Could not save {name}: {error}"))
}

pub(crate) fn load_terminal_font_size() -> f32 {
    load_preference::<u8>(TERMINAL_FONT_SIZE_FILE).map_or(TERMINAL_FONT_SIZE, f32::from)
}

pub(crate) fn save_terminal_font_size(size: f32) -> Result<(), String> {
    save_preference(TERMINAL_FONT_SIZE_FILE, &(size as u8))
}

pub(crate) fn load_appearance() -> Appearance {
    let saved = config_dir()
        .ok()
        .and_then(|dir| fs::read_to_string(dir.join(THEME)).ok());
    if saved.as_deref().is_some_and(|value| value.trim() == "dark") {
        Appearance::Dark
    } else {
        Appearance::Light
    }
}

pub(crate) fn save_appearance(appearance: Appearance) -> Result<(), String> {
    let dir = config_dir()?;
    let value = match appearance {
        Appearance::Light => b"light\n".as_slice(),
        Appearance::Dark => b"dark\n".as_slice(),
    };
    fs::create_dir_all(&dir)
        .and_then(|()| replace(&dir.join(THEME), value))
        .map_err(|error| format!("Could not save theme: {error}"))
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SidebarState {
    pub expanded: bool,
    pub width: f32,
}

impl SidebarState {
    pub fn load(default_width: f32) -> Self {
        // Older releases stored only "expanded" or "collapsed".
        let saved = config_dir()
            .ok()
            .and_then(|dir| fs::read_to_string(dir.join(CONNECTION_SIDEBAR)).ok());
        saved
            .as_deref()
            .and_then(|value| serde_json::from_str(value).ok())
            .unwrap_or_else(|| Self {
                expanded: saved
                    .as_deref()
                    .is_none_or(|value| value.trim() != "collapsed"),
                width: default_width,
            })
    }

    pub fn save(expanded: bool, width: f32) -> Result<(), String> {
        save_preference(CONNECTION_SIDEBAR, &Self { expanded, width })
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct FilePanelState {
    pub expanded: bool,
    pub height: f32,
}

pub(crate) fn load_file_panel_state() -> Option<FilePanelState> {
    load_preference(FILE_PANEL)
}

pub(crate) fn save_file_panel_state(expanded: bool, height: f32) -> Result<(), String> {
    save_preference(FILE_PANEL, &FilePanelState { expanded, height })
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
pub(crate) fn local_multiline_enabled(shell: crate::terminal::WindowsShell) -> bool {
    config_dir()
        .ok()
        .and_then(|dir| fs::read_to_string(dir.join(local_multiline_setting(shell))).ok())
        .is_some_and(|value| value.trim() == "enabled")
}

#[cfg(windows)]
pub(crate) fn enable_local_multiline(shell: crate::terminal::WindowsShell) -> Result<(), String> {
    let dir = config_dir()?;
    fs::create_dir_all(&dir)
        .and_then(|()| replace(&dir.join(local_multiline_setting(shell)), b"enabled\n"))
        .map_err(|error| format!("Could not save multiline input: {error}"))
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
            return Err(io::Error::other(
                "The secret is too large for Windows Credential Manager",
            ));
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

    pub fn delete(id: Uuid) {
        // SAFETY: The target is a valid null-terminated UTF-16 buffer for this call.
        unsafe { CredDeleteW(target(id).as_ptr(), CRED_TYPE_GENERIC, 0) };
    }
}

#[cfg(not(windows))]
pub(crate) mod credentials {
    use std::io;
    use uuid::Uuid;

    pub fn write(_: Uuid, _: &str) -> io::Result<()> {
        Err(io::Error::other(
            "Remembering credentials is available on Windows",
        ))
    }

    pub fn read(_: Uuid) -> io::Result<Option<String>> {
        Ok(None)
    }

    pub fn delete(_: Uuid) {}
}
