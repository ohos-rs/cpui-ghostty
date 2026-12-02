//! Configuration types and Ghostty config file loader for [`Terminal`](crate::Terminal) and
//! [`GhosttyEngine`](crate::GhosttyEngine).

use std::path::{Path, PathBuf};

use cpui::{FontKind, Key, KeyCode, Shortcut};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::theme::{TerminalTheme, TerminalThemeName, strip_ghostty_quotes};

/// Automatic copy-on-select policy (matching Ghostty's `copy-on-select`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum CopyOnSelect {
    /// Do not automatically copy selections (copy explicitly with `Cmd+C` / `Ctrl+Shift+C`).
    #[default]
    False,
    /// Automatically copy selections to the clipboard when a mouse selection finishes.
    True,
    /// Automatically copy selections directly to the system clipboard.
    Clipboard,
}

/// Key code matched by a custom [`KeyTrigger`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum KeyTriggerCode {
    /// A printable character (matched ASCII case-insensitively).
    Char(char),
    /// Enter / Return.
    Enter,
    /// Tab.
    Tab,
    /// Spacebar.
    Space,
    /// Escape.
    Escape,
    /// Backspace.
    Backspace,
    /// Forward delete.
    Delete,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Home.
    Home,
    /// End.
    End,
    /// `PageUp`.
    PageUp,
    /// `PageDown`.
    PageDown,
    /// Function key `F1..=F12`.
    Function(u8),
}

/// Modifier + key combination for a custom [`KeyBinding`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct KeyTrigger {
    /// Target key.
    pub key: KeyTriggerCode,
    /// Require Ctrl modifier.
    pub ctrl: bool,
    /// Require Shift modifier.
    pub shift: bool,
    /// Require Alt / Option modifier.
    pub alt: bool,
    /// Require Super / Command modifier.
    pub super_key: bool,
}

impl KeyTrigger {
    /// Parses a Ghostty trigger string such as `"ctrl+shift+f"`, `"super+plus"`, or `"alt+up"`.
    pub fn parse(spec: &str) -> Option<Self> {
        let mut ctrl = false;
        let mut shift = false;
        let mut alt = false;
        let mut super_key = false;
        let mut key: Option<KeyTriggerCode> = None;

        for raw in spec.split('+') {
            let tok = raw.trim().to_ascii_lowercase();
            if tok.is_empty() {
                continue;
            }
            match tok.as_str() {
                "ctrl" | "control" => ctrl = true,
                "shift" => shift = true,
                "alt" | "opt" | "option" => alt = true,
                "super" | "cmd" | "command" | "meta" => super_key = true,
                "enter" | "return" => key = Some(KeyTriggerCode::Enter),
                "tab" => key = Some(KeyTriggerCode::Tab),
                "space" => key = Some(KeyTriggerCode::Space),
                "esc" | "escape" => key = Some(KeyTriggerCode::Escape),
                "backspace" | "bksp" => key = Some(KeyTriggerCode::Backspace),
                "delete" | "del" => key = Some(KeyTriggerCode::Delete),
                "up" | "arrow_up" => key = Some(KeyTriggerCode::Up),
                "down" | "arrow_down" => key = Some(KeyTriggerCode::Down),
                "left" | "arrow_left" => key = Some(KeyTriggerCode::Left),
                "right" | "arrow_right" => key = Some(KeyTriggerCode::Right),
                "home" => key = Some(KeyTriggerCode::Home),
                "end" => key = Some(KeyTriggerCode::End),
                "page_up" | "pageup" | "pgup" => key = Some(KeyTriggerCode::PageUp),
                "page_down" | "pagedown" | "pgdn" => key = Some(KeyTriggerCode::PageDown),
                "plus" | "equal" => key = Some(KeyTriggerCode::Char('=')),
                "minus" => key = Some(KeyTriggerCode::Char('-')),
                "zero" => key = Some(KeyTriggerCode::Char('0')),
                other => {
                    if let Some(rest) = other.strip_prefix('f')
                        && let Ok(n) = rest.parse::<u8>()
                        && (1..=12).contains(&n)
                    {
                        key = Some(KeyTriggerCode::Function(n));
                    } else {
                        let mut chars = other.chars();
                        if let (Some(ch), None) = (chars.next(), chars.next()) {
                            key = Some(KeyTriggerCode::Char(ch.to_ascii_lowercase()));
                        } else {
                            return None;
                        }
                    }
                }
            }
        }
        Some(Self { key: key?, ctrl, shift, alt, super_key })
    }

    /// Returns `true` when `shortcut` matches this trigger.
    pub fn matches(&self, shortcut: Shortcut) -> bool {
        if shortcut.mods.ctrl != self.ctrl
            || shortcut.mods.alt != self.alt
            || shortcut.mods.cmd != self.super_key
        {
            return false;
        }
        match (self.key, shortcut.key) {
            (KeyTriggerCode::Char(expected), KeyCode::Char(actual)) => {
                // Allow '+' to match '=' with Shift held, and normalize ASCII letter case.
                if expected == '=' && (actual == '+' || actual == '=') {
                    return self.shift == shortcut.mods.shift || actual == '+';
                }
                if shortcut.mods.shift != self.shift {
                    return false;
                }
                actual.eq_ignore_ascii_case(&expected)
            }
            (KeyTriggerCode::Enter, KeyCode::Named(Key::Enter))
            | (KeyTriggerCode::Tab, KeyCode::Named(Key::Tab))
            | (KeyTriggerCode::Space, KeyCode::Named(Key::Space))
            | (KeyTriggerCode::Escape, KeyCode::Named(Key::Escape))
            | (KeyTriggerCode::Backspace, KeyCode::Named(Key::Backspace))
            | (KeyTriggerCode::Delete, KeyCode::Named(Key::Delete))
            | (KeyTriggerCode::Up, KeyCode::Named(Key::Up))
            | (KeyTriggerCode::Down, KeyCode::Named(Key::Down))
            | (KeyTriggerCode::Left, KeyCode::Named(Key::Left))
            | (KeyTriggerCode::Right, KeyCode::Named(Key::Right))
            | (KeyTriggerCode::Home, KeyCode::Named(Key::Home))
            | (KeyTriggerCode::End, KeyCode::Named(Key::End))
            | (KeyTriggerCode::PageUp, KeyCode::Named(Key::PageUp))
            | (KeyTriggerCode::PageDown, KeyCode::Named(Key::PageDown)) => {
                shortcut.mods.shift == self.shift
            }
            (KeyTriggerCode::Function(n), KeyCode::Named(k)) => {
                shortcut.mods.shift == self.shift
                    && matches!(
                        (n, k),
                        (1, Key::F1)
                            | (2, Key::F2)
                            | (3, Key::F3)
                            | (4, Key::F4)
                            | (5, Key::F5)
                            | (6, Key::F6)
                            | (7, Key::F7)
                            | (8, Key::F8)
                            | (9, Key::F9)
                            | (10, Key::F10)
                            | (11, Key::F11)
                            | (12, Key::F12)
                    )
            }
            _ => false,
        }
    }
}

/// Action executed when a [`KeyBinding`] matches (compatible with Ghostty `keybind` actions).
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum TerminalAction {
    /// Copy active selection as plain text.
    Copy,
    /// Copy active selection formatted as HTML.
    CopyHtml,
    /// Copy active selection formatted with ANSI VT escapes.
    CopyVt,
    /// Select all content in scrollback and active screen.
    SelectAll,
    /// Clear scrollback history.
    ClearScrollback,
    /// Reset terminal state (RIS).
    Reset,
    /// Increase font size by `delta` logical pixels.
    IncreaseFontSize(f32),
    /// Decrease font size by `delta` logical pixels.
    DecreaseFontSize(f32),
    /// Restore font size to the initial configured size.
    ResetFontSize,
    /// Scroll by `pages` (`-1` = page up, `+1` = page down).
    ScrollPage(i32),
    /// Scroll viewport to the top of scrollback.
    ScrollToTop,
    /// Scroll viewport back to the live bottom.
    ScrollToBottom,
    /// Jump across OSC 133 semantic prompts (`< 0` previous, `> 0` next).
    JumpToPrompt(i32),
    /// Open or toggle the built-in search bar.
    ToggleSearch,
    /// Jump to next search match.
    SearchNext,
    /// Jump to previous search match.
    SearchPrev,
    /// Send literal UTF-8 text bytes to the PTY.
    SendText(String),
    /// Send `ESC` (`0x1b`) followed by raw bytes to the PTY.
    SendEsc(String),
    /// Unbind / suppress any built-in handling for this trigger.
    Unbind,
}

/// A custom keyboard shortcut binding (parsed from Ghostty `keybind = <trigger>=<action>`).
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct KeyBinding {
    /// Trigger key combination.
    pub trigger: KeyTrigger,
    /// Action to perform when triggered.
    pub action: TerminalAction,
}

impl KeyBinding {
    /// Parses a Ghostty `keybind` value (`"<trigger>=<action>"`).
    pub fn parse_ghostty(value: &str) -> Option<Self> {
        let (raw_trigger, raw_action) = value.split_once('=')?;
        // Strip optional Ghostty prefixes like `global:` or `unconsumed:`.
        let trigger_part = raw_trigger.trim().rsplit(':').next()?.trim();
        let trigger = KeyTrigger::parse(trigger_part)?;
        let act_str = raw_action.trim();
        let (act_name, act_arg) = match act_str.split_once(':') {
            Some((name, arg)) => (name.trim().to_ascii_lowercase(), Some(arg)),
            None => (act_str.to_ascii_lowercase(), None),
        };
        let action = match act_name.as_str() {
            "copy_to_clipboard" => TerminalAction::Copy,
            "copy_html" => TerminalAction::CopyHtml,
            "copy_vt" => TerminalAction::CopyVt,
            "select_all" => TerminalAction::SelectAll,
            "clear_screen" | "clear_scrollback" => TerminalAction::ClearScrollback,
            "reset" => TerminalAction::Reset,
            "increase_font_size" => {
                let delta = act_arg
                    .and_then(|s| s.trim().parse::<f32>().ok())
                    .filter(|d| d.is_finite() && *d > 0.0)
                    .unwrap_or(1.0);
                TerminalAction::IncreaseFontSize(delta)
            }
            "decrease_font_size" => {
                let delta = act_arg
                    .and_then(|s| s.trim().parse::<f32>().ok())
                    .filter(|d| d.is_finite() && *d > 0.0)
                    .unwrap_or(1.0);
                TerminalAction::DecreaseFontSize(delta)
            }
            "reset_font_size" => TerminalAction::ResetFontSize,
            "scroll_page_up" => TerminalAction::ScrollPage(-1),
            "scroll_page_down" => TerminalAction::ScrollPage(1),
            "scroll_to_top" => TerminalAction::ScrollToTop,
            "scroll_to_bottom" => TerminalAction::ScrollToBottom,
            "jump_to_prompt" => {
                let dir = act_arg.and_then(|s| s.trim().parse::<i32>().ok()).unwrap_or(-1);
                TerminalAction::JumpToPrompt(if dir == 0 { -1 } else { dir })
            }
            "start_search" | "toggle_search" => TerminalAction::ToggleSearch,
            "navigate_search" => match act_arg.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
                Some("previous" | "prev") => TerminalAction::SearchPrev,
                _ => TerminalAction::SearchNext,
            },
            "search_next" => TerminalAction::SearchNext,
            "search_prev" | "search_previous" => TerminalAction::SearchPrev,
            "text" => TerminalAction::SendText(unescape_ghostty_text(act_arg.unwrap_or_default())),
            "esc" => TerminalAction::SendEsc(unescape_ghostty_text(act_arg.unwrap_or_default())),
            "unbind" | "ignore" => TerminalAction::Unbind,
            _ => return None,
        };
        Some(Self { trigger, action })
    }
}

fn unescape_ghostty_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('e') => out.push('\x1b'),
                Some('"') => out.push('"'),
                Some('\'') => out.push('\''),
                Some('\\') => out.push('\\'),
                Some('x') => {
                    let h1 = chars.next();
                    let h2 = chars.next();
                    if let (Some(a), Some(b)) = (h1, h2) {
                        let mut hex = [0u8; 2];
                        if a.is_ascii_hexdigit() && b.is_ascii_hexdigit() {
                            hex[0] = a as u8;
                            hex[1] = b as u8;
                            if let Ok(s) = std::str::from_utf8(&hex)
                                && let Ok(byte) = u8::from_str_radix(s, 16)
                            {
                                out.push(byte as char);
                                continue;
                            }
                        }
                    }
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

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
    /// Inner padding around the terminal grid, in logical pixels (used as fallback when
    /// [`Self::padding_x`] / [`Self::padding_y`] are `None`).
    pub padding: f32,
    /// Optional explicit horizontal inner padding in logical pixels (`window-padding-x`).
    pub padding_x: Option<f32>,
    /// Optional explicit vertical inner padding in logical pixels (`window-padding-y`).
    pub padding_y: Option<f32>,
    /// Background surface opacity (`0.0..=1.0`; `1.0` enables CPUI opaque-surface fast path).
    pub background_opacity: f32,
    /// Opacity factor applied when the terminal is unfocused (`0.15..=1.0`, Ghostty
    /// `unfocused-split-opacity`; `1.0` disables unfocused dimming).
    pub unfocused_opacity: f32,
    /// Cursor fill/stroke opacity (`0.0..=1.0`, Ghostty `cursor-opacity`).
    pub cursor_opacity: f32,
    /// Flash a subtle visual bell overlay when `BEL` (`0x07`) arrives (Ghostty `bell-features`).
    pub visual_bell: bool,
    /// Duration of the visual bell flash in milliseconds.
    pub visual_bell_duration_ms: u64,
    /// Automatically copy selections to the clipboard on mouse selection completion.
    pub copy_on_select: CopyOnSelect,
    /// Custom word boundary codepoints for double-click / word-drag selection (Ghostty
    /// `selection-word-chars`; `None` uses Ghostty's defaults).
    pub selection_word_chars: Option<String>,
    /// Click inside an active OSC 133 shell prompt to reposition the shell cursor via arrow keys.
    pub cursor_click_to_move: bool,
    /// Suppress text hover cursor changes while typing until the pointer moves (Ghostty
    /// `mouse-hide-while-typing`).
    pub mouse_hide_while_typing: bool,
    /// Optional preferred font family name parsed from Ghostty `font-family` (host apps can use
    /// this when registering fonts on [`cpui::Options`]).
    pub font_family: Option<String>,
    /// Hint parsed from Ghostty `font-thicken` (uses slightly stronger glyph contrast/weight hint).
    pub font_thicken: bool,
    /// Enable the built-in floating search bar (`Cmd+F` / `Ctrl+Shift+F`; zero overhead when closed).
    pub built_in_search_bar: bool,
    /// Enable the built-in right-click context menu when mouse tracking is inactive (zero overhead
    /// when closed).
    pub built_in_context_menu: bool,
    /// Optional custom `XTVERSION` (`CSI > q`) response string (`None` uses `libghostty-vt` default).
    pub xtversion: Option<String>,
    /// Optional terminfo entry name used by `libghostty-vt` for `XTGETTCAP` queries.
    pub terminfo_name: Option<String>,
    /// Enable `libghostty-vt`'s custom glyph protocol (`set_glyph_protocol_enabled`).
    pub glyph_protocol_enabled: bool,
    /// Extra off-viewport overscan rows tracked by `libghostty-vt` `RenderState` (above & below).
    pub render_overscan_rows: u16,
    /// Custom keybindings (parsed from Ghostty `keybind = <trigger>=<action>`), evaluated before
    /// built-in terminal shortcuts.
    pub keybinds: Vec<KeyBinding>,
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
            padding_x: None,
            padding_y: None,
            background_opacity: 1.0,
            unfocused_opacity: 1.0,
            cursor_opacity: 1.0,
            visual_bell: false,
            visual_bell_duration_ms: 140,
            copy_on_select: CopyOnSelect::False,
            selection_word_chars: None,
            cursor_click_to_move: true,
            mouse_hide_while_typing: false,
            font_family: None,
            font_thicken: false,
            built_in_search_bar: true,
            built_in_context_menu: true,
            xtversion: None,
            terminfo_name: None,
            glyph_protocol_enabled: false,
            render_overscan_rows: 0,
            keybinds: Vec::new(),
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

    /// Sets the uniform inner padding around the cell grid in logical pixels.
    #[must_use]
    pub fn padding(mut self, padding: f32) -> Self {
        self.padding = padding.max(0.0);
        self.padding_x = None;
        self.padding_y = None;
        self
    }

    /// Sets independent horizontal and vertical inner padding in logical pixels.
    #[must_use]
    pub fn padding_xy(mut self, x: f32, y: f32) -> Self {
        let px = x.max(0.0);
        let py = y.max(0.0);
        self.padding = px;
        self.padding_x = Some(px);
        self.padding_y = Some(py);
        self
    }

    /// Returns effective `(padding_x, padding_y)` in logical pixels.
    #[inline]
    pub fn effective_padding(&self) -> (f32, f32) {
        (
            self.padding_x.unwrap_or(self.padding).max(0.0),
            self.padding_y.unwrap_or(self.padding).max(0.0),
        )
    }

    /// Sets background surface opacity (`0.0..=1.0`).
    #[must_use]
    pub fn background_opacity(mut self, opacity: f32) -> Self {
        self.background_opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// Sets unfocused terminal dimming opacity (`0.15..=1.0`; `1.0` disables).
    #[must_use]
    pub fn unfocused_opacity(mut self, opacity: f32) -> Self {
        self.unfocused_opacity = opacity.clamp(0.15, 1.0);
        self
    }

    /// Sets cursor opacity (`0.0..=1.0`).
    #[must_use]
    pub fn cursor_opacity(mut self, opacity: f32) -> Self {
        self.cursor_opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// Enables or disables the built-in visual bell flash on `BEL` (`0x07`).
    #[must_use]
    pub fn visual_bell(mut self, enabled: bool) -> Self {
        self.visual_bell = enabled;
        self
    }

    /// Sets the automatic copy-on-select policy.
    #[must_use]
    pub fn copy_on_select(mut self, policy: CopyOnSelect) -> Self {
        self.copy_on_select = policy;
        self
    }

    /// Sets custom word boundary characters for double-click / word-drag selection.
    #[must_use]
    pub fn selection_word_chars(mut self, chars: Option<impl Into<String>>) -> Self {
        self.selection_word_chars = chars.map(Into::into);
        self
    }

    /// Enables or disables clicking inside an OSC 133 prompt to move the shell cursor.
    #[must_use]
    pub fn cursor_click_to_move(mut self, enabled: bool) -> Self {
        self.cursor_click_to_move = enabled;
        self
    }

    /// Enables or disables hiding hover cursor hints while typing.
    #[must_use]
    pub fn mouse_hide_while_typing(mut self, enabled: bool) -> Self {
        self.mouse_hide_while_typing = enabled;
        self
    }

    /// Enables or disables the built-in floating search bar (`Cmd+F` / `Ctrl+Shift+F`).
    #[must_use]
    pub fn built_in_search_bar(mut self, enabled: bool) -> Self {
        self.built_in_search_bar = enabled;
        self
    }

    /// Enables or disables the built-in right-click context menu.
    #[must_use]
    pub fn built_in_context_menu(mut self, enabled: bool) -> Self {
        self.built_in_context_menu = enabled;
        self
    }

    /// Sets a custom `XTVERSION` (`CSI > q`) response string.
    #[must_use]
    pub fn xtversion(mut self, version: Option<impl Into<String>>) -> Self {
        self.xtversion = version.map(Into::into);
        self
    }

    /// Sets a custom terminfo name for `libghostty-vt` `XTGETTCAP` queries.
    #[must_use]
    pub fn terminfo_name(mut self, name: Option<impl Into<String>>) -> Self {
        self.terminfo_name = name.map(Into::into);
        self
    }

    /// Enables or disables `libghostty-vt`'s custom glyph protocol.
    #[must_use]
    pub fn glyph_protocol_enabled(mut self, enabled: bool) -> Self {
        self.glyph_protocol_enabled = enabled;
        self
    }

    /// Sets extra off-viewport overscan rows tracked by `RenderState` (above and below).
    #[must_use]
    pub fn render_overscan_rows(mut self, rows: u16) -> Self {
        self.render_overscan_rows = rows;
        self
    }

    /// Appends a custom [`KeyBinding`].
    #[must_use]
    pub fn keybind(mut self, binding: KeyBinding) -> Self {
        self.keybinds.push(binding);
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
                "window-padding-x" => {
                    let first = val.split(',').next().unwrap_or(val).trim();
                    if let Ok(pad) = first.parse::<f32>()
                        && pad.is_finite()
                        && pad >= 0.0
                    {
                        self.padding_x = Some(pad);
                        self.padding = pad;
                    }
                }
                "window-padding-y" => {
                    let first = val.split(',').next().unwrap_or(val).trim();
                    if let Ok(pad) = first.parse::<f32>()
                        && pad.is_finite()
                        && pad >= 0.0
                    {
                        self.padding_y = Some(pad);
                    }
                }
                "background-opacity" => {
                    if let Ok(op) = val.parse::<f32>()
                        && op.is_finite()
                    {
                        self.background_opacity = op.clamp(0.0, 1.0);
                    }
                }
                "unfocused-split-opacity" => {
                    if let Ok(op) = val.parse::<f32>()
                        && op.is_finite()
                    {
                        self.unfocused_opacity = op.clamp(0.15, 1.0);
                    }
                }
                "cursor-opacity" => {
                    if let Ok(op) = val.parse::<f32>()
                        && op.is_finite()
                    {
                        self.cursor_opacity = op.clamp(0.0, 1.0);
                    }
                }
                "bell-features" => {
                    for token in val.split(',').map(|s| s.trim().to_ascii_lowercase()) {
                        match token.as_str() {
                            "visual" | "border" | "attention" => self.visual_bell = true,
                            "no-visual" | "none" => self.visual_bell = false,
                            _ => {}
                        }
                    }
                }
                "copy-on-select" => match val.to_ascii_lowercase().as_str() {
                    "false" | "no" | "0" => self.copy_on_select = CopyOnSelect::False,
                    "true" | "yes" | "1" => self.copy_on_select = CopyOnSelect::True,
                    "clipboard" => self.copy_on_select = CopyOnSelect::Clipboard,
                    _ => {}
                },
                "selection-word-chars" => {
                    self.selection_word_chars =
                        if val.is_empty() { None } else { Some(unescape_ghostty_text(val)) };
                }
                "cursor-click-to-move" => {
                    if let Some(b) = parse_ghostty_bool(val) {
                        self.cursor_click_to_move = b;
                    }
                }
                "mouse-hide-while-typing" => {
                    if let Some(b) = parse_ghostty_bool(val) {
                        self.mouse_hide_while_typing = b;
                    }
                }
                "font-family" => {
                    self.font_family = if val.is_empty() { None } else { Some(val.to_owned()) };
                }
                "font-thicken" => {
                    if let Some(b) = parse_ghostty_bool(val) {
                        self.font_thicken = b;
                    }
                }
                "keybind" => {
                    if val.eq_ignore_ascii_case("clear") {
                        self.keybinds.clear();
                    } else if let Some(binding) = KeyBinding::parse_ghostty(val) {
                        // Replace any earlier binding with the same trigger so later lines win.
                        if let Some(slot) =
                            self.keybinds.iter_mut().find(|b| b.trigger == binding.trigger)
                        {
                            *slot = binding;
                        } else {
                            self.keybinds.push(binding);
                        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_extended_ghostty_keys_and_keybinds() {
        let cfg = TerminalConfig::from_ghostty_str(
            r#"
            window-padding-x = 14
            window-padding-y = 6
            background-opacity = 0.85
            unfocused-split-opacity = 0.7
            cursor-opacity = 0.9
            bell-features = visual
            copy-on-select = clipboard
            selection-word-chars = " \t\"'()[]"
            cursor-click-to-move = false
            mouse-hide-while-typing = true
            font-family = JetBrains Mono
            font-thicken = true
            keybind = ctrl+shift+r=reset
            keybind = alt+x=text:\x1b[A\n
            keybind = ctrl+shift+z=jump_to_prompt:-1
            keybind = super+k=unbind
            "#,
        );

        assert_eq!(cfg.effective_padding(), (14.0, 6.0));
        assert!((cfg.background_opacity - 0.85).abs() < 1e-4);
        assert!((cfg.unfocused_opacity - 0.7).abs() < 1e-4);
        assert!((cfg.cursor_opacity - 0.9).abs() < 1e-4);
        assert!(cfg.visual_bell);
        assert_eq!(cfg.copy_on_select, CopyOnSelect::Clipboard);
        assert_eq!(cfg.selection_word_chars.as_deref(), Some(" \t\"'()[]"));
        assert!(!cfg.cursor_click_to_move);
        assert!(cfg.mouse_hide_while_typing);
        assert_eq!(cfg.font_family.as_deref(), Some("JetBrains Mono"));
        assert!(cfg.font_thicken);
        assert_eq!(cfg.keybinds.len(), 4);
        assert_eq!(cfg.keybinds[0].action, TerminalAction::Reset);
        assert_eq!(cfg.keybinds[1].action, TerminalAction::SendText(String::from("\x1b[A\n")));
        assert_eq!(cfg.keybinds[2].action, TerminalAction::JumpToPrompt(-1));
        assert_eq!(cfg.keybinds[3].action, TerminalAction::Unbind);
    }
}
