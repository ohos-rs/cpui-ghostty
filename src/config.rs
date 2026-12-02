//! Configuration types and Ghostty config file loader for [`Terminal`](crate::Terminal) and
//! [`GhosttyEngine`](crate::GhosttyEngine).

use std::path::{Path, PathBuf};

use cpui::FontKind;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::theme::{TerminalTheme, TerminalThemeName, strip_ghostty_quotes};

/// Visual cursor shape drawn at the active terminal cursor cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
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
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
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
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum ThemeSource {
    /// Resolve a built-in preset (with [`TerminalThemeName::Auto`] following `ui.theme().is_dark()`).
    Preset(TerminalThemeName),
    /// Automatically derive foreground/background/cursor from the active [`cpui::Theme`].
    FollowCpui,
    /// Use an explicit custom [`TerminalTheme`].
    Custom(Box<TerminalTheme>),
    /// Automatically switch between explicit `light` and `dark` [`TerminalTheme`] palettes as
    /// `ui.theme().is_dark()` changes (matching Ghostty's `theme = dark:...,light:...`).
    Adaptive {
        /// Theme used when the host CPUI theme is light.
        light: Box<TerminalTheme>,
        /// Theme used when the host CPUI theme is dark.
        dark: Box<TerminalTheme>,
    },
}

impl Default for ThemeSource {
    fn default() -> Self {
        Self::Preset(TerminalThemeName::Auto)
    }
}

/// Configuration for a Ghostty-powered CPUI terminal.
///
/// Defaults are tuned for low memory footprint and zero-allocation steady-state rendering:
/// - Bounded scrollback (`10_000` lines, lazy paged byte ceiling).
/// - Bounded Kitty Graphics decoded RGBA cache (`32` entries / `16 MiB` ceiling).
/// - Bounded PTY pending queue (`256 KiB` backpressure cap).
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
pub struct TerminalConfig {
    /// Initial column count before first layout settles.
    pub initial_cols: u16,
    /// Initial row count before first layout settles.
    pub initial_rows: u16,
    /// Font kind used for terminal grid cells (defaults to [`FontKind::Mono`]).
    #[cfg_attr(feature = "serde", serde(with = "serde_font_kind"))]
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

    /// Installs an adaptive pair of light and dark [`TerminalTheme`] palettes that automatically
    /// switch with CPUI's theme polarity (matching Ghostty's `theme = dark:...,light:...`).
    #[must_use]
    pub fn adaptive_theme(mut self, light: TerminalTheme, dark: TerminalTheme) -> Self {
        self.theme = ThemeSource::Adaptive { light: Box::new(light), dark: Box::new(dark) };
        self
    }

    /// Parses a Ghostty `key = value` configuration string (for example `~/.config/ghostty/config`)
    /// on top of [`TerminalConfig::default()`].
    ///
    /// Supports `theme` (single name or `dark:...,light:...`), inline color overrides
    /// (`background`, `foreground`, `cursor-color`, `cursor-text`, `selection-background`,
    /// `selection-foreground`, `palette`), `font-size`, `adjust-cell-height`,
    /// `window-padding-x`/`window-padding-y`, `cursor-style`, `cursor-style-blink`,
    /// `minimum-contrast`, `bold-is-bright`, `font-feature` (`-liga`/`-calt`),
    /// `macos-option-as-alt`, `scrollback-limit`, `clipboard-write`, `clipboard-read`,
    /// `title-report`, `enquiry-response`, `image-storage-limit`, `scroll-to-bottom`,
    /// `mouse-scroll-multiplier`, and `config-file` includes.
    pub fn from_ghostty_str(input: &str) -> Self {
        let mut config = Self::default();
        config.apply_ghostty_str(input);
        config
    }

    /// Reads and parses a Ghostty configuration file from `path`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if `path` cannot be read as UTF-8 text.
    pub fn from_ghostty_file(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)?;
        let mut config = Self::default();
        let base_dir = path.parent();
        config.apply_ghostty_str_inner(&text, base_dir, 0);
        Ok(config)
    }

    /// Loads Ghostty's default user configuration files if present (`$XDG_CONFIG_HOME/ghostty/config`
    /// or `~/.config/ghostty/config`, plus macOS `Library/Application Support/com.mitchellh.ghostty/config`).
    ///
    /// Missing files are ignored and sensible [`TerminalConfig::default()`] values remain intact.
    pub fn load_ghostty_default() -> Self {
        let mut config = Self::default();
        for path in ghostty_config_paths() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                config.apply_ghostty_str_inner(&text, path.parent(), 0);
            }
        }
        config
    }

    /// Applies Ghostty `key = value` configuration lines onto `self` in place.
    pub fn apply_ghostty_str(&mut self, input: &str) {
        self.apply_ghostty_str_inner(input, None, 0);
    }

    fn apply_ghostty_str_inner(&mut self, input: &str, base_dir: Option<&Path>, depth: u8) {
        if depth > 4 {
            return;
        }
        let mut color_overrides: Vec<(String, String)> = Vec::new();
        let mut theme_spec: Option<String> = None;

        for raw_line in input.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                continue;
            };
            let key = raw_key.trim();
            let val = strip_ghostty_quotes(raw_val.trim());

            match key {
                "config-file" => {
                    let optional = val.starts_with('?');
                    let raw_path = val.strip_prefix('?').unwrap_or(val).trim();
                    if raw_path.is_empty() {
                        continue;
                    }
                    let expanded = expand_tilde(raw_path);
                    let resolved = if expanded.is_absolute() {
                        expanded
                    } else if let Some(dir) = base_dir {
                        dir.join(expanded)
                    } else {
                        expanded
                    };
                    if let Ok(nested) = std::fs::read_to_string(&resolved) {
                        self.apply_ghostty_str_inner(&nested, resolved.parent(), depth + 1);
                    } else if !optional {
                        // Ignore unreadable includes without panicking.
                    }
                }
                "theme" => {
                    theme_spec = Some(val.to_owned());
                }
                "foreground"
                | "background"
                | "cursor-color"
                | "cursor-text"
                | "selection-background"
                | "selection-foreground"
                | "search-background"
                | "search-selected-background"
                | "palette" => {
                    color_overrides.push((key.to_owned(), val.to_owned()));
                }
                "font-size" => {
                    if let Ok(sz) = val.parse::<f32>()
                        && sz.is_finite()
                        && sz > 0.0
                    {
                        self.font_size = sz.clamp(6.0, 96.0);
                    }
                }
                "adjust-cell-height" => {
                    if let Some(pct_str) = val.strip_suffix('%') {
                        if let Ok(pct) = pct_str.trim().parse::<f32>()
                            && pct.is_finite()
                        {
                            self.line_height = (1.0 + pct / 100.0).clamp(1.0, 2.5);
                        }
                    } else if let Ok(px) = val.parse::<f32>()
                        && px.is_finite()
                        && self.font_size > 1.0
                    {
                        self.line_height = (1.0 + px / (self.font_size * 1.2)).clamp(1.0, 2.5);
                    }
                }
                "window-padding-x" | "window-padding-y" => {
                    let first = val.split(',').next().unwrap_or(val).trim();
                    if let Ok(pad) = first.parse::<f32>()
                        && pad.is_finite()
                        && pad >= 0.0
                    {
                        self.padding = pad;
                    }
                }
                "cursor-style" => match val.to_ascii_lowercase().as_str() {
                    "block" => self.cursor_style = CursorStyle::Block,
                    "bar" => self.cursor_style = CursorStyle::Bar,
                    "underline" => self.cursor_style = CursorStyle::Underline,
                    "block_hollow" | "hollow" => self.cursor_style = CursorStyle::Hollow,
                    _ => {}
                },
                "cursor-style-blink" => {
                    if let Some(b) = parse_ghostty_bool(val) {
                        self.cursor_blink = b;
                    }
                }
                "minimum-contrast" => {
                    if let Ok(c) = val.parse::<f32>()
                        && c.is_finite()
                    {
                        self.minimum_contrast = c.clamp(1.0, 21.0);
                    }
                }
                "bold-is-bright" => {
                    if let Some(b) = parse_ghostty_bool(val) {
                        self.bold_is_bright = b;
                    }
                }
                "font-feature" => {
                    for token in val.split(',').map(str::trim) {
                        match token {
                            "-liga" | "-calt" | "-dlig" => self.ligatures = false,
                            "+liga" | "+calt" | "liga" | "calt" => self.ligatures = true,
                            _ => {}
                        }
                    }
                }
                "macos-option-as-alt" => match val.to_ascii_lowercase().as_str() {
                    "false" | "no" | "0" => self.option_as_alt = OptionAsAlt::False,
                    "true" | "yes" | "1" => self.option_as_alt = OptionAsAlt::True,
                    "left" => self.option_as_alt = OptionAsAlt::Left,
                    "right" => self.option_as_alt = OptionAsAlt::Right,
                    _ => {}
                },
                "scrollback-limit" => {
                    if let Ok(bytes) = val.parse::<usize>() {
                        self.scrollback_max_bytes = Some(bytes);
                        self.scrollback_lines =
                            if bytes == 0 { 0 } else { (bytes / 1536).max(100) };
                    }
                }
                "clipboard-write" => match val.to_ascii_lowercase().as_str() {
                    "allow" | "true" => self.clipboard_write_allowed = true,
                    "deny" | "false" => self.clipboard_write_allowed = false,
                    _ => {}
                },
                "clipboard-read" => match val.to_ascii_lowercase().as_str() {
                    "allow" | "true" => self.clipboard_read_allowed = true,
                    "deny" | "ask" | "false" => self.clipboard_read_allowed = false,
                    _ => {}
                },
                "title-report" => {
                    if let Some(b) = parse_ghostty_bool(val) {
                        self.title_report = b;
                    }
                }
                "enquiry-response" => {
                    self.enquiry_response =
                        if val.is_empty() { None } else { Some(val.as_bytes().to_vec()) };
                }
                "image-storage-limit" => {
                    if let Ok(bytes) = val.parse::<u64>() {
                        self.kitty_storage_limit_bytes = bytes;
                    }
                }
                "scroll-to-bottom" => {
                    let lower = val.to_ascii_lowercase();
                    if lower.contains("keystroke") {
                        self.scroll_to_bottom_on_input = !lower.contains("no-keystroke");
                    }
                }
                "mouse-scroll-multiplier" => {
                    if let Ok(mult) = val.parse::<f32>()
                        && mult.is_finite()
                        && mult > 0.0
                    {
                        self.scroll_lines_per_notch = (mult * 3.0).clamp(0.5, 30.0);
                    }
                }
                _ => {}
            }
        }

        if let Some(spec) = theme_spec
            && let Some(resolved) = resolve_ghostty_theme_spec(&spec, base_dir)
        {
            self.theme = resolved;
        }

        if !color_overrides.is_empty() {
            match &mut self.theme {
                ThemeSource::Custom(t) => {
                    for (k, v) in &color_overrides {
                        let _ = t.apply_ghostty_entry(k, v);
                    }
                }
                ThemeSource::Adaptive { light, dark } => {
                    for (k, v) in &color_overrides {
                        let _ = light.apply_ghostty_entry(k, v);
                        let _ = dark.apply_ghostty_entry(k, v);
                    }
                }
                ThemeSource::Preset(name) => {
                    let mut base = TerminalTheme::from_name(*name, true);
                    for (k, v) in &color_overrides {
                        let _ = base.apply_ghostty_entry(k, v);
                    }
                    self.theme = ThemeSource::Custom(Box::new(base));
                }
                ThemeSource::FollowCpui => {
                    let mut light = TerminalTheme::from_name(TerminalThemeName::Auto, false);
                    let mut dark = TerminalTheme::from_name(TerminalThemeName::Auto, true);
                    for (k, v) in &color_overrides {
                        let _ = light.apply_ghostty_entry(k, v);
                        let _ = dark.apply_ghostty_entry(k, v);
                    }
                    self.theme =
                        ThemeSource::Adaptive { light: Box::new(light), dark: Box::new(dark) };
                }
            }
        }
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

/// Returns standard Ghostty configuration file paths searched by
/// [`TerminalConfig::load_ghostty_default`].
pub fn ghostty_config_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        paths.push(PathBuf::from(xdg).join("ghostty").join("config"));
    } else if let Some(home) = user_home_dir() {
        paths.push(home.join(".config").join("ghostty").join("config"));
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = user_home_dir() {
        paths.push(
            home.join("Library")
                .join("Application Support")
                .join("com.mitchellh.ghostty")
                .join("config"),
        );
    }
    paths
}

/// Returns standard Ghostty theme directories searched when resolving `theme = <name>`.
pub fn ghostty_theme_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        dirs.push(PathBuf::from(xdg).join("ghostty").join("themes"));
    } else if let Some(home) = user_home_dir() {
        dirs.push(home.join(".config").join("ghostty").join("themes"));
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = user_home_dir() {
        dirs.push(
            home.join("Library")
                .join("Application Support")
                .join("com.mitchellh.ghostty")
                .join("themes"),
        );
    }
    if let Ok(res) = std::env::var("GHOSTTY_RESOURCES_DIR")
        && !res.is_empty()
    {
        dirs.push(PathBuf::from(res).join("themes"));
    }
    dirs
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = user_home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(path)
}

fn parse_ghostty_bool(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" | "on" => Some(true),
        "false" | "no" | "0" | "off" => Some(false),
        _ => None,
    }
}

fn resolve_ghostty_theme_spec(spec: &str, base_dir: Option<&Path>) -> Option<ThemeSource> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }

    // Check for Ghostty adaptive syntax: `dark:<name>,light:<name>` (in either order).
    let mut dark_name: Option<&str> = None;
    let mut light_name: Option<&str> = None;
    for part in spec.split(',') {
        let p = part.trim();
        if let Some(name) = p.strip_prefix("dark:") {
            dark_name = Some(name.trim());
        } else if let Some(name) = p.strip_prefix("light:") {
            light_name = Some(name.trim());
        }
    }
    if dark_name.is_some() || light_name.is_some() {
        let dark = dark_name
            .and_then(|n| resolve_single_ghostty_theme(n, true, base_dir))
            .unwrap_or_else(|| TerminalTheme::from_name(TerminalThemeName::GhosttyDark, true));
        let light = light_name
            .and_then(|n| resolve_single_ghostty_theme(n, false, base_dir))
            .unwrap_or_else(|| TerminalTheme::from_name(TerminalThemeName::GhosttyLight, false));
        return Some(ThemeSource::Adaptive { light: Box::new(light), dark: Box::new(dark) });
    }

    if let Some(preset) = TerminalThemeName::parse(spec)
        && find_ghostty_theme_file(spec, base_dir).is_none()
    {
        return Some(ThemeSource::Preset(preset));
    }

    resolve_single_ghostty_theme(spec, true, base_dir)
        .map(|theme| ThemeSource::Custom(Box::new(theme)))
}

fn resolve_single_ghostty_theme(
    name: &str,
    dark_hint: bool,
    base_dir: Option<&Path>,
) -> Option<TerminalTheme> {
    if let Some(path) = find_ghostty_theme_file(name, base_dir)
        && let Ok(theme) = TerminalTheme::from_ghostty_file(path)
    {
        return Some(theme);
    }
    TerminalThemeName::parse(name).map(|preset| TerminalTheme::from_name(preset, dark_hint))
}

fn find_ghostty_theme_file(name: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let direct = expand_tilde(name);
    if direct.is_file() {
        return Some(direct);
    }
    if let Some(dir) = base_dir {
        let local = dir.join("themes").join(name);
        if local.is_file() {
            return Some(local);
        }
    }
    for dir in ghostty_theme_dirs() {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(feature = "serde")]
mod serde_font_kind {
    use cpui::FontKind;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(kind: &FontKind, serializer: S) -> Result<S::Ok, S::Error> {
        match *kind {
            FontKind::Ui => serializer.serialize_str("ui"),
            FontKind::Mono => serializer.serialize_str("mono"),
            FontKind::Math => serializer.serialize_str("math"),
            FontKind::Custom(id) => serializer.serialize_str(&format!("custom:{id}")),
            _ => serializer.serialize_str("mono"),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<FontKind, D::Error> {
        let s = String::deserialize(deserializer)?;
        match s.trim().to_ascii_lowercase().as_str() {
            "ui" => Ok(FontKind::Ui),
            "mono" => Ok(FontKind::Mono),
            "math" => Ok(FontKind::Math),
            other => {
                if let Some(id_str) = other.strip_prefix("custom:")
                    && let Ok(id) = id_str.parse::<u8>()
                {
                    return Ok(FontKind::Custom(id));
                }
                Err(D::Error::custom(format!("unknown FontKind '{s}'")))
            }
        }
    }
}
