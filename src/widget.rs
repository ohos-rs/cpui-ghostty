//! CPUI [`Terminal`] widget integrating [`GhosttyEngine`], optional [`PtySession`], and zero-alloc
//! direct [`cpui::Frame`] rendering.
//!
//! # Architecture
//!
//! [`Terminal::show`] places a [`cpui::Ui::stack`] containing:
//! 1. A [`cpui::Ui::custom`] node with `CustomOptions::new().opaque().revision(rev)` so CPUI skips
//!    background fills underneath the terminal AND skips repainting completely whenever the
//!    terminal state is idle.
//! 2. A zero-command transparent [`cpui::Ui::canvas`] overlay that gives the terminal native CPUI
//!    focus, Tab capture, OS IME + exact cursor candidate positioning, AccessKit
//!    `Role::Terminal`, pointer hit testing, and touch grab — with zero draw command recording.
//!
//! Inside [`cpui::App::paint`], call [`Terminal::paint`] (or [`Terminal::paint_if`]) to render the
//! viewport directly onto [`cpui::Frame`].

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

use cpui::{
    Color, CursorIcon, CustomOptions, Font, Frame, Key, Rect, Response, Sizing, Ui, Waker,
    accesskit::Role,
};

use crate::config::{CopyOnSelect, CursorStyle, TerminalConfig, ThemeSource};
use crate::engine::{
    AutoscrollDirection, CompressionMode, CompressionResult, DetectedLink, DeviceAttributesConfig,
    FormatKind, GestureGeometry, GhosttyEngine, GridAnchor, MemoryUsage, MouseButton,
    ProgressState, ScrollbarInfo, TerminalEvent, ViewportBuffer,
};
use crate::input::{
    LocalAction, TERMINAL_KEYS, pointer_vt_mods, translate_frame_input_with_keybinds,
};
use crate::render::{
    CellMetrics, PaintOverlay, PaintScratch, SCROLLBAR_MARGIN, ime_caret_rect_xy, paint_terminal,
};
use crate::theme::{TerminalTheme, TerminalThemeName};

#[cfg(feature = "pty")]
use crate::pty::{PtyConfig, PtySession};

/// Drag-selection edge autoscroll tick interval in milliseconds.
const AUTOSCROLL_INTERVAL_MS: u64 = 35;
/// Logical pixels per discrete mouse wheel notch in CPUI (`LINE_SCROLL` in `cpui/src/app/view.rs`).
const WHEEL_NOTCH_PX: f32 = 40.0;

/// Per-frame output returned by [`Terminal::show`] and [`Terminal::show_sized`].
pub struct TerminalResponse<'a> {
    /// Underlying CPUI interaction response (hover, focus, click, layout rect).
    pub response: Response,
    /// Whether the terminal currently holds keyboard focus.
    pub focused: bool,
    /// Whether an attached PTY child is still running (`true` for headless terminals).
    pub alive: bool,
    /// Current terminal width in grid columns.
    pub cols: u16,
    /// Current terminal height in grid rows.
    pub rows: u16,
    /// True when `libghostty-vt` marks the cursor as resting inside a password input field.
    pub password_input: bool,
    /// True when the cursor rests inside an OSC 133 semantic shell prompt.
    pub at_prompt: bool,
    /// Latest window title change emitted this frame (OSC 0 / OSC 2), if any.
    pub title_changed: Option<&'a str>,
    /// Latest working directory change emitted this frame (OSC 7 / 9 / 1337), if any.
    pub pwd_changed: Option<&'a str>,
    /// True if a bell (`0x07`) rang this frame.
    pub bell: bool,
    /// Clipboard text requested by the terminal program (OSC 52 write), already copied via CPUI.
    pub clipboard_write: Option<&'a str>,
    /// Clipboard location requested by an OSC 52 `?` read query (when enabled in config).
    pub clipboard_read: Option<&'a str>,
    /// Desktop notification emitted this frame (`(title, body)`).
    pub notification: Option<(&'a str, &'a str)>,
    /// Taskbar/command progress report emitted this frame (OSC 9;4).
    pub progress: Option<(ProgressState, Option<u8>)>,
    /// Hyperlink or `path:line[:col]` clicked with Cmd/Ctrl+click this frame.
    pub link_clicked: Option<DetectedLink>,
    /// All [`TerminalEvent`] items generated while draining VT output this frame.
    pub events: &'a [TerminalEvent],
    /// Outbound bytes encoded from keyboard/mouse/paste/query replies this frame.
    ///
    /// When a [`PtySession`] is attached, these bytes have already been queued to the PTY.
    /// For headless/remote transports (SSH, WebSocket, custom PTY), forward this slice directly.
    pub outbound: &'a [u8],
}

impl TerminalResponse<'_> {
    /// Returns the terminal widget's layout rectangle from the previous layout pass.
    #[inline]
    pub fn rect(&self) -> Rect {
        self.response.rect()
    }
}

/// Shared lazy cursor-blink timer so focused blinking terminals wake CPUI at ~2 Hz instead of
/// spinning at 60-120 Hz via `ui.request_repaint()`.
struct BlinkTarget {
    active: AtomicBool,
    /// Deadline in nanoseconds relative to `BlinkScheduler::epoch` (`0` = none).
    deadline_ns: AtomicU64,
    waker: Mutex<Option<Waker>>,
}

struct BlinkScheduler {
    epoch: Instant,
    targets: Mutex<Vec<Weak<BlinkTarget>>>,
    notify: Condvar,
}

impl BlinkScheduler {
    fn global() -> &'static BlinkScheduler {
        static SCHEDULER: OnceLock<BlinkScheduler> = OnceLock::new();
        SCHEDULER.get_or_init(|| {
            let sched = BlinkScheduler {
                epoch: Instant::now(),
                targets: Mutex::new(Vec::new()),
                notify: Condvar::new(),
            };
            let _ = thread::Builder::new()
                .name(String::from("cpui-ghostty-blink"))
                .stack_size(64 * 1024)
                .spawn(Self::run_loop);
            sched
        })
    }

    fn register(target: &Arc<BlinkTarget>) {
        let sched = Self::global();
        let mut list = sched.targets.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|w| w.strong_count() > 0);
        list.push(Arc::downgrade(target));
        sched.notify.notify_one();
    }

    fn wake_loop() {
        if let Some(sched) = Self::try_global() {
            sched.notify.notify_one();
        }
    }

    fn try_global() -> Option<&'static BlinkScheduler> {
        // Only wake if already initialized.
        Some(Self::global())
    }

    fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
    }

    fn run_loop() {
        let sched = Self::global();
        loop {
            let mut list = sched.targets.lock().unwrap_or_else(|e| e.into_inner());
            let now = sched.now_ns();
            let mut next_wait_ns: Option<u64> = None;

            list.retain(|weak| {
                let Some(t) = weak.upgrade() else {
                    return false;
                };
                if !t.active.load(Ordering::Acquire) {
                    return true;
                }
                let deadline = t.deadline_ns.load(Ordering::Acquire);
                if deadline == 0 {
                    return true;
                }
                if now >= deadline {
                    t.deadline_ns.store(0, Ordering::Release);
                    if let Ok(guard) = t.waker.try_lock()
                        && let Some(waker) = guard.as_ref()
                    {
                        waker.wake();
                    }
                } else {
                    let rem = deadline - now;
                    next_wait_ns = Some(next_wait_ns.map_or(rem, |cur| cur.min(rem)));
                }
                true
            });

            match next_wait_ns {
                Some(ns) => {
                    let dur = Duration::from_nanos(ns.clamp(1_000_000, 2_000_000_000));
                    drop(sched.notify.wait_timeout(list, dur).unwrap_or_else(|e| e.into_inner()));
                }
                None => {
                    drop(sched.notify.wait(list).unwrap_or_else(|e| e.into_inner()));
                }
            }
        }
    }
}

/// First-class Ghostty terminal component for [`cpui`].
pub struct Terminal {
    tag: u32,
    config: TerminalConfig,
    base_font_size: f32,
    engine: GhosttyEngine,
    #[cfg(feature = "pty")]
    pty: Option<PtySession>,
    #[cfg(feature = "pty")]
    waker_attached: bool,
    metrics: CellMetrics,
    paint_scratch: PaintScratch,
    pty_rx_scratch: Vec<u8>,
    outbound: Vec<u8>,
    pending_outbound: Vec<u8>,
    frame_events: Vec<TerminalEvent>,
    pending_events: Vec<TerminalEvent>,
    /// Tracks CPUI theme fingerprint to avoid rebuilding theme every frame.
    theme_fingerprint: Option<(bool, Color, Color, Color)>,
    config_revision: u64,
    was_focused: bool,
    reclaim_tab_focus: bool,
    reclaim_terminal_focus: bool,
    /// Cursor blink phase anchored to the last input/focus event.
    blink_epoch_ms: u64,
    cursor_blink_on: bool,
    blink_target: Option<Arc<BlinkTarget>>,
    /// Active IME preedit mirrored only when changed (zero alloc when unchanged).
    preedit: String,
    preedit_cursor: Option<(usize, usize)>,
    preedit_rev: u64,
    /// Native selection gesture & edge autoscroll tracking.
    drag_active: bool,
    drag_rect: bool,
    press_click_count: u8,
    press_cell: Option<(u16, u16)>,
    last_drag_pos: Option<(f32, f32)>,
    autoscroll_dir: AutoscrollDirection,
    last_autoscroll_ms: u64,
    last_motion_cell: Option<(u16, u16)>,
    /// Fractional wheel scroll accumulators in logical pixels.
    scroll_accum_px: f32,
    scroll_accum_x_px: f32,
    /// Overlay scrollbar drag state (`grab_offset_y`).
    scrollbar_drag_grab: Option<f32>,
    scrollbar_hovered: bool,
    /// Cached Cmd/Ctrl+hovered link.
    hovered_link: Option<DetectedLink>,
    hovered_link_key: Option<(u16, u16, u64)>,
    hovered_link_rev: u64,
    /// Visual bell flash state (0 when inactive).
    visual_bell_until_ms: u64,
    visual_bell_alpha: f32,
    visual_bell_bucket: u8,
    /// Mouse-hide-while-typing and file-hover states.
    mouse_hidden_for_typing: bool,
    last_pointer_pos: Option<(f32, f32)>,
    last_rect: Rect,
    file_hover: bool,
    /// Built-in floating search bar state (zero UI cost when `search_open == false`).
    search_open: bool,
    search_query: String,
    search_last_applied: String,
    search_matches: (usize, Option<usize>),
    search_focus_requested: bool,
    /// Cell right-clicked for the built-in context menu.
    context_menu_cell: Option<(u16, u16)>,
    /// Tracks whether `App::paint` measured metrics differing from the estimate on frame 1.
    metrics_changed_in_paint: bool,
}

impl Terminal {
    /// Creates a headless Ghostty terminal with no attached PTY (feed bytes with [`Self::feed`],
    /// read encoded user input from [`TerminalResponse::outbound`]).
    pub fn new(config: TerminalConfig) -> Self {
        let base_font_size = config.font_size;
        let initial_theme = resolve_initial_theme(&config);
        let metrics = CellMetrics::estimate(&config);
        let engine = GhosttyEngine::new(&config, initial_theme);
        Self {
            tag: 0,
            config,
            base_font_size,
            engine,
            #[cfg(feature = "pty")]
            pty: None,
            #[cfg(feature = "pty")]
            waker_attached: false,
            metrics,
            paint_scratch: PaintScratch::default(),
            pty_rx_scratch: Vec::new(),
            outbound: Vec::with_capacity(64),
            pending_outbound: Vec::new(),
            frame_events: Vec::new(),
            pending_events: Vec::new(),
            theme_fingerprint: None,
            config_revision: 1,
            was_focused: false,
            reclaim_tab_focus: false,
            reclaim_terminal_focus: false,
            blink_epoch_ms: 0,
            cursor_blink_on: true,
            blink_target: None,
            preedit: String::new(),
            preedit_cursor: None,
            preedit_rev: 0,
            drag_active: false,
            drag_rect: false,
            press_click_count: 0,
            press_cell: None,
            last_drag_pos: None,
            autoscroll_dir: AutoscrollDirection::None,
            last_autoscroll_ms: 0,
            last_motion_cell: None,
            scroll_accum_px: 0.0,
            scroll_accum_x_px: 0.0,
            scrollbar_drag_grab: None,
            scrollbar_hovered: false,
            hovered_link: None,
            hovered_link_key: None,
            hovered_link_rev: 0,
            visual_bell_until_ms: 0,
            visual_bell_alpha: 0.0,
            visual_bell_bucket: 0,
            mouse_hidden_for_typing: false,
            last_pointer_pos: None,
            last_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            file_hover: false,
            search_open: false,
            search_query: String::new(),
            search_last_applied: String::new(),
            search_matches: (0, None),
            search_focus_requested: false,
            context_menu_cell: None,
            metrics_changed_in_paint: false,
        }
    }

    /// Creates a terminal and spawns a local pseudo-terminal process described by `pty_config`.
    ///
    /// # Errors
    ///
    /// Returns an error string if the PTY or child process cannot be spawned.
    #[cfg(feature = "pty")]
    pub fn spawn(config: TerminalConfig, mut pty_config: PtyConfig) -> Result<Self, String> {
        pty_config.cols = config.initial_cols.max(1);
        pty_config.rows = config.initial_rows.max(1);
        pty_config.max_pending_bytes = config.pty_pending_max_bytes.max(16 * 1024);
        let pty = PtySession::spawn(&pty_config)?;
        let mut term = Self::new(config);
        term.pty = Some(pty);
        Ok(term)
    }

    /// Convenience constructor spawning the user's default login shell with `config`.
    ///
    /// # Errors
    ///
    /// Returns an error string if the PTY or shell cannot be spawned.
    #[cfg(feature = "pty")]
    pub fn spawn_shell(config: TerminalConfig) -> Result<Self, String> {
        Self::spawn(config, PtyConfig::shell())
    }

    /// Assigns the custom paint `tag` passed to [`cpui::App::paint`].
    ///
    /// Give distinct tags to sibling terminals in multi-pane / tabbed interfaces.
    #[must_use]
    pub fn with_tag(mut self, tag: u32) -> Self {
        self.tag = tag;
        self
    }

    /// Returns this terminal's [`cpui::App::paint`] tag.
    #[inline]
    pub const fn tag(&self) -> u32 {
        self.tag
    }

    /// Returns a read-only reference to the underlying [`GhosttyEngine`].
    #[inline]
    pub fn engine(&self) -> &GhosttyEngine {
        &self.engine
    }

    /// Returns a mutable reference to the underlying [`GhosttyEngine`].
    #[inline]
    pub fn engine_mut(&mut self) -> &mut GhosttyEngine {
        &mut self.engine
    }

    /// Returns the active [`TerminalConfig`].
    #[inline]
    pub fn config(&self) -> &TerminalConfig {
        &self.config
    }

    /// Returns the currently active resolved [`TerminalTheme`].
    #[inline]
    pub fn theme(&self) -> &TerminalTheme {
        self.engine.theme()
    }

    /// Returns the currently measured [`CellMetrics`].
    #[inline]
    pub const fn metrics(&self) -> CellMetrics {
        self.metrics
    }

    /// Feeds raw VT/ANSI output bytes into the terminal (useful for headless, SSH, or log views).
    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let ev_start = self.pending_events.len();
        self.engine.feed(bytes, &mut self.pending_events);
        for ev in &self.pending_events[ev_start..] {
            if let TerminalEvent::PtyWrite(reply) = ev {
                self.pending_outbound.extend_from_slice(reply);
                #[cfg(feature = "pty")]
                if let Some(pty) = self.pty.as_ref() {
                    pty.write(reply);
                }
            }
        }
        let _ = self.engine.sync_viewport();
    }

    /// Sends raw input bytes directly to the attached PTY (or queues them in outbound bytes).
    pub fn write_input(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.config.scroll_to_bottom_on_input {
            self.engine.scroll_to_bottom();
        }
        self.pending_outbound.extend_from_slice(bytes);
        #[cfg(feature = "pty")]
        if let Some(pty) = self.pty.as_ref() {
            pty.write(bytes);
        }
    }

    /// Pastes `text` into the terminal, sanitizing control bytes and honoring bracketed paste mode.
    pub fn paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let start = self.pending_outbound.len();
        self.engine.encode_paste(text, &mut self.pending_outbound);
        let len = self.pending_outbound.len();
        if len > start {
            if self.config.scroll_to_bottom_on_input {
                self.engine.scroll_to_bottom();
            }
            #[cfg(feature = "pty")]
            if let Some(pty) = self.pty.as_ref() {
                pty.write(&self.pending_outbound[start..len]);
            }
        }
    }

    /// Switches to a built-in theme preset immediately (emitting a DEC 2031 color-scheme report if
    /// dark/light polarity changed while mode 2031 is active).
    pub fn set_theme_preset(&mut self, preset: TerminalThemeName, dark: bool) {
        self.config.theme = ThemeSource::Preset(preset);
        self.theme_fingerprint = None;
        let start = self.pending_outbound.len();
        self.engine.set_theme_with_report(
            TerminalTheme::from_name(preset, dark),
            &mut self.pending_outbound,
        );
        self.flush_pending_outbound_range(start);
        self.bump_config_rev();
    }

    /// Switches to a custom [`TerminalTheme`] immediately (emitting a DEC 2031 color-scheme report
    /// if dark/light polarity changed while mode 2031 is active).
    pub fn set_custom_theme(&mut self, theme: TerminalTheme) {
        self.config.theme = ThemeSource::Custom(Box::new(theme.clone()));
        self.theme_fingerprint = None;
        let start = self.pending_outbound.len();
        self.engine.set_theme_with_report(theme, &mut self.pending_outbound);
        self.flush_pending_outbound_range(start);
        self.bump_config_rev();
    }

    /// Installs an adaptive pair of light and dark [`TerminalTheme`] palettes that automatically
    /// switch with CPUI's theme polarity (matching Ghostty's `theme = dark:...,light:...`).
    pub fn set_adaptive_theme(&mut self, light: TerminalTheme, dark: TerminalTheme) {
        self.config.theme = ThemeSource::Adaptive { light: Box::new(light), dark: Box::new(dark) };
        self.theme_fingerprint = None;
        self.bump_config_rev();
    }

    /// Hot-reloads Ghostty `key = value` configuration overrides onto this live terminal
    /// (updating theme, font size/line-height, cursor style/blink, contrast, clipboard policy,
    /// word boundaries, Option-as-Alt, keybinds, and Kitty storage limit immediately).
    pub fn apply_ghostty_config_str(&mut self, input: &str) {
        let prev_font = (self.config.font_size, self.config.line_height);
        self.config.apply_ghostty_str(input);
        self.base_font_size = self.config.font_size;
        if (self.config.font_size - prev_font.0).abs() > 0.01
            || (self.config.line_height - prev_font.1).abs() > 0.01
        {
            self.metrics.measured = false;
        }
        self.engine.set_default_cursor_style(self.config.cursor_style, self.config.cursor_blink);
        self.engine.set_clipboard_write_allowed(self.config.clipboard_write_allowed);
        self.engine.set_clipboard_read_allowed(self.config.clipboard_read_allowed);
        self.engine.set_option_as_alt(self.config.option_as_alt);
        self.engine.set_word_boundary_chars(self.config.selection_word_chars.as_deref());
        self.engine.set_xtversion(self.config.xtversion.clone());
        let _ = self.engine.set_terminfo_name(self.config.terminfo_name.as_deref());
        let _ = self.engine.set_glyph_protocol_enabled(self.config.glyph_protocol_enabled);
        let _ = self.engine.set_render_overscan(
            self.config.render_overscan_rows,
            self.config.render_overscan_rows,
        );
        #[cfg(feature = "kitty-graphics")]
        self.engine.set_kitty_storage_limit(self.config.kitty_storage_limit_bytes);

        let dark_hint = self.engine.theme().background.is_dark();
        let next_theme = match &self.config.theme {
            ThemeSource::Preset(name) => TerminalTheme::from_name(*name, dark_hint),
            ThemeSource::Custom(t) => (**t).clone(),
            ThemeSource::Adaptive { light, dark } => {
                if dark_hint {
                    (**dark).clone()
                } else {
                    (**light).clone()
                }
            }
            ThemeSource::FollowCpui => TerminalTheme::from_name(TerminalThemeName::Auto, dark_hint),
        };
        self.theme_fingerprint = None;
        let start = self.pending_outbound.len();
        self.engine.set_theme_with_report(next_theme, &mut self.pending_outbound);
        self.flush_pending_outbound_range(start);
        self.bump_config_rev();
    }

    /// Updates the terminal font size in logical pixels (`6.0..=96.0`) and invalidates cached cell
    /// metrics.
    pub fn set_font_size(&mut self, size: f32) {
        let clamped = size.clamp(6.0, 96.0);
        if (self.config.font_size - clamped).abs() < 0.01 {
            return;
        }
        self.config.font_size = clamped;
        self.metrics.measured = false;
        self.bump_config_rev();
    }

    /// Updates the minimum WCAG 2.1 contrast ratio (`1.0` disables; `4.5` enforces WCAG AA).
    pub fn set_minimum_contrast(&mut self, min_contrast: f32) {
        let clamped = min_contrast.clamp(1.0, 21.0);
        if (self.config.minimum_contrast - clamped).abs() < 0.01 {
            return;
        }
        self.config.minimum_contrast = clamped;
        self.bump_config_rev();
    }

    /// Updates the default cursor style and blink setting.
    pub fn set_cursor_style(&mut self, style: CursorStyle, blink: bool) {
        self.config.cursor_style = style;
        self.config.cursor_blink = blink;
        self.engine.set_default_cursor_style(style, blink);
        self.bump_config_rev();
    }

    /// Searches scrollback and active screen for `query`, returning `(total_matches, active_index)`.
    pub fn search(&mut self, query: &str) -> (usize, Option<usize>) {
        self.engine.search(query)
    }

    /// Advances to the next search match.
    pub fn find_next(&mut self) -> Option<usize> {
        self.engine.find_next()
    }

    /// Moves to the previous search match.
    pub fn find_prev(&mut self) -> Option<usize> {
        self.engine.find_prev()
    }

    /// Clears the active search query and highlights.
    pub fn clear_search(&mut self) {
        self.engine.clear_search();
    }

    /// Scrolls the viewport by `delta` rows (negative up into scrollback, positive down).
    pub fn scroll_lines(&mut self, delta: i32) {
        self.engine.scroll_lines(delta);
    }

    /// Opens the built-in floating search bar and focuses its input box on the next frame.
    pub fn open_search(&mut self) {
        self.search_open = true;
        self.search_focus_requested = true;
    }

    /// Closes the built-in floating search bar and clears search highlights.
    pub fn close_search(&mut self) {
        if self.search_open {
            self.search_open = false;
            self.search_focus_requested = false;
            self.search_last_applied.clear();
            self.search_matches = (0, None);
            self.engine.clear_search();
            self.reclaim_terminal_focus = true;
        }
    }

    /// Returns `true` when the built-in floating search bar is currently visible.
    #[inline]
    pub const fn is_search_open(&self) -> bool {
        self.search_open
    }

    /// Replies to an OSC 52 `?` clipboard read query by encoding `text` for `location` (e.g.
    /// `"c"` or `"p"`) and writing the OSC 52 response straight to the PTY / outbound queue.
    pub fn reply_clipboard_read(&mut self, location: &str, text: &str) {
        let reply = self.engine.encode_clipboard_read_reply_for(location, text);
        self.pending_outbound.extend_from_slice(&reply);
        #[cfg(feature = "pty")]
        if let Some(pty) = self.pty.as_ref() {
            pty.write(&reply);
        }
    }

    /// Feeds VT bytes until the parser reaches a clean ground boundary, returning the consumed
    /// byte count if an early ground boundary was hit (`None` if all bytes were consumed).
    pub fn feed_until_ground(&mut self, bytes: &[u8]) -> Option<usize> {
        if bytes.is_empty() {
            return None;
        }
        let ev_start = self.pending_events.len();
        let stopped = self.engine.feed_until_ground(bytes, &mut self.pending_events);
        for ev in &self.pending_events[ev_start..] {
            if let TerminalEvent::PtyWrite(reply) = ev {
                self.pending_outbound.extend_from_slice(reply);
                #[cfg(feature = "pty")]
                if let Some(pty) = self.pty.as_ref() {
                    pty.write(reply);
                }
            }
        }
        let _ = self.engine.sync_viewport();
        stopped
    }

    /// Configures off-viewport overscan rows tracked by `libghostty-vt`'s `RenderState`.
    pub fn set_render_overscan(&mut self, top: u16, bottom: u16) -> bool {
        self.config.render_overscan_rows = top.max(bottom);
        self.engine.set_render_overscan(top, bottom)
    }

    /// Configures custom DA1/DA2/DA3 device attributes (`None` restores `libghostty-vt` defaults).
    pub fn set_device_attributes(&mut self, attrs: Option<DeviceAttributesConfig>) {
        self.engine.set_device_attributes(attrs);
    }

    /// Configures the `XTVERSION` (`CSI > q`) response string (`None` restores the crate default).
    pub fn set_xtversion(&mut self, version: Option<String>) {
        self.config.xtversion = version.clone();
        self.engine.set_xtversion(version);
    }

    /// Configures the terminfo name used for `XTGETTCAP` queries.
    pub fn set_terminfo_name(&mut self, name: Option<&str>) -> bool {
        self.config.terminfo_name = name.map(ToOwned::to_owned);
        self.engine.set_terminfo_name(name)
    }

    /// Enables or disables `libghostty-vt`'s custom glyph protocol.
    pub fn set_glyph_protocol_enabled(&mut self, enabled: bool) -> bool {
        self.config.glyph_protocol_enabled = enabled;
        self.engine.set_glyph_protocol_enabled(enabled)
    }

    /// Sets the default reset state of an arbitrary DEC private mode number (`CSI ? <mode>`).
    pub fn set_dec_mode_default(&mut self, mode: u16, value: bool) -> bool {
        self.engine.set_dec_mode_default(mode, value)
    }

    /// Creates a scrollback- and reflow-stable [`GridAnchor`] tracking viewport cell `(col, row)`.
    pub fn track_viewport_cell(&self, col: u16, row: u16) -> Option<GridAnchor> {
        self.engine.track_viewport_cell(col, row)
    }

    /// Resolves a tracked [`GridAnchor`] back to its current 0-based viewport `(col, row)`.
    pub fn resolve_anchor_viewport(&self, anchor: &GridAnchor) -> Option<(u16, u16)> {
        self.engine.resolve_anchor_viewport(anchor)
    }

    /// Resolves a tracked [`GridAnchor`] back to its absolute 0-based screen `(col, row)`.
    pub fn resolve_anchor_screen(&self, anchor: &GridAnchor) -> Option<(u16, usize)> {
        self.engine.resolve_anchor_screen(anchor)
    }

    /// Extends the active selection to viewport cell `(col, row)` (as on `Shift+Click`).
    pub fn extend_selection_to(&mut self, col: u16, row: u16) -> bool {
        self.engine.extend_selection_to(col, row)
    }

    /// Scrolls the viewport to the oldest retained line in scrollback.
    pub fn scroll_to_top(&mut self) {
        self.engine.scroll_to_top();
    }

    /// Pins the viewport back to the live bottom.
    pub fn scroll_to_bottom(&mut self) {
        self.engine.scroll_to_bottom();
    }

    /// Jumps upward to the previous OSC 133 shell prompt.
    pub fn jump_to_prev_prompt(&mut self) -> bool {
        self.engine.jump_to_prev_prompt()
    }

    /// Jumps downward to the next OSC 133 shell prompt.
    pub fn jump_to_next_prompt(&mut self) -> bool {
        self.engine.jump_to_next_prompt()
    }

    /// Selects a cell range between two 0-based viewport coordinates (optionally rectangular).
    pub fn select_range(
        &mut self,
        start_col: u16,
        start_row: u16,
        end_col: u16,
        end_row: u16,
        rectangle: bool,
    ) {
        self.engine.select_range(start_col, start_row, end_col, end_row, rectangle);
    }

    /// Selects the OSC 133 command output block containing viewport cell `(col, row)`.
    pub fn select_output(&mut self, col: u16, row: u16) -> bool {
        self.engine.select_output(col, row)
    }

    /// Selects all content across scrollback and the active screen.
    pub fn select_all(&mut self) {
        self.engine.select_all();
    }

    /// Clears any active selection.
    pub fn clear_selection(&mut self) {
        self.engine.clear_selection();
    }

    /// Returns the plain text of the active selection, if any.
    pub fn selection_text(&self) -> Option<String> {
        self.engine.selection_text()
    }

    /// Formats the active selection as plain text, VT escape sequences, or HTML.
    pub fn format_selection(&self, format: FormatKind, unwrap: bool) -> Option<String> {
        self.engine.format_selection(format, unwrap)
    }

    /// Formats the terminal buffer as plain text, VT escape sequences, or HTML.
    pub fn format_screen(&self, format: FormatKind, unwrap: bool) -> String {
        self.engine.format_screen(format, unwrap)
    }

    /// Returns unfinished VT parser continuation bytes recorded by `libghostty-vt`.
    pub fn continuation(&self) -> Vec<u8> {
        self.engine.continuation()
    }

    /// Runs `libghostty-vt` scrollback page compression (`Incremental` or `Full`).
    pub fn compress(&mut self, mode: CompressionMode) -> CompressionResult {
        self.engine.compress(mode)
    }

    /// Forces an active DEC 2026 synchronized output hold to release immediately.
    pub fn release_render_hold(&mut self) -> bool {
        self.engine.release_render_hold()
    }

    /// Returns `true` when `libghostty-vt` classifies the cursor as inside a password input field.
    #[inline]
    pub fn is_password_input(&self) -> bool {
        self.engine.is_password_input()
    }

    /// Returns `true` when the cursor sits inside an OSC 133 shell prompt region.
    #[inline]
    pub fn is_cursor_at_prompt(&self) -> bool {
        self.engine.is_cursor_at_prompt()
    }

    /// Queries an arbitrary DEC private mode number (`CSI ? <mode> h/l`).
    #[inline]
    pub fn dec_mode(&self, mode: u16) -> bool {
        self.engine.dec_mode(mode)
    }

    /// Sets or resets an arbitrary DEC private mode number (`CSI ? <mode> h/l`).
    pub fn set_dec_mode(&mut self, mode: u16, value: bool) -> bool {
        self.engine.set_dec_mode(mode, value)
    }

    /// Clears retained scrollback history.
    pub fn clear_scrollback(&mut self) {
        self.engine.clear_scrollback();
    }

    /// Resets the terminal state (RIS).
    pub fn reset(&mut self) {
        self.engine.reset();
    }

    /// Captures a CRC-protected binary snapshot of the terminal state.
    pub fn snapshot(&self) -> Vec<u8> {
        self.engine.snapshot()
    }

    /// Restores terminal state from a binary snapshot.
    pub fn restore_snapshot(&mut self, bytes: &[u8]) -> bool {
        self.engine.restore_snapshot(bytes)
    }

    /// Restores terminal state progressively from a binary snapshot, reporting page progress.
    pub fn restore_snapshot_with_progress(
        &mut self,
        bytes: &[u8],
        on_progress: impl FnMut(u64, Option<u64>),
    ) -> bool {
        self.engine.restore_snapshot_with_progress(bytes, on_progress)
    }

    /// Returns current scrollbar geometry.
    pub fn scrollbar(&self) -> ScrollbarInfo {
        self.engine.scrollbar()
    }

    /// Returns `true` if the attached PTY process is still alive (always `true` when headless).
    pub fn is_alive(&self) -> bool {
        #[cfg(feature = "pty")]
        if let Some(pty) = self.pty.as_ref() {
            return pty.is_alive();
        }
        true
    }

    /// Returns the attached PTY child's exit code once terminated, if any.
    #[cfg(feature = "pty")]
    pub fn exit_code(&self) -> Option<u32> {
        self.pty.as_ref().and_then(PtySession::exit_code)
    }

    /// Terminates any attached PTY process.
    #[cfg(feature = "pty")]
    pub fn kill(&mut self) {
        if let Some(pty) = self.pty.as_mut() {
            pty.kill();
        }
    }

    /// Returns a diagnostic breakdown of retained heap memory.
    pub fn memory_usage(&self) -> MemoryUsage {
        let mut usage = self.engine.memory_usage();
        usage.scratch_bytes += self.paint_scratch.heap_bytes()
            + self.pty_rx_scratch.capacity()
            + self.outbound.capacity()
            + self.pending_outbound.capacity()
            + (self.frame_events.capacity() + self.pending_events.capacity())
                * std::mem::size_of::<TerminalEvent>()
            + self.preedit.capacity();
        usage
    }

    /// Shrinks internal scratch buffers and evicts inactive image caches to minimize resident
    /// memory (for example when a terminal tab moves to the background).
    pub fn shrink_to_fit(&mut self) {
        self.engine.shrink_to_fit();
        self.paint_scratch.shrink_to_fit();
        self.pty_rx_scratch.clear();
        self.pty_rx_scratch.shrink_to_fit();
        self.outbound.clear();
        self.outbound.shrink_to_fit();
        self.pending_outbound.clear();
        self.pending_outbound.shrink_to_fit();
        self.frame_events.clear();
        self.frame_events.shrink_to_fit();
        self.pending_events.clear();
        self.pending_events.shrink_to_fit();
        if self.preedit.is_empty() {
            self.preedit.shrink_to_fit();
        }
    }

    /// Declares this terminal filling its parent container (`Sizing::FILL` × `Sizing::FILL`).
    ///
    /// Call this inside [`cpui::App::ui`], and pair it with [`Self::paint`] or [`Self::paint_if`]
    /// inside [`cpui::App::paint`].
    pub fn show(&mut self, ui: &mut Ui<'_>) -> TerminalResponse<'_> {
        self.show_sized(ui, Sizing::FILL, Sizing::FILL)
    }

    /// Declares this terminal with explicit CPUI `width` and `height` sizing.
    pub fn show_sized(
        &mut self,
        ui: &mut Ui<'_>,
        width: impl Into<Sizing>,
        height: impl Into<Sizing>,
    ) -> TerminalResponse<'_> {
        let now_ms = ui.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

        // 1. Sync automatic theme adaptation with zero allocation when unchanged.
        self.sync_theme_from_ui(ui);

        // 2. Attach CPUI's Waker to the PTY once so background PTY reads wake the event loop.
        #[cfg(feature = "pty")]
        if !self.waker_attached
            && let Some(pty) = self.pty.as_ref()
        {
            pty.set_waker(ui.waker());
            self.waker_attached = true;
        }

        // 3. Deliver events/outbound queued by `feed()`/`write_input()` and drain any PTY bytes.
        self.frame_events.clear();
        std::mem::swap(&mut self.frame_events, &mut self.pending_events);
        self.outbound.clear();
        std::mem::swap(&mut self.outbound, &mut self.pending_outbound);
        #[cfg(feature = "pty")]
        if let Some(pty) = self.pty.as_ref()
            && pty.has_pending()
            && pty.drain_into(&mut self.pty_rx_scratch)
        {
            let ev_start = self.frame_events.len();
            self.engine.feed(&self.pty_rx_scratch, &mut self.frame_events);
            self.forward_frame_pty_replies(ev_start);
            if self.pty_rx_scratch.capacity() > self.config.pty_pending_max_bytes {
                self.pty_rx_scratch.clear();
                self.pty_rx_scratch.shrink_to(self.config.pty_pending_max_bytes);
            }
        }

        // 4. Enforce DEC 2026 render-hold timeout, advance playing Kitty animations, and sync
        // viewport snapshot before declaring custom revision & IME caret.
        let hold_rem_ms = self.engine.update_render_hold_clock(now_ms);
        #[cfg(feature = "kitty-graphics")]
        let kitty_anim_rem_ms = if self.engine.has_native_kitty_graphics() {
            self.engine.tick_kitty_animations(now_ms)
        } else {
            None
        };
        #[cfg(not(feature = "kitty-graphics"))]
        let kitty_anim_rem_ms: Option<u64> = None;

        let _ = self.engine.sync_viewport();

        let allow_ime = !(self.config.protect_password_input && self.engine.is_password_input());

        // Mirror IME preedit before computing `ime_caret` and `paint_rev` so preedit-only frames
        // (which CPUI runs in a single pass) damage and paint immediately with zero extra latency.
        {
            let input = ui.input();
            if self.was_focused && allow_ime {
                if self.preedit != input.preedit || self.preedit_cursor != input.preedit_cursor {
                    self.preedit.clear();
                    self.preedit.push_str(&input.preedit);
                    self.preedit_cursor = input.preedit_cursor;
                    self.preedit_rev = self.preedit_rev.wrapping_add(1);
                }
            } else if !self.preedit.is_empty() {
                self.preedit.clear();
                self.preedit_cursor = None;
                self.preedit_rev = self.preedit_rev.wrapping_add(1);
            }
        }

        // Update blink phase and visual bell decay (zero allocations).
        self.update_blink_phase(now_ms);
        if self.config.visual_bell
            && self.frame_events.iter().any(|e| matches!(e, TerminalEvent::Bell))
        {
            self.visual_bell_until_ms =
                now_ms.saturating_add(self.config.visual_bell_duration_ms.max(40));
        }
        let bell_rem_ms = self.update_visual_bell(now_ms);

        let (pad_x, pad_y) = self.config.effective_padding();
        let ime_caret = if allow_ime {
            ime_caret_rect_xy(
                self.engine.viewport(),
                pad_x,
                pad_y,
                self.metrics,
                &self.preedit,
                self.preedit_cursor.map(|(s, e)| s..e),
            )
        } else {
            None
        };

        // Update file-hover state before `paint_revision` so drop highlights render with zero
        // frame latency when dragging files over the terminal.
        {
            let input = ui.input();
            self.file_hover = input.file_hover
                && input.pointer.is_some_and(|(px, py)| self.last_rect.contains(px, py));
        }

        let paint_rev = self.paint_revision();
        let font_kind = self.config.font_kind;
        let font_size = self.config.font_size;
        let metrics_measured = self.metrics.measured;
        let is_opaque = self.config.background_opacity >= 0.999;
        let mut measured_cell_w = 0.0f32;
        let mut search_bar_action: Option<SearchBarAction> = None;
        let search_visible = self.search_open && self.config.built_in_search_bar;
        let search_focus_req = self.search_focus_requested;
        self.search_focus_requested = false;

        // 5. Place stacked Custom (direct Frame painter) + zero-command Canvas (focus/IME/AccessKit)
        //    + optional floating search bar (zero UI cost when closed).
        let response = ui.stack().w(width).h(height).children(|ui| {
            {
                let mut area = ui.custom_area(self.tag, Sizing::FILL, Sizing::FILL);
                area = area.revision(paint_rev);
                if is_opaque {
                    area = area.opaque();
                }
                drop(area);
            }
            let mut canvas = ui
                .canvas(Sizing::FILL, Sizing::FILL)
                .keys(TERMINAL_KEYS)
                .aria_role(Role::Terminal)
                .aria_label(&self.config.aria_label);
            if allow_ime {
                canvas = canvas.ime();
            }
            let canvas_resp = canvas.paint(|p| {
                if !metrics_measured {
                    measured_cell_w = p.measure(Font::new(font_kind, font_size), "0");
                }
                if let Some(caret) = ime_caret {
                    p.ime_caret(caret);
                }
            });
            if search_visible {
                search_bar_action = self.show_search_bar(ui, search_focus_req);
            }
            canvas_resp
        });

        // Apply floating search bar interactions (live query, Prev/Next, Escape/Close).
        if search_visible {
            if self.search_query != self.search_last_applied {
                self.search_last_applied.clear();
                self.search_last_applied.push_str(&self.search_query);
                self.search_matches = self.engine.search(&self.search_query);
            }
            if let Some(act) = search_bar_action {
                match act {
                    SearchBarAction::Next => {
                        let idx = self.engine.find_next();
                        self.search_matches.1 = idx;
                    }
                    SearchBarAction::Prev => {
                        let idx = self.engine.find_prev();
                        self.search_matches.1 = idx;
                    }
                    SearchBarAction::Close => {
                        self.close_search();
                    }
                }
            }
        }

        // Built-in right-click context menu (zero allocations when closed; bypassed when TUI mouse
        // tracking is active unless Shift is held).
        if self.config.built_in_context_menu
            && (!self.engine.is_mouse_tracking() || ui.input().shift)
        {
            if ui.input().secondary
                && response.hovered()
                && let Some(pos) = ui.input().pointer
            {
                self.context_menu_cell = Some(self.metrics.cell_at_xy(
                    response.rect(),
                    pad_x,
                    pad_y,
                    self.engine.cols(),
                    self.engine.rows(),
                    pos,
                ));
            }
            self.show_context_menu(ui, &response);
        }

        // Track file-drag hover indicator against current frame bounds.
        self.last_rect = response.rect();
        let now_file_hover = ui.input().file_hover && response.hovered();
        if self.file_hover != now_file_hover {
            self.file_hover = now_file_hover;
        }

        // Update estimated cell width on frame 1 before `App::paint` provides full Metrics.
        if !metrics_measured && measured_cell_w > 0.5 {
            self.metrics.cell_width = measured_cell_w;
        }

        // Reclaim focus on Pass 2 if Tab was captured or search bar was just closed.
        if self.reclaim_tab_focus || self.reclaim_terminal_focus {
            self.reclaim_tab_focus = false;
            self.reclaim_terminal_focus = false;
            ui.focus(&response);
        }

        // If `App::paint` measured exact metrics that changed the grid size, schedule one settle.
        if self.metrics_changed_in_paint {
            self.metrics_changed_in_paint = false;
            ui.request_repaint();
        }

        // 6. Auto-resize grid when widget bounds change (and drain DEC 2048 in-band resize reports).
        let rect = response.rect();
        if rect.w > 1.0 && rect.h > 1.0 {
            let (target_cols, target_rows) = self.metrics.grid_size_xy(rect, pad_x, pad_y);
            let cell_w_px = (self.metrics.cell_width * self.metrics.scale).round().max(1.0) as u32;
            let cell_h_px = (self.metrics.line_height * self.metrics.scale).round().max(1.0) as u32;
            if self.engine.resize(target_cols, target_rows, cell_w_px, cell_h_px) {
                let ev_start = self.frame_events.len();
                self.engine.drain_events(&mut self.frame_events);
                self.forward_frame_pty_replies(ev_start);
                #[cfg(feature = "pty")]
                if let Some(pty) = self.pty.as_mut() {
                    let grid_w_px =
                        (u32::from(target_cols) * cell_w_px).min(u32::from(u16::MAX)) as u16;
                    let grid_h_px =
                        (u32::from(target_rows) * cell_h_px).min(u32::from(u16::MAX)) as u16;
                    pty.resize(target_cols, target_rows, grid_w_px, grid_h_px);
                }
            }
        }

        // 7. Handle focus transition (DEC 1004 focus reporting + blink timer).
        let focused = response.focused();
        if focused != self.was_focused {
            self.was_focused = focused;
            self.blink_epoch_ms = now_ms;
            self.cursor_blink_on = true;
            let start = self.outbound.len();
            self.engine.encode_focus(focused, &mut self.outbound);
            self.flush_outbound_range(start);
        }

        // 8. Handle keyboard, paste, IME commit, and file-drop input while focused.
        if focused {
            self.handle_keyboard_and_ime(ui, now_ms, allow_ime);
        } else if !self.preedit.is_empty() {
            self.preedit.clear();
            self.preedit_cursor = None;
            self.preedit_rev = self.preedit_rev.wrapping_add(1);
        }

        // 9. Handle pointer, native selection gesture + autoscroll, scrollbar drag, horizontal/vertical
        //    wheel scrolling, cursor-click-to-move, and Cmd/Ctrl+click links.
        let link_clicked = self.handle_pointer(ui, &response, now_ms);

        // 10. Re-sync viewport if input/resize/scroll mutated terminal state.
        let _ = self.engine.sync_viewport();
        if self.paint_revision() != paint_rev {
            ui.request_repaint();
        }

        // Run bounded incremental scrollback page compression when unfocused with non-trivial
        // history (O(1) no-op when compression activity is unchanged).
        if self.config.auto_compress_scrollback && !focused && self.engine.scrollback_rows() >= 256
        {
            let _ = self.engine.compress_incremental_if_needed();
        }

        // 11. Schedule unified low-overhead wakeup for blink, DEC 2026 timeout, Kitty animations,
        //     drag autoscroll, or visual bell decay.
        let autoscroll_rem_ms = (self.drag_active
            && self.autoscroll_dir != AutoscrollDirection::None)
            .then_some(AUTOSCROLL_INTERVAL_MS);
        self.sync_wake_timer(
            ui,
            focused,
            hold_rem_ms,
            kitty_anim_rem_ms,
            autoscroll_rem_ms,
            bell_rem_ms,
        );

        // 12. Apply clipboard writes from OSC 52 automatically through CPUI.
        let mut title_changed: Option<&str> = None;
        let mut pwd_changed: Option<&str> = None;
        let mut bell = false;
        let mut clipboard_write: Option<&str> = None;
        let mut clipboard_read: Option<&str> = None;
        let mut notification: Option<(&str, &str)> = None;
        let mut progress: Option<(ProgressState, Option<u8>)> = None;

        for ev in &self.frame_events {
            match ev {
                TerminalEvent::TitleChanged(t) => title_changed = Some(t.as_str()),
                TerminalEvent::PwdChanged(p) => pwd_changed = Some(p.as_str()),
                TerminalEvent::Bell => bell = true,
                TerminalEvent::ClipboardWrite(text) => {
                    ui.copy_text(text);
                    clipboard_write = Some(text.as_str());
                }
                TerminalEvent::ClipboardRead { location } => {
                    clipboard_read = Some(location.as_str());
                }
                TerminalEvent::DesktopNotification { title, body } => {
                    notification = Some((title.as_str(), body.as_str()));
                }
                TerminalEvent::ProgressReport { state, progress: p } => {
                    progress = Some((*state, *p));
                }
                TerminalEvent::PtyWrite(_) | TerminalEvent::RenderHold(_) => {}
            }
        }

        let alive = self.is_alive();
        let cols = self.engine.cols();
        let rows = self.engine.rows();
        let password_input = self.engine.is_password_input();
        let at_prompt = self.engine.is_cursor_at_prompt();

        TerminalResponse {
            response,
            focused,
            alive,
            cols,
            rows,
            password_input,
            at_prompt,
            title_changed,
            pwd_changed,
            bell,
            clipboard_write,
            clipboard_read,
            notification,
            progress,
            link_clicked,
            events: &self.frame_events,
            outbound: &self.outbound,
        }
    }

    /// Paints this terminal directly onto `frame` within `rect` (call from [`cpui::App::paint`]).
    pub fn paint(&mut self, frame: &mut Frame<'_>, rect: Rect) {
        let overlay = PaintOverlay {
            focused: self.was_focused,
            cursor_blink_on: self.cursor_blink_on,
            theme: self.engine.theme(),
            hovered_link: self.hovered_link.as_ref(),
            preedit: &self.preedit,
            preedit_cursor: self.preedit_cursor,
            scrollbar_hovered: self.scrollbar_hovered,
            scrollbar_dragging: self.scrollbar_drag_grab.is_some(),
            visual_bell_alpha: self.visual_bell_alpha,
            file_hover: self.file_hover,
        };
        let measured = paint_terminal(
            &self.engine,
            &self.config,
            frame,
            rect,
            &overlay,
            &mut self.paint_scratch,
        );
        let prev = self.metrics;
        self.metrics = measured;
        if !prev.measured
            || (prev.cell_width - measured.cell_width).abs() > 0.05
            || (prev.line_height - measured.line_height).abs() > 0.05
            || (prev.scale - measured.scale).abs() > 0.01
        {
            let (pad_x, pad_y) = self.config.effective_padding();
            let (new_cols, new_rows) = measured.grid_size_xy(rect, pad_x, pad_y);
            if new_cols != self.engine.cols() || new_rows != self.engine.rows() {
                self.metrics_changed_in_paint = true;
            }
        }
    }

    /// Paints this terminal if `tag == self.tag()`, returning `true` when handled.
    ///
    /// Convenient for multi-terminal apps dispatching inside [`cpui::App::paint`].
    #[inline]
    pub fn paint_if(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) -> bool {
        if tag == self.tag {
            self.paint(frame, rect);
            true
        } else {
            false
        }
    }

    /// Returns a reference to the current reusable [`ViewportBuffer`].
    #[inline]
    pub fn viewport(&self) -> &ViewportBuffer {
        self.engine.viewport()
    }

    fn bump_config_rev(&mut self) {
        self.config_revision = self.config_revision.wrapping_add(1).max(1);
    }

    fn paint_revision(&self) -> u64 {
        let mut h = FnvHasher(0xcbf2_9ce4_8422_2325);
        self.engine.viewport().revision.hash(&mut h);
        self.config_revision.hash(&mut h);
        self.was_focused.hash(&mut h);
        self.cursor_blink_on.hash(&mut h);
        self.preedit_rev.hash(&mut h);
        self.hovered_link_rev.hash(&mut h);
        self.scrollbar_hovered.hash(&mut h);
        self.scrollbar_drag_grab.is_some().hash(&mut h);
        self.visual_bell_bucket.hash(&mut h);
        self.file_hover.hash(&mut h);
        h.finish()
    }

    fn show_search_bar(&mut self, ui: &mut Ui<'_>, autofocus: bool) -> Option<SearchBarAction> {
        let mut action = None;
        let matches = self.search_matches;
        ui.row().w_fill().p(8.0).justify_end().items_start().children(|ui| {
            ui.row()
                .bg_surface()
                .bordered()
                .rounded_md()
                .shadow_sm()
                .px(8.0)
                .py(4.0)
                .gap(4.0)
                .items_center()
                .children(|ui| {
                    let mut input_el = ui
                        .text_input(&mut self.search_query)
                        .small()
                        .w(180.0)
                        .placeholder("Find...");
                    if autofocus {
                        input_el = input_el.autofocus();
                    }
                    let resp = input_el.response();
                    if resp.focused() {
                        if ui.key_pressed(Key::Escape) {
                            action = Some(SearchBarAction::Close);
                        } else if ui.key_pressed(Key::Enter) {
                            action = Some(if ui.input().shift {
                                SearchBarAction::Prev
                            } else {
                                SearchBarAction::Next
                            });
                        }
                    }
                    let badge = match (matches.0, matches.1) {
                        (0, _) => String::from("0"),
                        (total, Some(idx)) => format!("{}/{total}", idx + 1),
                        (total, None) => format!("0/{total}"),
                    };
                    ui.text(badge);
                    if ui.button("▲").ghost().small().clicked() {
                        action = Some(SearchBarAction::Prev);
                    }
                    if ui.button("▼").ghost().small().clicked() {
                        action = Some(SearchBarAction::Next);
                    }
                    if ui.button("×").ghost().small().clicked() {
                        action = Some(SearchBarAction::Close);
                    }
                });
        });
        action
    }

    fn show_context_menu(&mut self, ui: &mut Ui<'_>, response: &Response) {
        let has_sel = self.engine.has_selection();
        let output_cell = self.context_menu_cell.filter(|&(c, r)| self.engine.has_output_at(c, r));
        let chosen = ui.context_menu(response).children(|ui| {
            if has_sel {
                if ui.menu_item("Copy").clicked() {
                    return Some(ContextAction::Copy);
                }
                if ui.menu_item("Copy as HTML").clicked() {
                    return Some(ContextAction::CopyHtml);
                }
                if ui.menu_item("Copy as ANSI").clicked() {
                    return Some(ContextAction::CopyVt);
                }
                ui.menu_separator();
            }
            if let Some((c, r)) = output_cell
                && ui.menu_item("Select Command Output").clicked()
            {
                return Some(ContextAction::SelectOutput(c, r));
            }
            if ui.menu_item("Select All").clicked() {
                return Some(ContextAction::SelectAll);
            }
            if self.config.built_in_search_bar && ui.menu_item("Find…").clicked() {
                return Some(ContextAction::OpenSearch);
            }
            ui.menu_separator();
            if ui.menu_item("Clear Scrollback").clicked() {
                return Some(ContextAction::ClearScrollback);
            }
            if ui.menu_item("Reset Terminal").danger().clicked() {
                return Some(ContextAction::Reset);
            }
            None
        });
        if let Some(Some(act)) = chosen {
            match act {
                ContextAction::Copy => {
                    if let Some(text) = self.engine.selection_text() {
                        ui.copy_text(text);
                    }
                }
                ContextAction::CopyHtml => {
                    if let Some(html) = self.engine.format_selection(FormatKind::Html, true) {
                        ui.copy_text(html);
                    }
                }
                ContextAction::CopyVt => {
                    if let Some(vt) = self.engine.format_selection(FormatKind::Vt, true) {
                        ui.copy_text(vt);
                    }
                }
                ContextAction::SelectOutput(c, r) => {
                    if self.engine.select_output(c, r)
                        && self.config.copy_on_select != CopyOnSelect::False
                        && let Some(text) = self.engine.selection_text()
                    {
                        ui.copy_text(text);
                    }
                }
                ContextAction::SelectAll => self.engine.select_all(),
                ContextAction::OpenSearch => self.open_search(),
                ContextAction::ClearScrollback => self.engine.clear_scrollback(),
                ContextAction::Reset => self.engine.reset(),
            }
        }
    }

    fn sync_theme_from_ui(&mut self, ui: &Ui<'_>) {
        match &self.config.theme {
            ThemeSource::Preset(TerminalThemeName::Auto) => {
                let dark = ui.theme().is_dark();
                let fp = (dark, Color::hex(0), Color::hex(0), Color::hex(0));
                if self.theme_fingerprint != Some(fp) {
                    let is_initial = self.theme_fingerprint.is_none();
                    self.theme_fingerprint = Some(fp);
                    let theme = TerminalTheme::from_name(TerminalThemeName::Auto, dark);
                    if is_initial {
                        self.engine.set_theme(theme);
                    } else {
                        let start = self.pending_outbound.len();
                        self.engine.set_theme_with_report(theme, &mut self.pending_outbound);
                        self.flush_pending_outbound_range(start);
                    }
                    self.bump_config_rev();
                }
            }
            ThemeSource::FollowCpui => {
                let t = ui.theme();
                let fp = (t.is_dark(), t.surface, t.foreground, t.accent);
                if self.theme_fingerprint != Some(fp) {
                    let is_initial = self.theme_fingerprint.is_none();
                    self.theme_fingerprint = Some(fp);
                    let theme = TerminalTheme::from_cpui_theme(&t);
                    if is_initial {
                        self.engine.set_theme(theme);
                    } else {
                        let start = self.pending_outbound.len();
                        self.engine.set_theme_with_report(theme, &mut self.pending_outbound);
                        self.flush_pending_outbound_range(start);
                    }
                    self.bump_config_rev();
                }
            }
            ThemeSource::Adaptive { light, dark } => {
                let is_dark = ui.theme().is_dark();
                let fp = (is_dark, Color::hex(1), Color::hex(0), Color::hex(0));
                if self.theme_fingerprint != Some(fp) {
                    let is_initial = self.theme_fingerprint.is_none();
                    self.theme_fingerprint = Some(fp);
                    let theme = if is_dark { (**dark).clone() } else { (**light).clone() };
                    if is_initial {
                        self.engine.set_theme(theme);
                    } else {
                        let start = self.pending_outbound.len();
                        self.engine.set_theme_with_report(theme, &mut self.pending_outbound);
                        self.flush_pending_outbound_range(start);
                    }
                    self.bump_config_rev();
                }
            }
            ThemeSource::Preset(_) | ThemeSource::Custom(_) => {}
        }
    }

    fn forward_frame_pty_replies(&mut self, ev_start: usize) {
        for ev in &self.frame_events[ev_start..] {
            if let TerminalEvent::PtyWrite(bytes) = ev {
                self.outbound.extend_from_slice(bytes);
                #[cfg(feature = "pty")]
                if let Some(pty) = self.pty.as_ref() {
                    pty.write(bytes);
                }
            }
        }
    }

    fn flush_pending_outbound_range(&self, start: usize) {
        #[cfg(feature = "pty")]
        if self.pending_outbound.len() > start
            && let Some(pty) = self.pty.as_ref()
        {
            pty.write(&self.pending_outbound[start..]);
        }
        #[cfg(not(feature = "pty"))]
        let _ = start;
    }

    fn flush_outbound_range(&self, start: usize) {
        #[cfg(feature = "pty")]
        if self.outbound.len() > start
            && let Some(pty) = self.pty.as_ref()
        {
            pty.write(&self.outbound[start..]);
        }
        #[cfg(not(feature = "pty"))]
        let _ = start;
    }

    fn handle_keyboard_and_ime(&mut self, ui: &mut Ui<'_>, now_ms: u64, allow_ime: bool) {
        let input = ui.input();
        if allow_ime {
            if self.preedit != input.preedit || self.preedit_cursor != input.preedit_cursor {
                self.preedit.clear();
                self.preedit.push_str(&input.preedit);
                self.preedit_cursor = input.preedit_cursor;
                self.preedit_rev = self.preedit_rev.wrapping_add(1);
            }
        } else if !self.preedit.is_empty() {
            self.preedit.clear();
            self.preedit_cursor = None;
            self.preedit_rev = self.preedit_rev.wrapping_add(1);
        }

        if input.shortcuts.is_empty()
            && input.keys.is_empty()
            && input.text.is_empty()
            && input.dropped.is_empty()
        {
            return;
        }

        let has_sel = self.engine.has_selection();
        let start = self.outbound.len();
        let outcome = translate_frame_input_with_keybinds(
            &mut self.engine,
            input,
            self.config.capture_tab,
            has_sel,
            &self.config.keybinds,
            &mut self.outbound,
        );

        if outcome.tab_captured {
            self.reclaim_tab_focus = true;
        }

        if let Some(action) = outcome.local_action {
            match action {
                LocalAction::Copy => {
                    if let Some(text) = self.engine.selection_text() {
                        ui.copy_text(text);
                    }
                }
                LocalAction::CopyHtml => {
                    if let Some(html) = self.engine.format_selection(FormatKind::Html, true) {
                        ui.copy_text(html);
                    }
                }
                LocalAction::CopyVt => {
                    if let Some(vt) = self.engine.format_selection(FormatKind::Vt, true) {
                        ui.copy_text(vt);
                    }
                }
                LocalAction::SelectAll => self.engine.select_all(),
                LocalAction::ClearScrollback => self.engine.clear_scrollback(),
                LocalAction::Reset => self.engine.reset(),
                LocalAction::ScrollPage(dir) => {
                    let page = i32::from(self.engine.rows().saturating_sub(1).max(1));
                    self.engine.scroll_lines(dir * page);
                }
                LocalAction::ScrollToTop => self.engine.scroll_to_top(),
                LocalAction::ScrollToBottom => self.engine.scroll_to_bottom(),
                LocalAction::IncreaseFontSize(delta) => {
                    self.set_font_size(self.config.font_size + delta);
                }
                LocalAction::DecreaseFontSize(delta) => {
                    self.set_font_size(self.config.font_size - delta);
                }
                LocalAction::ResetFontSize => {
                    self.set_font_size(self.base_font_size);
                }
                LocalAction::JumpToPrompt(dir) => {
                    if dir < 0 {
                        let _ = self.engine.jump_to_prev_prompt();
                    } else {
                        let _ = self.engine.jump_to_next_prompt();
                    }
                }
                LocalAction::ToggleSearch => {
                    if self.config.built_in_search_bar {
                        if self.search_open {
                            self.close_search();
                        } else {
                            self.open_search();
                        }
                    }
                }
                LocalAction::SearchNext => {
                    self.search_matches.1 = self.engine.find_next();
                }
                LocalAction::SearchPrev => {
                    self.search_matches.1 = self.engine.find_prev();
                }
            }
        }

        if outcome.clear_selection {
            self.engine.clear_selection();
        }

        if outcome.wrote_bytes {
            self.blink_epoch_ms = now_ms;
            self.cursor_blink_on = true;
            if self.config.mouse_hide_while_typing {
                self.mouse_hidden_for_typing = true;
            }
            if self.config.scroll_to_bottom_on_input {
                self.engine.scroll_to_bottom();
            }
            self.flush_outbound_range(start);
        }
    }

    fn handle_pointer(
        &mut self,
        ui: &mut Ui<'_>,
        response: &Response,
        now_ms: u64,
    ) -> Option<DetectedLink> {
        let rect = response.rect();
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return None;
        }

        let input = ui.input();
        let pointer = input.pointer;
        let shift = input.shift;
        let command = input.command;
        let pressed = input.pressed;
        let released = input.released;
        let down = input.down;
        let secondary = input.secondary;
        let scroll_y = input.scroll;
        let scroll_x = input.scroll_x;
        let vt_mods = pointer_vt_mods(input);
        let (pad_x, pad_y) = self.config.effective_padding();

        // Unhide cursor hint as soon as the pointer actually moves.
        if pointer != self.last_pointer_pos {
            self.last_pointer_pos = pointer;
            self.mouse_hidden_for_typing = false;
        }

        let sb = self.engine.scrollbar();
        let thumb = self
            .config
            .show_scrollbar
            .then(|| CellMetrics::scrollbar_thumb(rect, sb.total, sb.offset, sb.len))
            .flatten();

        // 1. Scrollbar hover & drag interaction.
        let over_thumb =
            pointer.zip(thumb).is_some_and(|((px, py), t)| t.inset(-3.0, 0.0).contains(px, py));
        if self.scrollbar_hovered != over_thumb {
            self.scrollbar_hovered = over_thumb;
        }

        if let Some(grab) = self.scrollbar_drag_grab {
            if down {
                ui.grab(response);
                if let (Some((_, py)), Some(t)) = (pointer, thumb) {
                    let track_y = rect.y + SCROLLBAR_MARGIN;
                    let track_h = (rect.h - SCROLLBAR_MARGIN * 2.0).max(1.0);
                    let avail = (track_h - t.h).max(1.0);
                    let frac = ((py - grab - track_y) / avail).clamp(0.0, 1.0);
                    let max_off = sb.total.saturating_sub(sb.len);
                    let target_row = (frac * max_off as f32).round() as usize;
                    self.engine.scroll_to_row(target_row);
                }
                return None;
            }
            self.scrollbar_drag_grab = None;
        }

        if pressed
            && over_thumb
            && let (Some((_, py)), Some(t)) = (pointer, thumb)
        {
            self.scrollbar_drag_grab = Some(py - t.y);
            ui.grab(response);
            return None;
        }

        // 2. Vertical & horizontal wheel / trackpad scroll while hovered.
        if response.hovered() && scroll_y != 0.0 {
            self.scroll_accum_px += scroll_y;
            let px_per_line =
                (WHEEL_NOTCH_PX / self.config.scroll_lines_per_notch.max(0.5)).max(1.0);
            let lines = (self.scroll_accum_px / px_per_line).trunc() as i32;
            if lines != 0 {
                self.scroll_accum_px -= lines as f32 * px_per_line;
                if self.engine.is_mouse_tracking() && !shift {
                    let button =
                        if lines < 0 { MouseButton::WheelUp } else { MouseButton::WheelDown };
                    let (gx, gy) = pointer_grid_px_xy(pointer, rect, pad_x, pad_y);
                    let (cw, ch) = cell_px_dims(self.metrics);
                    let start = self.outbound.len();
                    for _ in 0..lines.unsigned_abs().min(10) {
                        self.engine.encode_mouse_button(
                            button,
                            true,
                            gx,
                            gy,
                            cw,
                            ch,
                            vt_mods,
                            &mut self.outbound,
                        );
                    }
                    self.flush_outbound_range(start);
                } else if self.engine.is_alternate_screen() && self.engine.is_alt_scroll() {
                    let seq: &[u8] = match (lines < 0, self.engine.is_application_cursor()) {
                        (true, true) => b"\x1bOA",
                        (true, false) => b"\x1b[A",
                        (false, true) => b"\x1bOB",
                        (false, false) => b"\x1b[B",
                    };
                    let start = self.outbound.len();
                    for _ in 0..lines.unsigned_abs().min(10) {
                        self.outbound.extend_from_slice(seq);
                    }
                    self.flush_outbound_range(start);
                } else {
                    self.engine.scroll_lines(lines);
                }
            }
        }

        if response.hovered() && scroll_x != 0.0 && self.engine.is_mouse_tracking() && !shift {
            self.scroll_accum_x_px += scroll_x;
            let px_per_step =
                (WHEEL_NOTCH_PX / self.config.scroll_lines_per_notch.max(0.5)).max(1.0);
            let steps = (self.scroll_accum_x_px / px_per_step).trunc() as i32;
            if steps != 0 {
                self.scroll_accum_x_px -= steps as f32 * px_per_step;
                let button =
                    if steps < 0 { MouseButton::WheelLeft } else { MouseButton::WheelRight };
                let (gx, gy) = pointer_grid_px_xy(pointer, rect, pad_x, pad_y);
                let (cw, ch) = cell_px_dims(self.metrics);
                let start = self.outbound.len();
                for _ in 0..steps.unsigned_abs().min(10) {
                    self.engine.encode_mouse_button(
                        button,
                        true,
                        gx,
                        gy,
                        cw,
                        ch,
                        vt_mods,
                        &mut self.outbound,
                    );
                }
                self.flush_outbound_range(start);
            }
        }

        let cols = self.engine.cols();
        let rows = self.engine.rows();
        let cell = pointer.map(|p| self.metrics.cell_at_xy(rect, pad_x, pad_y, cols, rows, p));

        // 3. Mouse tracking protocol forwarding (Shift bypasses to allow local text selection).
        let mouse_reporting = self.engine.is_mouse_tracking() && !shift;
        if mouse_reporting {
            self.clear_hovered_link();
            let (gx, gy) = pointer_grid_px_xy(pointer, rect, pad_x, pad_y);
            let (cw, ch) = cell_px_dims(self.metrics);
            let start = self.outbound.len();

            if pressed && response.hovered() {
                self.engine.encode_mouse_button(
                    MouseButton::Left,
                    true,
                    gx,
                    gy,
                    cw,
                    ch,
                    vt_mods,
                    &mut self.outbound,
                );
            }
            if secondary && response.hovered() {
                self.engine.encode_mouse_button(
                    MouseButton::Right,
                    true,
                    gx,
                    gy,
                    cw,
                    ch,
                    vt_mods,
                    &mut self.outbound,
                );
            }
            if released && (response.hovered() || self.last_motion_cell.is_some()) {
                self.engine.encode_mouse_button(
                    MouseButton::Left,
                    false,
                    gx,
                    gy,
                    cw,
                    ch,
                    vt_mods,
                    &mut self.outbound,
                );
            }
            if response.hovered() && cell != self.last_motion_cell {
                self.last_motion_cell = cell;
                let btn = down.then_some(MouseButton::Left);
                self.engine.encode_mouse_motion(btn, gx, gy, cw, ch, vt_mods, &mut self.outbound);
            }
            self.flush_outbound_range(start);
            return None;
        }

        // 4. Local link detection on Cmd/Ctrl+hover.
        let mut clicked_link = None;
        if response.hovered() && command && !down {
            if let Some((c, r)) = cell {
                let key = (c, r, self.engine.viewport().revision);
                if self.hovered_link_key != Some(key) {
                    self.hovered_link_key = Some(key);
                    let detected = self.engine.detect_link_at(c, r);
                    if self.hovered_link != detected {
                        self.hovered_link = detected;
                        self.hovered_link_rev = self.hovered_link_rev.wrapping_add(1);
                    }
                }
            }
        } else {
            self.clear_hovered_link();
        }

        if response.hovered() && !self.mouse_hidden_for_typing {
            if self.hovered_link.is_some() {
                ui.set_cursor(CursorIcon::Pointer);
            } else if !over_thumb {
                ui.set_cursor(CursorIcon::Text);
            }
        }

        // 5. Native `libghostty-vt` selection gesture, Shift+Click extension, drag autoscroll,
        //    copy-on-select, cursor-click-to-move, and Cmd/Ctrl+click link activation.
        let gesture_geom = GestureGeometry {
            columns: u32::from(cols.max(1)),
            cell_width: self.metrics.cell_width.round().max(1.0) as u32,
            padding_left: pad_x.round().max(0.0) as u32,
            screen_height: rect.h.round().max(1.0) as u32,
        };

        if pressed
            && response.hovered()
            && let (Some((c, r)), Some((px, py))) = (cell, pointer)
        {
            if command && let Some(link) = self.engine.detect_link_at(c, r) {
                clicked_link = Some(link);
                self.drag_active = false;
                self.autoscroll_dir = AutoscrollDirection::None;
                return clicked_link;
            }

            if shift && !command {
                if self.engine.extend_selection_to(c, r)
                    && self.config.copy_on_select != CopyOnSelect::False
                    && let Some(text) = self.engine.selection_text()
                {
                    ui.copy_text(text);
                }
                self.drag_active = false;
                self.autoscroll_dir = AutoscrollDirection::None;
                return None;
            }

            let sx = f64::from(px - rect.x);
            let sy = f64::from(py - rect.y);
            let outcome = self.engine.gesture_press(sx, sy, c, r, now_ms);
            self.drag_active = true;
            self.drag_rect = command;
            self.press_click_count = outcome.click_count;
            self.press_cell = Some((c, r));
            self.last_drag_pos = Some((px, py));
            self.autoscroll_dir = AutoscrollDirection::None;
            self.last_autoscroll_ms = now_ms;

            if outcome.click_count >= 2
                && outcome.has_selection
                && self.config.copy_on_select != CopyOnSelect::False
                && let Some(text) = self.engine.selection_text()
            {
                ui.copy_text(text);
            }
            ui.grab(response);
        } else if down
            && self.drag_active
            && let (Some((c, r)), Some((px, py))) = (cell, pointer)
        {
            ui.grab(response);
            let sx = f64::from(px - rect.x);
            let sy = f64::from(py - rect.y);
            let pos_changed = self.last_drag_pos != Some((px, py));
            if pos_changed {
                self.last_drag_pos = Some((px, py));
                self.autoscroll_dir =
                    self.engine.gesture_drag(sx, sy, c, r, self.drag_rect, gesture_geom);
            }
            // Also detect vertical overshoot beyond grid bounds in case pointer stays clamped.
            if self.autoscroll_dir == AutoscrollDirection::None {
                if py < rect.y + pad_y {
                    self.autoscroll_dir = AutoscrollDirection::Up;
                } else if py > rect.bottom() - pad_y {
                    self.autoscroll_dir = AutoscrollDirection::Down;
                }
            }
            if self.autoscroll_dir != AutoscrollDirection::None
                && now_ms.saturating_sub(self.last_autoscroll_ms) >= AUTOSCROLL_INTERVAL_MS
            {
                self.last_autoscroll_ms = now_ms;
                self.autoscroll_dir =
                    self.engine.gesture_autoscroll_tick(sx, sy, c, r, self.drag_rect, gesture_geom);
            }
        } else if (released || !down) && self.drag_active {
            let dragged = self.engine.gesture_release(cell);
            let click_count = self.press_click_count;
            let press_cell = self.press_cell;
            let was_rect = self.drag_rect;
            self.drag_active = false;
            self.drag_rect = false;
            self.press_click_count = 0;
            self.press_cell = None;
            self.last_drag_pos = None;
            self.autoscroll_dir = AutoscrollDirection::None;

            if dragged
                && self.engine.has_selection()
                && self.config.copy_on_select != CopyOnSelect::False
            {
                if let Some(text) = self.engine.selection_text() {
                    ui.copy_text(text);
                }
            } else if !dragged
                && click_count == 1
                && !was_rect
                && self.config.cursor_click_to_move
                && let Some((c, r)) = press_cell
            {
                self.try_cursor_click_to_move(c, r);
            }
        }

        clicked_link
    }

    fn try_cursor_click_to_move(&mut self, target_col: u16, target_row: u16) {
        if !self.engine.is_cursor_at_prompt() || self.engine.is_alternate_screen() {
            return;
        }
        let cursor = self.engine.viewport().cursor;
        if !cursor.in_viewport || cursor.row != target_row || cursor.col == target_col {
            return;
        }
        let delta = i32::from(target_col) - i32::from(cursor.col);
        let steps = delta.unsigned_abs().min(512);
        let seq: &[u8] = match (delta < 0, self.engine.is_application_cursor()) {
            (true, true) => b"\x1bOD",
            (true, false) => b"\x1b[D",
            (false, true) => b"\x1bOC",
            (false, false) => b"\x1b[C",
        };
        let start = self.outbound.len();
        for _ in 0..steps {
            self.outbound.extend_from_slice(seq);
        }
        self.flush_outbound_range(start);
    }

    fn clear_hovered_link(&mut self) {
        if self.hovered_link.is_some() || self.hovered_link_key.is_some() {
            self.hovered_link = None;
            self.hovered_link_key = None;
            self.hovered_link_rev = self.hovered_link_rev.wrapping_add(1);
        }
    }

    fn update_visual_bell(&mut self, now_ms: u64) -> Option<u64> {
        if self.visual_bell_until_ms == 0 {
            self.visual_bell_alpha = 0.0;
            self.visual_bell_bucket = 0;
            return None;
        }
        if now_ms >= self.visual_bell_until_ms {
            self.visual_bell_until_ms = 0;
            self.visual_bell_alpha = 0.0;
            self.visual_bell_bucket = 0;
            return None;
        }
        let dur = self.config.visual_bell_duration_ms.max(40);
        let rem = self.visual_bell_until_ms.saturating_sub(now_ms);
        let frac = (rem as f32 / dur as f32).clamp(0.0, 1.0);
        self.visual_bell_alpha = frac;
        self.visual_bell_bucket = (frac * 16.0).ceil().clamp(1.0, 16.0) as u8;
        Some(rem.min(16))
    }

    fn update_blink_phase(&mut self, now_ms: u64) {
        let cursor = self.engine.viewport().cursor;
        if !self.config.cursor_blink || !self.was_focused || !cursor.visible || !cursor.blinking {
            self.cursor_blink_on = true;
            return;
        }
        let interval = self.config.cursor_blink_interval_ms.max(100);
        let elapsed = now_ms.saturating_sub(self.blink_epoch_ms);
        self.cursor_blink_on = (elapsed / interval).is_multiple_of(2);
    }

    fn sync_wake_timer(
        &mut self,
        ui: &Ui<'_>,
        focused: bool,
        hold_rem_ms: Option<u64>,
        kitty_anim_rem_ms: Option<u64>,
        autoscroll_rem_ms: Option<u64>,
        bell_rem_ms: Option<u64>,
    ) {
        let cursor = self.engine.viewport().cursor;
        let blink_ms = (self.config.cursor_blink
            && focused
            && cursor.visible
            && cursor.in_viewport
            && cursor.blinking
            && self.preedit.is_empty())
        .then(|| self.config.cursor_blink_interval_ms.max(100));

        let next_delay_ms =
            [blink_ms, hold_rem_ms, kitty_anim_rem_ms, autoscroll_rem_ms, bell_rem_ms]
                .into_iter()
                .flatten()
                .min();

        let Some(delay_ms) = next_delay_ms else {
            if let Some(target) = self.blink_target.as_ref()
                && target.active.swap(false, Ordering::AcqRel)
            {
                target.deadline_ns.store(0, Ordering::Release);
            }
            return;
        };

        let target = self.blink_target.get_or_insert_with(|| {
            let t = Arc::new(BlinkTarget {
                active: AtomicBool::new(false),
                deadline_ns: AtomicU64::new(0),
                waker: Mutex::new(Some(ui.waker())),
            });
            BlinkScheduler::register(&t);
            t
        });

        let sched = BlinkScheduler::global();
        let now_ns = sched.now_ns();
        let next_ns = now_ns.saturating_add(delay_ms.saturating_mul(1_000_000));
        let cur_deadline = target.deadline_ns.load(Ordering::Acquire);
        if cur_deadline == 0 || cur_deadline <= now_ns || next_ns + 5_000_000 < cur_deadline {
            target.deadline_ns.store(next_ns, Ordering::Release);
            target.active.store(true, Ordering::Release);
            BlinkScheduler::wake_loop();
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(target) = self.blink_target.as_ref() {
            target.active.store(false, Ordering::Release);
            target.deadline_ns.store(0, Ordering::Release);
        }
    }
}

fn resolve_initial_theme(config: &TerminalConfig) -> TerminalTheme {
    match &config.theme {
        ThemeSource::Preset(name) => TerminalTheme::from_name(*name, true),
        ThemeSource::FollowCpui => TerminalTheme::default(),
        ThemeSource::Custom(theme) => (**theme).clone(),
        ThemeSource::Adaptive { dark, .. } => (**dark).clone(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchBarAction {
    Next,
    Prev,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextAction {
    Copy,
    CopyHtml,
    CopyVt,
    SelectOutput(u16, u16),
    SelectAll,
    OpenSearch,
    ClearScrollback,
    Reset,
}

fn pointer_grid_px_xy(
    pointer: Option<(f32, f32)>,
    rect: Rect,
    pad_x: f32,
    pad_y: f32,
) -> (f32, f32) {
    match pointer {
        Some((px, py)) => ((px - rect.x - pad_x).max(0.0), (py - rect.y - pad_y).max(0.0)),
        None => (0.0, 0.0),
    }
}

fn cell_px_dims(metrics: CellMetrics) -> (u32, u32) {
    (metrics.cell_width.round().max(1.0) as u32, metrics.line_height.round().max(1.0) as u32)
}

/// Fast 64-bit FNV-1a hasher for paint revision hashing (zero dependencies).
struct FnvHasher(u64);

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}
