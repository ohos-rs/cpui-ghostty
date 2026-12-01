//! Low-memory, high-performance Ghostty (`libghostty-vt`) terminal integration for [`cpui`].
//!
//! Combines Ghostty's Zig/C SIMD VT engine (`libghostty-vt`), CPUI's pure-CPU parallel cell
//! renderer ([`cpui::Frame`]), Winc's terminal typography polish (WCAG minimum contrast,
//! pixel-exact block elements and Powerline separators, curly underlines, inline IME preedit), and
//! `nsh-ghostty`'s protocol coverage (DEC 2026 synchronized output, OSC 133 semantic prompts,
//! OSC 8 + automatic URL/file-path links, OSC 52 clipboard, Kitty Keyboard Protocol, and optional
//! Kitty Graphics Protocol).
//!
//! # Low-Memory & High-Performance Guarantees
//!
//! - **Zero GPU context**: renders directly onto [`cpui::Frame`] reusing CPUI's glyph cache and
//!   parallel band compositor.
//! - **Zero idle CPU & zero steady-state allocations**: pairs [`cpui::Ui::custom`] with
//!   `CustomOptions::new().opaque().revision(...)` and an in-place reusable [`ViewportBuffer`] slot
//!   pool so idle frames skip redraw completely and scrolling/partial updates perform zero heap
//!   allocations.
//! - **Bounded memory**: configurable scrollback byte ceiling, bounded LRU Kitty Graphics RGBA
//!   cache, and a 256 KiB backpressured PTY queue with coalesced [`cpui::Waker`] notifications.
//!
//! # Quick Start
//!
//! ```no_run
//! # #[cfg(feature = "pty")]
//! # {
//! use cpui::{App, Frame, Options, Rect, Ui};
//! use cpui_ghostty::prelude::*;
//!
//! struct ShellApp {
//!     terminal: Terminal,
//! }
//!
//! impl App for ShellApp {
//!     fn ui(&mut self, ui: &mut Ui<'_>) {
//!         let resp = self.terminal.show(ui);
//!         if let Some(title) = resp.title_changed {
//!             ui.set_title(title);
//!         }
//!         if !resp.alive {
//!             ui.quit();
//!         }
//!     }
//!
//!     fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
//!         self.terminal.paint_if(tag, frame, rect);
//!     }
//! }
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let config = TerminalConfig::new()
//!         .theme_preset(TerminalThemeName::TokyoNight)
//!         .font_size(14.0);
//!     let terminal = Terminal::spawn_shell(config)?;
//!     cpui::run(Options::new("CPUI Ghostty").size(960, 620), ShellApp { terminal })?;
//!     Ok(())
//! }
//! # }
//! ```

mod config;
mod engine;
mod input;
#[cfg(feature = "pty")]
mod pty;
mod render;
mod theme;
mod widget;

use std::path::PathBuf;

pub use config::{CursorStyle, OptionAsAlt, TerminalConfig, ThemeSource};
pub use engine::{
    BgSpan, CachedRow, CellAttrs, CellRun, DetectedLink, DetectedLinkKind, GhosttyEngine,
    HighlightSpan, ImageLayerKind, MemoryUsage, MouseButton, ProgressState, ScrollbarInfo,
    SemanticPromptKind, StyleFlags, TerminalEvent, UnderlineKind, ViewportBuffer, ViewportCursor,
};
#[cfg(feature = "kitty-graphics")]
pub use engine::{ImagePlacement, ImageTexture};
pub use input::{InputOutcome, LocalAction, TERMINAL_KEYS, translate_frame_input};
#[cfg(feature = "pty")]
pub use pty::{DEFAULT_MAX_PENDING_BYTES, PtyConfig, PtySession, default_shell_program};
pub use render::{
    CellMetrics, PaintOverlay, PaintScratch, SCROLLBAR_MARGIN, SCROLLBAR_MIN_THUMB,
    SCROLLBAR_WIDTH, ime_caret_rect, paint_terminal,
};
pub use theme::{
    Rgb, TerminalTheme, TerminalThemeName, build_palette_256, contrast_ratio, ensure_contrast,
    luminance,
};
pub use widget::{Terminal, TerminalResponse};

/// Returns the linked `libghostty-vt` version string.
pub fn vt_version() -> &'static str {
    ghostty_vt::build_info::version_string()
        .unwrap_or_else(|_| ghostty_vt::build_info::pinned_version())
}

/// Returns `true` when `text` is safe to paste without injecting newlines or breaking out of
/// bracketed paste mode.
pub fn is_paste_safe(text: &str) -> bool {
    ghostty_vt::paste::is_safe(text)
}

/// Returns the filesystem directory containing Ghostty's bundled `xterm-ghostty` terminfo entries,
/// if available.
pub fn terminfo_dir() -> Option<PathBuf> {
    ghostty_vt::terminfo::dir().ok()
}

/// Returns the filesystem directory containing Ghostty's bundled shell integration scripts, if
/// available.
pub fn shell_integration_dir() -> Option<PathBuf> {
    ghostty_vt::shell_integration::resources_dir().ok()
}

/// Convenient glob import for everyday `cpui-ghostty` usage.
pub mod prelude {
    pub use crate::{
        CellMetrics, CursorStyle, DetectedLink, DetectedLinkKind, GhosttyEngine, ImageLayerKind,
        MemoryUsage, MouseButton, OptionAsAlt, ProgressState, Rgb, ScrollbarInfo,
        SemanticPromptKind, Terminal, TerminalConfig, TerminalEvent, TerminalResponse,
        TerminalTheme, TerminalThemeName, ThemeSource, UnderlineKind,
    };
    #[cfg(feature = "pty")]
    pub use crate::{PtyConfig, PtySession};
}
