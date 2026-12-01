//! Configuration types for [`Terminal`](crate::Terminal) and [`GhosttyEngine`](crate::GhosttyEngine).

use cpui::FontKind;

use crate::theme::{TerminalTheme, TerminalThemeName};

/// Visual cursor shape drawn at the active terminal cursor cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CursorStyle {
    /// Solid filled block cursor with inverted cell ink.
    #[default]
    Block,
    /// Thin vertical bar at the leading edge of the cell.
    Bar,
    /// Horizontal underline at the bottom edge of the cell.
    Underline,
    /// Unfilled outline block cursor.
    Hollow,
}

/// How macOS Option keys are interpreted by the terminal key encoder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OptionAsAlt {
    /// Preserve native macOS Option dead-key / accented character behavior.
    #[default]
    False,
    /// Treat both Left and Right Option keys as Alt/Meta.
    True,
    /// Treat only the Left Option key as Alt/Meta.
    Left,
    /// Treat only the Right Option key as Alt/Meta.
    Right,
}

/// Color theme source for a [`Terminal`](crate::Terminal).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeSource {
    /// Resolve a built-in preset (with [`TerminalThemeName::Auto`] following `ui.theme().is_dark()`).
    Preset(TerminalThemeName),
    /// Automatically derive foreground/background/cursor from the active [`cpui::Theme`].
    FollowCpui,
    /// Use an explicit custom [`TerminalTheme`].
    Custom(Box<TerminalTheme>),
}

impl Default for ThemeSource {
    fn default() -> Self {
        Self::Preset(TerminalThemeName::Auto)
    }
}

/// Configuration for a Ghostty-powered CPUI terminal.
///
/// Defaults are tuned for low memory footprint and zero-allocation steady-state rendering:
/// - Bounded scrollback (`10_000` lines, adaptive byte cap up to `8 MiB`).
/// - Bounded Kitty Graphics decoded RGBA cache (`32` entries / `16 MiB` ceiling).
/// - Bounded PTY pending queue (`256 KiB` backpressure cap).
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalConfig {
    /// Initial column count before first layout settles.
    pub initial_cols: u16,
    /// Initial row count before first layout settles.
    pub initial_rows: u16,
    /// Font kind used for terminal grid cells (defaults to [`FontKind::Mono`]).
    pub font_kind: FontKind,
    /// Font size in logical pixels.
    pub font_size: f32,
    /// Line height multiplier applied to `ascent + descent`.
    pub line_height: f32,
    /// Inner padding around the terminal grid, in logical pixels.
    pub padding: f32,
    /// Maximum scrollback lines retained (`0` disables scrollback history).
    pub scrollback_lines: usize,
    /// Optional explicit hard byte cap for scrollback pages (`None` derives a tight budget from
    /// `scrollback_lines`).
    pub scrollback_max_bytes: Option<usize>,
    /// Theme selection (preset, follow CPUI theme, or custom palette).
    pub theme: ThemeSource,
    /// Default cursor shape (used on DECSCUSR 0 reset).
    pub cursor_style: CursorStyle,
    /// Whether cursor blinking is allowed when the terminal is focused.
    pub cursor_blink: bool,
    /// Cursor blink half-period in milliseconds.
    pub cursor_blink_interval_ms: u64,
    /// Minimum WCAG 2.1 contrast ratio (`<= 1.0` disables contrast adjustment; `4.5` is WCAG AA).
    pub minimum_contrast: f32,
    /// Render ANSI colors `0..=7` as their bright `8..=15` variants when bold.
    pub bold_is_bright: bool,
    /// Enable programming font ligatures via [`cpui::Frame::cell_ligatures`].
    pub ligatures: bool,
    /// macOS Option-as-Alt mode.
    pub option_as_alt: OptionAsAlt,
    /// Keep `Tab` / `Shift+Tab` inside the terminal for shell completion instead of cycling CPUI
    /// focus to the next widget.
    pub capture_tab: bool,
    /// Allow programs to write to the system clipboard via OSC 52 / OSC 5522.
    pub clipboard_write_allowed: bool,
    /// Allow programs to query the system clipboard via OSC 52 `?` (disabled by default for
    /// security).
    pub clipboard_read_allowed: bool,
    /// Scroll speed in terminal rows per discrete mouse wheel notch (40 logical px).
    pub scroll_lines_per_notch: f32,
    /// Show an overlay scrollbar when scrollback history is present.
    pub show_scrollbar: bool,
    /// Automatically scroll to the live bottom when user input is sent.
    pub scroll_to_bottom_on_input: bool,
    /// Maximum number of decoded Kitty Graphics textures retained in the CPU cache.
    pub kitty_image_cache_entries: usize,
    /// Maximum total RGBA bytes retained in the Kitty Graphics CPU cache.
    pub kitty_image_cache_bytes: usize,
    /// Maximum raw Kitty Graphics storage bytes retained inside `libghostty-vt` per screen
    /// (`0` disables Kitty Graphics storage entirely; defaults to `32 MiB`).
    pub kitty_storage_limit_bytes: u64,
    /// Allow Kitty Graphics images to be loaded from arbitrary local files (`t=f`, disabled by
    /// default for security).
    pub kitty_allow_file_transfer: bool,
    /// Allow Kitty Graphics images to be loaded from POSIX shared memory (`t=s`, disabled by
    /// default for security).
    pub kitty_allow_shared_mem_transfer: bool,
    /// Optional directory from which Kitty Graphics temporary file transfers (`t=t`) are allowed.
    pub kitty_temp_file_dir: Option<String>,
    /// Optional maximum APC buffer size for Kitty Graphics payloads (`None` uses Ghostty's
    /// default).
    pub kitty_apc_max_bytes: Option<usize>,
    /// Maximum bytes accepted in an OSC 52 / OSC 5522 clipboard write (`None` uses Ghostty's
    /// default; defaults to `1 MiB` to bound memory).
    pub clipboard_write_max_bytes: Option<usize>,
    /// Timeout in milliseconds before a stalled DEC 2026 synchronized output hold is
    /// automatically released (`0` disables the timeout; Ghostty defaults to `1000` ms).
    pub sync_output_timeout_ms: u64,
    /// Pull lines back from scrollback when growing terminal height during resize.
    pub resize_pull_scrollback: bool,
    /// Respond to XTWINOPS title queries (CSI 21 t; disabled by default for security).
    pub title_report: bool,
    /// Respond to size queries (CSI 14/16/18 t) and DEC 2048 in-band resize reports.
    pub size_reports: bool,
    /// Optional bytes written back in response to ENQ (`0x05`).
    pub enquiry_response: Option<Vec<u8>>,
    /// Bound triple-click line selection at OSC 133 semantic prompt transitions so selecting a
    /// command line skips the prompt prefix.
    pub semantic_prompt_line_selection: bool,
    /// Disable OS IME composition while `libghostty-vt` marks the cursor as a password input
    /// field, preventing candidate popups from leaking passwords.
    pub protect_password_input: bool,
    /// Allow idle incremental scrollback page compression via `libghostty-vt` (and full
    /// compression during [`Terminal::shrink_to_fit`](crate::Terminal::shrink_to_fit)).
    pub auto_compress_scrollback: bool,
    /// Hard byte ceiling for unread PTY output before applying reader backpressure.
    pub pty_pending_max_bytes: usize,
    /// Accessible label exposed to AccessKit assistive technology.
    pub aria_label: String,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            initial_cols: 80,
            initial_rows: 24,
            font_kind: FontKind::Mono,
            font_size: 13.5,
            line_height: 1.25,
            padding: 8.0,
            scrollback_lines: 10_000,
            scrollback_max_bytes: None,
            theme: ThemeSource::default(),
            cursor_style: CursorStyle::Block,
            cursor_blink: true,
            cursor_blink_interval_ms: 530,
            minimum_contrast: 1.0,
            bold_is_bright: false,
            ligatures: true,
            option_as_alt: OptionAsAlt::False,
            capture_tab: true,
            clipboard_write_allowed: true,
            clipboard_read_allowed: false,
            scroll_lines_per_notch: 3.0,
            show_scrollbar: true,
            scroll_to_bottom_on_input: true,
            kitty_image_cache_entries: 32,
            kitty_image_cache_bytes: 16 * 1024 * 1024,
            kitty_storage_limit_bytes: 32 * 1024 * 1024,
            kitty_allow_file_transfer: false,
            kitty_allow_shared_mem_transfer: false,
            kitty_temp_file_dir: None,
            kitty_apc_max_bytes: Some(32 * 1024 * 1024),
            clipboard_write_max_bytes: Some(1024 * 1024),
            sync_output_timeout_ms: 1_000,
            resize_pull_scrollback: true,
            title_report: false,
            size_reports: true,
            enquiry_response: None,
            semantic_prompt_line_selection: true,
            protect_password_input: true,
            auto_compress_scrollback: true,
            pty_pending_max_bytes: 256 * 1024,
            aria_label: String::from("Terminal"),
        }
    }
}

impl TerminalConfig {
    /// Creates a new configuration with sensible low-memory defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes the effective scrollback byte budget passed to `libghostty-vt`.
    ///
    /// Returns `0` when `scrollback_lines == 0`. Otherwise scales proportionally (~1.5 KiB/line,
    /// clamped to `1 MiB..=32 MiB`) unless an explicit [`Self::scrollback_max_bytes`] was
    /// specified. `libghostty-vt` allocates scrollback pages lazily on demand, so this ceiling
    /// costs no upfront memory while ensuring [`Self::scrollback_lines`] is honored on wide
    /// terminals without premature eviction.
    pub fn effective_scrollback_bytes(&self) -> usize {
        if self.scrollback_lines == 0 {
            return 0;
        }
        self.scrollback_max_bytes.unwrap_or_else(|| {
            self.scrollback_lines.saturating_mul(1536).clamp(1024 * 1024, 32 * 1024 * 1024)
        })
    }

    /// Sets the initial grid dimensions before layout settles.
    #[must_use]
    pub fn initial_size(mut self, cols: u16, rows: u16) -> Self {
        self.initial_cols = cols.max(1);
        self.initial_rows = rows.max(1);
        self
    }

    /// Sets the terminal font size in logical pixels.
    #[must_use]
    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = size.clamp(6.0, 96.0);
        self
    }

    /// Sets a custom [`FontKind`] registered on the CPUI [`FontSet`](cpui::FontSet).
    #[must_use]
    pub fn font_kind(mut self, kind: FontKind) -> Self {
        self.font_kind = kind;
        self
    }

    /// Sets the line height multiplier (clamped to `1.0..=2.5`).
    #[must_use]
    pub fn line_height(mut self, ratio: f32) -> Self {
        self.line_height = ratio.clamp(1.0, 2.5);
        self
    }

    /// Sets the inner padding around the cell grid in logical pixels.
    #[must_use]
    pub fn padding(mut self, padding: f32) -> Self {
        self.padding = padding.max(0.0);
        self
    }

    /// Sets the maximum retained scrollback lines (`0` disables history).
    #[must_use]
    pub fn scrollback_lines(mut self, lines: usize) -> Self {
        self.scrollback_lines = lines;
        self
    }

    /// Sets an explicit maximum byte budget for `libghostty-vt` scrollback pages.
    #[must_use]
    pub fn scrollback_max_bytes(mut self, bytes: usize) -> Self {
        self.scrollback_max_bytes = Some(bytes);
        self
    }

    /// Selects a built-in terminal theme preset.
    #[must_use]
    pub fn theme_preset(mut self, preset: TerminalThemeName) -> Self {
        self.theme = ThemeSource::Preset(preset);
        self
    }

    /// Configures the terminal to derive its colors from the active [`cpui::Theme`].
    #[must_use]
    pub fn follow_cpui_theme(mut self) -> Self {
        self.theme = ThemeSource::FollowCpui;
        self
    }

    /// Installs an explicit custom [`TerminalTheme`].
    #[must_use]
    pub fn custom_theme(mut self, theme: TerminalTheme) -> Self {
        self.theme = ThemeSource::Custom(Box::new(theme));
        self
    }

    /// Sets the default cursor shape.
    #[must_use]
    pub fn cursor_style(mut self, style: CursorStyle) -> Self {
        self.cursor_style = style;
        self
    }

    /// Enables or disables cursor blinking.
    #[must_use]
    pub fn cursor_blink(mut self, blink: bool) -> Self {
        self.cursor_blink = blink;
        self
    }

    /// Sets the minimum WCAG 2.1 contrast ratio (`1.0` disables; `4.5` enforces WCAG AA).
    #[must_use]
    pub fn minimum_contrast(mut self, min_contrast: f32) -> Self {
        self.minimum_contrast = min_contrast.clamp(1.0, 21.0);
        self
    }

    /// Enables or disables rendering bold ANSI `0..=7` colors as bright `8..=15`.
    #[must_use]
    pub fn bold_is_bright(mut self, enabled: bool) -> Self {
        self.bold_is_bright = enabled;
        self
    }

    /// Enables or disables programming font ligatures.
    #[must_use]
    pub fn ligatures(mut self, enabled: bool) -> Self {
        self.ligatures = enabled;
        self
    }

    /// Sets how macOS Option keys are translated by the key encoder.
    #[must_use]
    pub fn option_as_alt(mut self, mode: OptionAsAlt) -> Self {
        self.option_as_alt = mode;
        self
    }

    /// Sets whether `Tab` stays inside the terminal (`true`) or cycles CPUI focus (`false`).
    #[must_use]
    pub fn capture_tab(mut self, capture: bool) -> Self {
        self.capture_tab = capture;
        self
    }

    /// Sets whether OSC 52 clipboard write sequences are allowed.
    #[must_use]
    pub fn clipboard_write_allowed(mut self, allowed: bool) -> Self {
        self.clipboard_write_allowed = allowed;
        self
    }

    /// Sets whether OSC 52 `?` clipboard read queries emit [`TerminalEvent::ClipboardRead`](crate::TerminalEvent::ClipboardRead).
    #[must_use]
    pub fn clipboard_read_allowed(mut self, allowed: bool) -> Self {
        self.clipboard_read_allowed = allowed;
        self
    }

    /// Sets whether to draw the overlay scrollbar.
    #[must_use]
    pub fn show_scrollbar(mut self, show: bool) -> Self {
        self.show_scrollbar = show;
        self
    }

    /// Sets the `libghostty-vt` raw Kitty Graphics storage limit in bytes (`0` disables Kitty
    /// Graphics storage).
    #[must_use]
    pub fn kitty_storage_limit_bytes(mut self, bytes: u64) -> Self {
        self.kitty_storage_limit_bytes = bytes;
        self
    }

    /// Sets whether Kitty Graphics file (`t=f`) and shared-memory (`t=s`) transfers are permitted.
    #[must_use]
    pub fn kitty_local_transfers(mut self, allow_file: bool, allow_shm: bool) -> Self {
        self.kitty_allow_file_transfer = allow_file;
        self.kitty_allow_shared_mem_transfer = allow_shm;
        self
    }

    /// Sets the allowed temporary-file directory for Kitty Graphics (`t=t`) transfers.
    #[must_use]
    pub fn kitty_temp_file_dir(mut self, dir: Option<impl Into<String>>) -> Self {
        self.kitty_temp_file_dir = dir.map(Into::into);
        self
    }

    /// Sets the DEC 2026 synchronized output hold timeout in milliseconds (`0` disables).
    #[must_use]
    pub fn sync_output_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.sync_output_timeout_ms = timeout_ms;
        self
    }

    /// Sets whether growing terminal height pulls lines back from scrollback.
    #[must_use]
    pub fn resize_pull_scrollback(mut self, enabled: bool) -> Self {
        self.resize_pull_scrollback = enabled;
        self
    }

    /// Sets whether OSC 133 prompt transitions bound triple-click line selection.
    #[must_use]
    pub fn semantic_prompt_line_selection(mut self, enabled: bool) -> Self {
        self.semantic_prompt_line_selection = enabled;
        self
    }

    /// Sets whether OS IME composition is suspended during password input.
    #[must_use]
    pub fn protect_password_input(mut self, enabled: bool) -> Self {
        self.protect_password_input = enabled;
        self
    }

    /// Sets whether idle incremental scrollback page compression is enabled.
    #[must_use]
    pub fn auto_compress_scrollback(mut self, enabled: bool) -> Self {
        self.auto_compress_scrollback = enabled;
        self
    }

    /// Sets the accessible label announced by assistive technology.
    #[must_use]
    pub fn aria_label(mut self, label: impl Into<String>) -> Self {
        self.aria_label = label.into();
        self
    }
}
