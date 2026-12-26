mod elevated;

use std::collections::VecDeque;
use std::env;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{self, EventedPty, EventedReadWrite};
use polling::{Event as PollEvent, Events as PollEvents, PollMode, Poller};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, SetDefaultDllDirectories,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::UI::Shell::IsUserAnAdmin;

use crate::i18n::tr;
use crate::ssh::{Event, Events, MAX_INPUT_BYTES};
use crate::terminal::{
    CELL_HEIGHT, CELL_WIDTH, CommandHistory, Input, Size, Terminal, WindowsShell,
};
use elevated::OutputFrame;

pub(crate) use elevated::run_helper as run_elevated_helper;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Shell {
    Cmd,
    AdminCmd,
    PowerShell,
    AdminPowerShell,
}

impl Shell {
    pub const ALL: [Self; 4] = [
        Self::Cmd,
        Self::AdminCmd,
        Self::PowerShell,
        Self::AdminPowerShell,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Cmd => "cmd",
            Self::AdminCmd => "admin:cmd",
            Self::PowerShell => "powershell",
            Self::AdminPowerShell => "admin:powershell",
        }
    }

    pub fn label(self) -> &'static str {
        tr(self.name())
    }

    pub fn is_admin(self) -> bool {
        matches!(self, Self::AdminCmd | Self::AdminPowerShell)
    }

    pub fn windows_shell(self) -> WindowsShell {
        match self {
            Self::Cmd | Self::AdminCmd => WindowsShell::Cmd,
            Self::PowerShell | Self::AdminPowerShell => WindowsShell::PowerShell,
        }
    }

    fn options(self) -> io::Result<tty::Options> {
        let system = system_directory()?;
        let (program, args) = match self.windows_shell() {
            WindowsShell::Cmd => (system.join("cmd.exe"), Vec::new()),
            WindowsShell::PowerShell => (
                system.join(r"WindowsPowerShell\v1.0\powershell.exe"),
                vec!["-NoLogo".into()],
            ),
        };
        let program = program
            .into_os_string()
            .into_string()
            .map_err(|_| io::Error::other(tr("Invalid Windows system directory")))?;
        let working_directory = env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && path.is_dir())
            .unwrap_or(system);
        Ok(tty::Options {
            shell: Some(tty::Shell::new(format!("\"{program}\""), args)),
            working_directory: Some(working_directory),
            escape_args: true,
            ..tty::Options::default()
        })
    }
}

pub(crate) fn is_elevated() -> bool {
    // SAFETY: This query only reads the current process token.
    unsafe { IsUserAnAdmin().as_bool() }
}

fn system_directory() -> io::Result<PathBuf> {
    let mut path = [0; 260];
    // SAFETY: The mutable slice is a writable buffer of the size passed to Windows.
    let length = unsafe { GetSystemDirectoryW(Some(&mut path)) } as usize;
    if length == 0 {
        return Err(io::Error::last_os_error());
    }
    if length >= path.len() {
        return Err(io::Error::other(tr(
            "The Windows system directory path is too long",
        )));
    }
    Ok(std::ffi::OsString::from_wide(&path[..length]).into())
}

pub(crate) struct Tab {
    pub id: Uuid,
    pub screen: Arc<Terminal>,
    control: Control,
}

struct Control {
    input: mpsc::Sender<Vec<u8>>,
    size: watch::Sender<Size>,
    stopped: watch::Sender<bool>,
    poller: Option<Arc<Poller>>,
}

impl Control {
    fn new(size: Size, poller: Option<Arc<Poller>>) -> (Self, Requests) {
        let (input, received) = mpsc::channel(16);
        let (size, resized) = watch::channel(size);
        let (stop, stopped) = watch::channel(false);
        (
            Self {
                input,
                size,
                stopped: stop,
                poller,
            },
            Requests {
                input: received,
                size: resized,
                stopped,
            },
        )
    }

    fn wake(&self) {
        if let Some(poller) = &self.poller {
            let _ = poller.notify();
        }
    }

    fn resize(&self, size: Size) {
        if self.size.send_if_modified(|current| {
            if *current == size {
                return false;
            }
            *current = size;
            true
        }) {
            self.wake();
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.stopped.send_replace(true);
        self.wake();
    }
}

struct Requests {
    input: mpsc::Receiver<Vec<u8>>,
    size: watch::Receiver<Size>,
    stopped: watch::Receiver<bool>,
}

struct TerminalView {
    id: Uuid,
    screen: Arc<Terminal>,
    events: Events,
}

impl TerminalView {
    fn ready(&self) {
        let _ = self.events.unbounded_send(Event::Ready(self.id));
    }

    fn resize(&self, size: Size) {
        self.screen.resize(size);
        self.redraw();
    }

    fn redraw(&self) {
        if self.screen.queue_redraw() {
            let _ = self.events.unbounded_send(Event::Redraw(self.id));
        }
    }
}

enum Output<'a> {
    View(&'a TerminalView),
    Pipe(&'a mpsc::Sender<OutputFrame>),
}

impl Output<'_> {
    fn view(&self) -> Option<&TerminalView> {
        match self {
            Self::View(view) => Some(view),
            Self::Pipe(_) => None,
        }
    }

    fn ready(&self) -> io::Result<()> {
        match self {
            Self::View(view) => view.ready(),
            Self::Pipe(pipe) => send_output(pipe, OutputFrame::Ready)?,
        }
        Ok(())
    }

    fn write(&self, bytes: &[u8], replies: &mut VecDeque<u8>) -> io::Result<()> {
        match self {
            Self::View(view) => {
                replies.extend(view.screen.advance(bytes));
                view.redraw();
            }
            Self::Pipe(pipe) => send_output(pipe, OutputFrame::Data(bytes.to_vec()))?,
        }
        Ok(())
    }
}

fn send_output(pipe: &mpsc::Sender<OutputFrame>, frame: OutputFrame) -> io::Result<()> {
    pipe.blocking_send(frame)
        .map_err(|_| io::ErrorKind::BrokenPipe.into())
}

impl Tab {
    pub fn open(
        shell: Shell,
        size: Size,
        events: Events,
        commands: Option<CommandHistory>,
    ) -> io::Result<Self> {
        let id = Uuid::new_v4();
        let screen = Arc::new(Terminal::new(size, commands, Some(shell.windows_shell())));
        let elevated = is_elevated();
        if elevated {
            // SAFETY: Limit DLL lookup when starting a shell from an already elevated UI.
            unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) }?;
        }
        let use_helper = shell.is_admin() && !elevated;
        let poller = (!use_helper).then(Poller::new).transpose()?.map(Arc::new);
        let (control, requests) = Control::new(size, poller.clone());
        let view = TerminalView {
            id,
            screen: screen.clone(),
            events,
        };
        thread::Builder::new()
            .name("rs-terminal-local".into())
            .spawn(move || {
                let result = if let Some(poller) = poller {
                    run_pty(shell, requests, &poller, Output::View(&view))
                } else {
                    elevated::run_in_tab(shell, requests, &view)
                };
                let result = result.map_err(|error| crate::ssh::TransportError {
                    message: error.to_string(),
                    retryable: false,
                });
                let _ = view.events.unbounded_send(Event::Closed(id, result));
            })?;
        Ok(Self {
            id,
            screen,
            control,
        })
    }

    pub fn send(&self, input: Input<'_>) -> Result<bool, &'static str> {
        self.screen.send_input(input, |bytes, _| {
            if bytes.is_empty() {
                return Ok(());
            }
            if bytes.len() > MAX_INPUT_BYTES {
                return Err("Paste is too large (64 KiB maximum)");
            }
            self.control
                .input
                .try_send(bytes)
                .map_err(|error| match error {
                    mpsc::error::TrySendError::Full(_) => {
                        "Local terminal input is full. Try again."
                    }
                    mpsc::error::TrySendError::Closed(_) => "Local terminal closed",
                })?;
            self.control.wake();
            Ok(())
        })
    }

    pub fn resize(&self, size: Size) {
        self.control.resize(size);
    }
}

fn run_pty(
    shell: Shell,
    mut requests: Requests,
    poller: &Arc<Poller>,
    output: Output<'_>,
) -> io::Result<()> {
    if *requests.stopped.borrow() {
        return Ok(());
    }
    let size = *requests.size.borrow_and_update();
    if let Some(view) = output.view() {
        view.screen.resize(size);
    }
    let mut pty = tty::new(&shell.options()?, window_size(size), 0)?;
    // SAFETY: The PTY lives throughout polling and is deregistered before it is dropped.
    unsafe { pty.register(poller, PollEvent::readable(0), PollMode::Level) }?;
    let result = output
        .ready()
        .and_then(|()| poll_pty(&mut pty, &mut requests, poller, &output));
    let deregistered = pty.deregister(poller);
    result.and(deregistered)
}

fn poll_pty(
    pty: &mut tty::Pty,
    requests: &mut Requests,
    poller: &Arc<Poller>,
    output: &Output<'_>,
) -> io::Result<()> {
    let mut events = PollEvents::new();
    let mut buffer = [0; 32 * 1024];
    let mut pending = VecDeque::new();
    let mut writable = false;
    let mut exited = false;
    while !*requests.stopped.borrow() {
        exited |= pty.next_child_event().is_some();
        if requests.size.has_changed().unwrap_or(false) {
            let size = *requests.size.borrow_and_update();
            pty.on_resize(window_size(size));
            if let Some(view) = output.view() {
                view.resize(size);
            }
        }
        let mut more_output = true;
        for _ in 0..8 {
            let count = pty.reader().read(&mut buffer)?;
            if count == 0 {
                more_output = false;
                break;
            }
            output.write(&buffer[..count], &mut pending)?;
        }
        if exited && !more_output {
            return Ok(());
        }
        if let Some(view) = output.view()
            && view
                .screen
                .sync_deadline()
                .is_some_and(|deadline| deadline <= Instant::now())
        {
            pending.extend(view.screen.finish_sync());
            view.redraw();
        }
        loop {
            if pending.is_empty() {
                let Ok(bytes) = requests.input.try_recv() else {
                    break;
                };
                pending.extend(bytes);
            }
            let sent = pty.writer().write(pending.as_slices().0)?;
            if sent == 0 {
                break;
            }
            drop(pending.drain(..sent));
        }
        let needs_write = !pending.is_empty();
        if writable != needs_write {
            writable = needs_write;
            pty.reregister(poller, PollEvent::new(0, true, writable), PollMode::Level)?;
        }
        if !more_output {
            let timeout = output
                .view()
                .and_then(|view| view.screen.sync_deadline())
                .map(|deadline| deadline.saturating_duration_since(Instant::now()));
            events.clear();
            poller.wait(&mut events, timeout)?;
        }
    }
    Ok(())
}

fn window_size(size: Size) -> WindowSize {
    WindowSize {
        num_lines: size.rows as u16,
        num_cols: size.columns as u16,
        cell_width: CELL_WIDTH.round() as u16,
        cell_height: CELL_HEIGHT as u16,
    }
}
