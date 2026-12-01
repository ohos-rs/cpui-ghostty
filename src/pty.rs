//! Event-driven, memory-bounded pseudo-terminal (`portable-pty`) session for CPUI.
//!
//! Key performance & memory guarantees:
//! - **Zero polling**: the PTY reader thread wakes CPUI directly via [`cpui::Waker`] with
//!   coalesced notifications (at most one pending wake per unread burst).
//! - **Hard memory bound & backpressure**: unread output accumulates in a single reusable
//!   byte buffer capped at `max_pending_bytes` (default `256 KiB`). If the child produces bytes
//!   faster than the UI consumes them, the reader blocks on a [`std::sync::Condvar`], letting the
//!   kernel PTY apply natural backpressure instead of growing memory unboundedly.
//! - **Zero steady-state allocations**: the UI thread swaps its reusable drain buffer with the
//!   queue buffer in O(1), avoiding per-read `Vec<u8>` channel allocations.
//! - **Non-blocking UI writes**: input bytes go through a bounded writer channel so huge pastes
//!   never stall the CPUI event loop even if a child pauses reading (`Ctrl+S` / XOFF).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;

use cpui::Waker;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Default byte ceiling on unread PTY output before backpressure pauses reads.
pub const DEFAULT_MAX_PENDING_BYTES: usize = 256 * 1024;

/// Configuration for spawning a local pseudo-terminal process.
#[derive(Clone, Debug)]
pub struct PtyConfig {
    /// Executable path or command name (defaults to the user's login shell).
    pub program: String,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
    /// Optional working directory.
    pub cwd: Option<PathBuf>,
    /// Additional environment variables `(key, value)` applied to the child process.
    pub env: Vec<(String, String)>,
    /// Initial grid columns.
    pub cols: u16,
    /// Initial grid rows.
    pub rows: u16,
    /// Initial viewport width in pixels (`0` if unknown).
    pub pixel_width: u16,
    /// Initial viewport height in pixels (`0` if unknown).
    pub pixel_height: u16,
    /// Hard byte ceiling on unread PTY output before applying reader backpressure.
    pub max_pending_bytes: usize,
    /// Expose Ghostty's bundled shell integration directory via `GHOSTTY_RESOURCES_DIR`.
    pub shell_integration: bool,
}

impl Default for PtyConfig {
    fn default() -> Self {
        Self::shell()
    }
}

impl PtyConfig {
    /// Creates a [`PtyConfig`] targeting the user's default login shell (`$SHELL` on Unix,
    /// `COMSPEC` / `cmd.exe` on Windows).
    pub fn shell() -> Self {
        let program = default_shell_program();
        #[cfg(unix)]
        let args =
            if program.ends_with("zsh") || program.ends_with("bash") || program.ends_with("fish") {
                vec![String::from("-l")]
            } else {
                Vec::new()
            };
        #[cfg(not(unix))]
        let args = Vec::new();

        Self {
            program,
            args,
            cwd: std::env::current_dir().ok(),
            env: Vec::new(),
            cols: 80,
            rows: 24,
            pixel_width: 0,
            pixel_height: 0,
            max_pending_bytes: DEFAULT_MAX_PENDING_BYTES,
            shell_integration: true,
        }
    }

    /// Creates a [`PtyConfig`] running a specific command.
    pub fn command(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            cols: 80,
            rows: 24,
            pixel_width: 0,
            pixel_height: 0,
            max_pending_bytes: DEFAULT_MAX_PENDING_BYTES,
            shell_integration: false,
        }
    }

    /// Appends an argument.
    #[must_use]
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Appends multiple arguments.
    #[must_use]
    pub fn args(mut self, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Sets the child working directory.
    #[must_use]
    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// Appends an environment variable.
    #[must_use]
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Sets the initial grid size.
    #[must_use]
    pub fn size(mut self, cols: u16, rows: u16) -> Self {
        self.cols = cols.max(1);
        self.rows = rows.max(1);
        self
    }

    /// Sets the unread output backpressure ceiling in bytes.
    #[must_use]
    pub fn max_pending_bytes(mut self, bytes: usize) -> Self {
        self.max_pending_bytes = bytes.max(16 * 1024);
        self
    }

    /// Enables or disables exposing Ghostty's bundled shell integration resources directory.
    #[must_use]
    pub fn shell_integration(mut self, enabled: bool) -> Self {
        self.shell_integration = enabled;
        self
    }
}

/// Returns the user's default shell executable path.
pub fn default_shell_program() -> String {
    #[cfg(unix)]
    {
        std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| String::from("/bin/sh"))
    }
    #[cfg(windows)]
    {
        std::env::var("COMSPEC")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| String::from("cmd.exe"))
    }
}

struct PtyQueue {
    pending: Vec<u8>,
    closed: bool,
    eof: bool,
    wake_pending: bool,
    waker: Option<Waker>,
}

struct SharedQueue {
    state: Mutex<PtyQueue>,
    can_write: Condvar,
    has_data: AtomicBool,
    eof_flag: AtomicBool,
    max_pending: usize,
}

impl SharedQueue {
    fn wake_if_needed(guard: &mut PtyQueue) {
        if !guard.wake_pending
            && let Some(waker) = guard.waker.as_ref()
        {
            guard.wake_pending = true;
            waker.wake();
        }
    }
}

/// Active pseudo-terminal session with bounded backpressured I/O and coalesced CPUI wakeups.
pub struct PtySession {
    master: Box<dyn MasterPty + Send>,
    write_tx: Option<mpsc::SyncSender<Vec<u8>>>,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    queue: Arc<SharedQueue>,
    alive: AtomicBool,
    exit_code: Mutex<Option<u32>>,
    last_size: (u16, u16, u16, u16),
}

impl PtySession {
    /// Spawns a child process attached to a new pseudo-terminal.
    ///
    /// # Errors
    ///
    /// Returns an error string if the program path is empty, PTY allocation fails, or spawning the
    /// child process or I/O threads fails.
    pub fn spawn(config: &PtyConfig) -> Result<Self, String> {
        if config.program.trim().is_empty() {
            return Err(String::from("PTY program path must not be empty"));
        }

        let cols = config.cols.max(1);
        let rows = config.rows.max(1);
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: config.pixel_width,
                pixel_height: config.pixel_height,
            })
            .map_err(|e| format!("failed to open PTY: {e}"))?;

        let mut cmd = CommandBuilder::new(&config.program);
        for arg in &config.args {
            cmd.arg(arg);
        }
        if let Some(dir) = &config.cwd
            && !dir.as_os_str().is_empty()
        {
            cmd.cwd(dir);
        }

        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "cpui-ghostty");
        cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        if std::env::var_os("LANG").is_none()
            && std::env::var_os("LC_ALL").is_none()
            && std::env::var_os("LC_CTYPE").is_none()
        {
            cmd.env("LANG", "en_US.UTF-8");
        }
        if let Ok(terminfo) = ghostty_vt::terminfo::dir() {
            cmd.env("TERM", ghostty_vt::terminfo::TERM);
            cmd.env("TERMINFO", terminfo);
        } else {
            cmd.env("TERM", "xterm-256color");
        }
        if config.shell_integration
            && let Ok(resources) = ghostty_vt::shell_integration::resources_dir()
        {
            cmd.env("GHOSTTY_RESOURCES_DIR", resources);
        }
        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        // Start reader BEFORE spawning the child so short-lived commands on BSD/macOS PTYs never
        // drop output on immediate slave close.
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("failed to clone PTY reader: {e}"))?;
        let mut writer =
            pair.master.take_writer().map_err(|e| format!("failed to take PTY writer: {e}"))?;

        let max_pending = config.max_pending_bytes.max(16 * 1024);
        let queue = Arc::new(SharedQueue {
            state: Mutex::new(PtyQueue {
                pending: Vec::with_capacity(16 * 1024),
                closed: false,
                eof: false,
                wake_pending: false,
                waker: None,
            }),
            can_write: Condvar::new(),
            has_data: AtomicBool::new(false),
            eof_flag: AtomicBool::new(false),
            max_pending,
        });

        let reader_queue = Arc::clone(&queue);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<()>(0);
        thread::Builder::new()
            .name(String::from("cpui-ghostty-pty-rx"))
            .stack_size(128 * 1024)
            .spawn(move || {
                let _ = ready_tx.send(());
                let mut stack_buf = [0u8; 16 * 1024];
                loop {
                    match reader.read(&mut stack_buf) {
                        Ok(0) => {
                            let mut guard =
                                reader_queue.state.lock().unwrap_or_else(|e| e.into_inner());
                            guard.eof = true;
                            reader_queue.eof_flag.store(true, Ordering::Release);
                            SharedQueue::wake_if_needed(&mut guard);
                            break;
                        }
                        Ok(n) => {
                            let mut guard =
                                reader_queue.state.lock().unwrap_or_else(|e| e.into_inner());
                            while !guard.closed && guard.pending.len() >= reader_queue.max_pending {
                                guard = reader_queue
                                    .can_write
                                    .wait(guard)
                                    .unwrap_or_else(|e| e.into_inner());
                            }
                            if guard.closed {
                                break;
                            }
                            guard.pending.extend_from_slice(&stack_buf[..n]);
                            reader_queue.has_data.store(true, Ordering::Release);
                            SharedQueue::wake_if_needed(&mut guard);
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            let mut guard =
                                reader_queue.state.lock().unwrap_or_else(|e| e.into_inner());
                            guard.eof = true;
                            reader_queue.eof_flag.store(true, Ordering::Release);
                            SharedQueue::wake_if_needed(&mut guard);
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to spawn PTY reader thread: {e}"))?;
        let _ = ready_rx.recv();

        // Bounded async writer thread prevents large pastes or XOFF stalls from freezing CPUI.
        let (write_tx, write_rx) = mpsc::sync_channel::<Vec<u8>>(64);
        thread::Builder::new()
            .name(String::from("cpui-ghostty-pty-tx"))
            .stack_size(128 * 1024)
            .spawn(move || {
                while let Ok(chunk) = write_rx.recv() {
                    if writer.write_all(&chunk).is_err() {
                        break;
                    }
                    let _ = writer.flush();
                }
            })
            .map_err(|e| format!("failed to spawn PTY writer thread: {e}"))?;

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("failed to spawn `{}`: {e}", config.program))?;
        drop(pair.slave);

        Ok(Self {
            master: pair.master,
            write_tx: Some(write_tx),
            child: Mutex::new(child),
            queue,
            alive: AtomicBool::new(true),
            exit_code: Mutex::new(None),
            last_size: (cols, rows, config.pixel_width, config.pixel_height),
        })
    }

    /// Installs or replaces the [`cpui::Waker`] invoked whenever new PTY bytes arrive.
    pub fn set_waker(&self, waker: Waker) {
        let mut guard = self.queue.state.lock().unwrap_or_else(|e| e.into_inner());
        let has_unread = !guard.pending.is_empty() || guard.eof;
        guard.waker = Some(waker);
        if has_unread {
            SharedQueue::wake_if_needed(&mut guard);
        }
    }

    /// Lock-free hint indicating whether unread bytes or EOF are waiting to be drained.
    #[inline]
    pub fn has_pending(&self) -> bool {
        self.queue.has_data.load(Ordering::Acquire) || self.queue.eof_flag.load(Ordering::Acquire)
    }

    /// Swaps all currently buffered PTY output bytes into `dst` (clearing `dst` first) without
    /// allocating in steady state.
    ///
    /// Returns `true` if any bytes were placed into `dst`.
    pub fn drain_into(&self, dst: &mut Vec<u8>) -> bool {
        dst.clear();
        if !self.queue.has_data.load(Ordering::Acquire) {
            return false;
        }
        let mut guard = self.queue.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.wake_pending = false;
        if guard.pending.is_empty() {
            self.queue.has_data.store(false, Ordering::Release);
            return false;
        }
        std::mem::swap(&mut guard.pending, dst);
        // Trim oversized scratch capacity back toward steady-state cap.
        if guard.pending.capacity() > self.queue.max_pending {
            guard.pending.shrink_to(self.queue.max_pending);
        }
        self.queue.has_data.store(false, Ordering::Release);
        self.queue.can_write.notify_one();
        !dst.is_empty()
    }

    /// Queues raw input bytes to be written to the PTY child's stdin.
    ///
    /// Non-blocking: drops excess chunks only if the 64-slot write queue is saturated or closed.
    pub fn write(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Some(tx) = self.write_tx.as_ref() {
            for chunk in bytes.chunks(16 * 1024) {
                if tx.try_send(chunk.to_vec()).is_err() {
                    break;
                }
            }
        }
    }

    /// Notifies the kernel PTY of updated grid and pixel dimensions (skipped if unchanged).
    pub fn resize(&mut self, cols: u16, rows: u16, pixel_width: u16, pixel_height: u16) {
        let size = (cols.max(1), rows.max(1), pixel_width, pixel_height);
        if size == self.last_size {
            return;
        }
        self.last_size = size;
        let _ = self.master.resize(PtySize {
            rows: size.1,
            cols: size.0,
            pixel_width: size.2,
            pixel_height: size.3,
        });
    }

    /// Returns `true` while the child process is still running.
    pub fn is_alive(&self) -> bool {
        if !self.alive.load(Ordering::Acquire) {
            return false;
        }
        if let Ok(mut child) = self.child.try_lock() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.alive.store(false, Ordering::Release);
                    if let Ok(mut code) = self.exit_code.lock() {
                        *code = Some(status.exit_code());
                    }
                    return false;
                }
                Err(_) => {
                    self.alive.store(false, Ordering::Release);
                    return false;
                }
                Ok(None) => {}
            }
        }
        !self.queue.eof_flag.load(Ordering::Acquire)
    }

    /// Returns the child's exit code once it has terminated, if known.
    pub fn exit_code(&self) -> Option<u32> {
        let _ = self.is_alive();
        *self.exit_code.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Terminates the child process, closes the writer channel, and wakes any blocked reader.
    pub fn kill(&mut self) {
        self.write_tx = None;
        self.alive.store(false, Ordering::Release);
        {
            let mut guard = self.queue.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.closed = true;
            guard.waker = None;
            self.queue.can_write.notify_all();
        }
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            if let Ok(Some(status)) = child.try_wait()
                && let Ok(mut code) = self.exit_code.lock()
            {
                *code = Some(status.exit_code());
            }
        }
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        self.kill();
    }
}
