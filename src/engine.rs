//! Low-memory, high-performance `libghostty-vt` terminal engine.
//!
//! Designed specifically for CPUI's immediate-mode CPU architecture:
//! - Maintains a single in-place reusable [`ViewportBuffer`] backed by a slot pool of size `rows`.
//! - Untouched rows preserve their slot via `RowId` lookup with zero cell iteration and zero
//!   allocations, even while scrolling continuously.
//! - Each [`CachedRow`] stores all cell text in a single contiguous [`String`] arena instead of
//!   per-run heap strings, keeping viewport memory at ~10-16 KiB for a 120x40 grid.
//! - Supports DEC 2026 synchronized output, OSC 133 semantic prompts, OSC 8 + automatic URL /
//!   file-path links, OSC 52 clipboard write & read, Kitty Graphics Protocol (feature-gated),
//!   scrollback search, selection, binary snapshots, and Kitty/xterm key + mouse encoding.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use unicode_width::UnicodeWidthChar;

use crate::config::{CursorStyle, OptionAsAlt, TerminalConfig};
use crate::theme::{Rgb, TerminalTheme};

#[cfg(feature = "kitty-graphics")]
use std::collections::HashMap;
#[cfg(feature = "kitty-graphics")]
use std::sync::Arc;

use ghostty_vt::{
    Event as VtEvent, RenderState, Terminal, TerminalOptions, fmt, focus,
    key::{self, KittyKeyFlags},
    mouse, paste,
    render::{self, CellIterator, CursorVisualStyle, Dirty, Overscan, RowIterator},
    screen::{CellContentTag, CellWide, RowSemanticPrompt, Screen, TrackedGridRef},
    search::Search,
    selection::{
        self, FormatOptions, SelectLineOptions, SelectWordBetweenOptions, SelectWordOptions,
        Selection,
        gesture::{
            Autoscroll as VtAutoscroll, AutoscrollTickEvent, DeepPressEvent, DragEvent,
            Geometry as VtGestureGeometry, Gesture, PressEvent, ReleaseEvent,
        },
    },
    snapshot,
    style::{Palette, RgbColor, StyleColor, Underline},
    terminal::{
        ClipboardWritePolicy, ColorScheme, CompressionActivity,
        CompressionMode as VtCompressionMode, CompressionResult as VtCompressionResult,
        ConformanceLevel, CursorStyle as VtCursorStyle, DeviceAttributeFeature, DeviceAttributes,
        DeviceType, Mode, ModeKind, Point, PointCoordinate, PointSpace, PrimaryDeviceAttributes,
        ProgressState as VtProgressState, ScrollViewport, SecondaryDeviceAttributes,
        TertiaryDeviceAttributes,
    },
};

#[cfg(feature = "kitty-graphics")]
use ghostty_vt::{
    kitty::graphics::{
        ImageFormat as VtImageFormat, PlacementIterator, RustPngDecoder, set_png_decoder,
    },
    render::{ImageIterator, ImageLayer},
};

/// Underline decoration style for a terminal cell run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UnderlineKind {
    /// No underline.
    #[default]
    None = 0,
    /// Single straight underline (SGR 4 / 4:1).
    Single = 1,
    /// Double straight underline (SGR 4:2).
    Double = 2,
    /// Curly / wavy undercurl (SGR 4:3).
    Curly = 3,
    /// Dotted underline (SGR 4:4).
    Dotted = 4,
    /// Dashed underline (SGR 4:5).
    Dashed = 5,
}

/// Compact 16-bit packed attribute flags (bold, italic, faint, blink, inverse, invisible,
/// strikethrough, overline, plus 3-bit [`UnderlineKind`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StyleFlags(u16);

impl StyleFlags {
    const BOLD: u16 = 1 << 0;
    const ITALIC: u16 = 1 << 1;
    const FAINT: u16 = 1 << 2;
    const BLINK: u16 = 1 << 3;
    const INVERSE: u16 = 1 << 4;
    const INVISIBLE: u16 = 1 << 5;
    const STRIKETHROUGH: u16 = 1 << 6;
    const OVERLINE: u16 = 1 << 7;
    const UNDERLINE_SHIFT: u16 = 8;
    const UNDERLINE_MASK: u16 = 0b111 << Self::UNDERLINE_SHIFT;

    /// Returns `true` if bold (SGR 1) is set.
    #[inline]
    pub const fn bold(self) -> bool {
        self.0 & Self::BOLD != 0
    }

    /// Returns `true` if italic (SGR 3) is set.
    #[inline]
    pub const fn italic(self) -> bool {
        self.0 & Self::ITALIC != 0
    }

    /// Returns `true` if faint/dim (SGR 2) is set.
    #[inline]
    pub const fn faint(self) -> bool {
        self.0 & Self::FAINT != 0
    }

    /// Returns `true` if blink (SGR 5) is set.
    #[inline]
    pub const fn blink(self) -> bool {
        self.0 & Self::BLINK != 0
    }

    /// Returns `true` if inverse video (SGR 7) is set.
    #[inline]
    pub const fn inverse(self) -> bool {
        self.0 & Self::INVERSE != 0
    }

    /// Returns `true` if invisible/concealed (SGR 8) is set.
    #[inline]
    pub const fn invisible(self) -> bool {
        self.0 & Self::INVISIBLE != 0
    }

    /// Returns `true` if strikethrough (SGR 9) is set.
    #[inline]
    pub const fn strikethrough(self) -> bool {
        self.0 & Self::STRIKETHROUGH != 0
    }

    /// Returns `true` if overline (SGR 53) is set.
    #[inline]
    pub const fn overline(self) -> bool {
        self.0 & Self::OVERLINE != 0
    }

    /// Returns the underline decoration kind (SGR 4 / 4:x).
    #[inline]
    pub const fn underline(self) -> UnderlineKind {
        match (self.0 & Self::UNDERLINE_MASK) >> Self::UNDERLINE_SHIFT {
            1 => UnderlineKind::Single,
            2 => UnderlineKind::Double,
            3 => UnderlineKind::Curly,
            4 => UnderlineKind::Dotted,
            5 => UnderlineKind::Dashed,
            _ => UnderlineKind::None,
        }
    }

    /// Returns `true` if any underline, strikethrough, or overline decoration is enabled.
    #[inline]
    pub const fn has_decoration(self) -> bool {
        self.strikethrough() || self.overline() || !matches!(self.underline(), UnderlineKind::None)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        bold: bool,
        italic: bool,
        faint: bool,
        blink: bool,
        inverse: bool,
        invisible: bool,
        strikethrough: bool,
        overline: bool,
        underline: UnderlineKind,
    ) -> Self {
        let mut bits = 0u16;
        if bold {
            bits |= Self::BOLD;
        }
        if italic {
            bits |= Self::ITALIC;
        }
        if faint {
            bits |= Self::FAINT;
        }
        if blink {
            bits |= Self::BLINK;
        }
        if inverse {
            bits |= Self::INVERSE;
        }
        if invisible {
            bits |= Self::INVISIBLE;
        }
        if strikethrough {
            bits |= Self::STRIKETHROUGH;
        }
        if overline {
            bits |= Self::OVERLINE;
        }
        bits |= (underline as u16) << Self::UNDERLINE_SHIFT;
        Self(bits)
    }
}

/// Compact resolved visual attributes shared by every cell in a [`CellRun`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CellAttrs {
    /// Resolved foreground RGB color, or `None` for the terminal's default foreground.
    pub fg: Option<Rgb>,
    /// Resolved background RGB color, or `None` for the terminal's default background.
    pub bg: Option<Rgb>,
    /// Resolved underline RGB color, or `None` to inherit the effective foreground.
    pub underline_color: Option<Rgb>,
    /// Optional ANSI 0..=7 palette index of `fg` (for `bold_is_bright` promotion).
    pub fg_ansi_base: Option<u8>,
    /// Packed boolean and underline style flags.
    pub flags: StyleFlags,
}

/// A contiguous horizontal span of cells sharing the same style inside a [`CachedRow`].
///
/// Stores a `(text_start, text_len)` byte slice into [`CachedRow::text`] rather than an owned
/// [`String`], eliminating per-run heap allocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellRun {
    /// Starting 0-based column index.
    pub col: u16,
    /// Total cell width of this run.
    pub cols: u16,
    /// Starting byte offset into [`CachedRow::text`].
    pub text_start: u32,
    /// Byte length inside [`CachedRow::text`].
    pub text_len: u32,
    /// Visual style attributes for this run.
    pub attrs: CellAttrs,
    /// True when the run contains only single-cell printable ASCII bytes (fast paint path).
    pub ascii_narrow: bool,
    /// True when the run contains ASCII operator characters eligible for font ligatures.
    pub has_ligature_chars: bool,
}

/// A merged horizontal span of cells sharing a non-default background color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BgSpan {
    /// Starting 0-based column index.
    pub col: u16,
    /// Width in terminal grid cells.
    pub cols: u16,
    /// Resolved background RGB color.
    pub color: Rgb,
}

/// OSC 133 semantic shell prompt classification for a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SemanticPromptKind {
    /// Regular output row.
    #[default]
    None,
    /// Primary shell prompt row (`OSC 133 ; A`).
    Prompt,
    /// Secondary / continuation prompt row.
    Continuation,
}

/// Reusable render-ready snapshot of one visible viewport row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CachedRow {
    /// Opaque stable row identity reported by `libghostty-vt`.
    pub id: [u64; 2],
    /// Whether this row soft-wraps into the next row.
    pub wrapped: bool,
    /// Inclusive `(start_col, end_col)` selection range on this row, if any.
    pub selection: Option<(u16, u16)>,
    /// OSC 133 semantic prompt classification.
    pub semantic_prompt: SemanticPromptKind,
    /// Merged non-default cell background spans.
    pub bgs: Vec<BgSpan>,
    /// Merged styled text runs referencing slices of [`Self::text`].
    pub runs: Vec<CellRun>,
    /// Flat UTF-8 arena storing the text of every [`CellRun`] in this row.
    pub text: String,
}

impl CachedRow {
    /// Returns the UTF-8 text slice belonging to `run`.
    #[inline]
    pub fn run_text(&self, run: &CellRun) -> &str {
        let start = run.text_start as usize;
        let end = start + run.text_len as usize;
        &self.text[start..end]
    }

    fn clear_for_reuse(&mut self) {
        self.id = [0, 0];
        self.wrapped = false;
        self.selection = None;
        self.semantic_prompt = SemanticPromptKind::None;
        self.bgs.clear();
        self.runs.clear();
        self.text.clear();
    }

    fn heap_bytes(&self) -> usize {
        self.bgs.capacity() * std::mem::size_of::<BgSpan>()
            + self.runs.capacity() * std::mem::size_of::<CellRun>()
            + self.text.capacity()
    }

    fn shrink_to_fit(&mut self) {
        self.bgs.shrink_to_fit();
        self.runs.shrink_to_fit();
        self.text.shrink_to_fit();
    }

    fn same_content(&self, other: &Self) -> bool {
        self.wrapped == other.wrapped
            && self.selection == other.selection
            && self.semantic_prompt == other.semantic_prompt
            && self.bgs == other.bgs
            && self.runs == other.runs
            && self.text == other.text
    }
}

/// Output format supported by `libghostty-vt`'s terminal formatter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FormatKind {
    /// Plain UTF-8 text without escape sequences.
    #[default]
    Plain,
    /// VT/ANSI escape stream preserving colors, styles, and OSC 8 hyperlinks.
    Vt,
    /// HTML markup with inline CSS styles.
    Html,
}

/// Amount of scrollback page memory compression to perform in `libghostty-vt`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CompressionMode {
    /// Bounded incremental compression step suitable for idle frame scheduling.
    #[default]
    Incremental,
    /// Synchronously inspect and compress every currently eligible scrollback page.
    Full,
}

/// Outcome of a `libghostty-vt` scrollback memory compression pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompressionResult {
    /// Page reclamation/compression is not supported on this target.
    Unsupported,
    /// More incremental compression work remains.
    Pending,
    /// All currently eligible pages have been processed.
    Complete,
}

/// Render-ready cursor state in viewport coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewportCursor {
    /// 0-based viewport column.
    pub col: u16,
    /// 0-based viewport row.
    pub row: u16,
    /// Whether the cursor is visible according to DEC mode 25.
    pub visible: bool,
    /// Whether the cursor lies inside the currently visible viewport.
    pub in_viewport: bool,
    /// Whether the cursor requests blinking.
    pub blinking: bool,
    /// Whether `libghostty-vt` classifies the cursor as resting inside a password input field.
    pub password_input: bool,
    /// Visual cursor shape.
    pub style: CursorStyle,
    /// True when the cursor rests on the trailing half of a wide character.
    pub at_wide_tail: bool,
}

/// A viewport-relative highlight span (used for scrollback search matches).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HighlightSpan {
    /// 0-based viewport row.
    pub row: u16,
    /// Inclusive starting column.
    pub start_col: u16,
    /// Inclusive ending column.
    pub end_col: u16,
    /// True when this span belongs to the active search match.
    pub active: bool,
}

/// Scrollback and viewport geometry for scrollbar rendering and anchoring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollbarInfo {
    /// Total rows in the active screen including scrollback.
    pub total: u64,
    /// 0-based offset of the viewport top row from the top of scrollback.
    pub offset: u64,
    /// Visible viewport height in rows.
    pub len: u64,
}

impl ScrollbarInfo {
    /// Returns `true` when the viewport is pinned to the live bottom.
    #[inline]
    pub const fn at_bottom(self) -> bool {
        self.offset.saturating_add(self.len) >= self.total
    }
}

/// Z-order layer for an inline Kitty Graphics image placement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ImageLayerKind {
    /// Drawn beneath terminal cell backgrounds (`z < i32::MIN / 2`).
    BelowBackground,
    /// Drawn above cell backgrounds and beneath terminal text (`i32::MIN / 2 <= z < 0`).
    BelowText,
    /// Drawn above terminal text (`z >= 0`).
    #[default]
    AboveText,
}

/// Decoded straight-alpha RGBA8 pixel buffer for one inline image.
#[cfg(feature = "kitty-graphics")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageTexture {
    /// Image identifier referenced by [`ImagePlacement::image_id`].
    pub id: u32,
    /// Monotonic generation stamp for cache invalidation.
    pub generation: u64,
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// Straight-alpha RGBA8 pixels (`width * height * 4`).
    pub rgba: Arc<[u8]>,
}

/// Viewport-relative geometry and z-ordering for one visible Kitty Graphics placement.
#[cfg(feature = "kitty-graphics")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImagePlacement {
    /// Image identifier matching [`ImageTexture::id`].
    pub image_id: u32,
    /// Generation stamp matching [`ImageTexture::generation`].
    pub image_generation: u64,
    /// Placement identifier (`0` if unspecified).
    pub placement_id: u32,
    /// Z-order layer relative to backgrounds and text.
    pub layer: ImageLayerKind,
    /// Fine z-index ordering within [`Self::layer`].
    pub z: i32,
    /// 0-based viewport column of the top-left corner (may be negative).
    pub viewport_col: i32,
    /// 0-based viewport row of the top-left corner (may be negative).
    pub viewport_row: i32,
    /// Placement width in grid columns.
    pub grid_cols: u32,
    /// Placement height in grid rows.
    pub grid_rows: u32,
    /// Horizontal pixel offset within the top-left cell.
    pub cell_offset_x: u32,
    /// Vertical pixel offset within the top-left cell.
    pub cell_offset_y: u32,
    /// Target rendered width in pixels (`0` derives from `grid_cols * cell_w`).
    pub pixel_width: u32,
    /// Target rendered height in pixels (`0` derives from `grid_rows * cell_h`).
    pub pixel_height: u32,
    /// Source crop x origin in image pixels.
    pub source_x: u32,
    /// Source crop y origin in image pixels.
    pub source_y: u32,
    /// Source crop width in image pixels (`0` = full width).
    pub source_width: u32,
    /// Source crop height in image pixels (`0` = full height).
    pub source_height: u32,
}

/// Classification of a clickable link detected at a terminal cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DetectedLinkKind {
    /// Explicit OSC 8 terminal hyperlink escape sequence.
    Osc8,
    /// Automatically detected URL (`http://`, `https://`, `file://`, `mailto:`).
    Url,
    /// Automatically detected source file path with `:line[:col]`.
    FilePath,
}

/// Clickable link or source file reference detected at a viewport cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedLink {
    /// Resolved target URL or file path.
    pub url: String,
    /// 0-based viewport row containing the link.
    pub row: u16,
    /// Inclusive 0-based starting column on `row`.
    pub start_col: u16,
    /// Inclusive 0-based ending column on `row`.
    pub end_col: u16,
    /// Link classification.
    pub kind: DetectedLinkKind,
}

/// OSC 9;4 taskbar / command progress state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProgressState {
    /// Remove any active progress indicator.
    Remove,
    /// Determinate progress percentage (`0..=100`).
    Set,
    /// Error progress state.
    Error,
    /// Indeterminate / pulsing progress state.
    Indeterminate,
    /// Paused progress state.
    Pause,
}

/// High-level side-effect event produced while feeding VT bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalEvent {
    /// Bytes to write back to the PTY (DA/DSR/OSC query responses).
    PtyWrite(Vec<u8>),
    /// Terminal title changed via OSC 0 / OSC 2.
    TitleChanged(String),
    /// Working directory changed via OSC 7 / OSC 9 / OSC 1337.
    PwdChanged(String),
    /// Terminal bell (`0x07`).
    Bell,
    /// Program wrote text to the clipboard via OSC 52 / OSC 5522.
    ClipboardWrite(String),
    /// Program requested reading the clipboard via OSC 52 `?` query.
    ClipboardRead {
        /// Clipboard target selection (e.g. `"c"` or `"p"`).
        location: String,
    },
    /// Program emitted a desktop notification (OSC 9 / OSC 777).
    DesktopNotification {
        /// Notification title (may be empty).
        title: String,
        /// Notification body text.
        body: String,
    },
    /// Program reported command progress (OSC 9;4).
    ProgressReport {
        /// Progress indicator state.
        state: ProgressState,
        /// Optional percentage in `0..=100`.
        progress: Option<u8>,
    },
    /// Synchronized output (DEC mode 2026) entered (`true`) or exited (`false`).
    RenderHold(bool),
}

/// Mouse button or scroll wheel action for terminal mouse protocol encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// Primary (left) mouse button.
    Left,
    /// Middle mouse button.
    Middle,
    /// Secondary (right) mouse button.
    Right,
    /// Scroll wheel up.
    WheelUp,
    /// Scroll wheel down.
    WheelDown,
    /// Scroll wheel left.
    WheelLeft,
    /// Scroll wheel right.
    WheelRight,
}

/// Direction requested by `libghostty-vt`'s native selection gesture when dragging past the
/// viewport edges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AutoscrollDirection {
    /// No edge autoscroll requested.
    #[default]
    None,
    /// Autoscroll upward into scrollback.
    Up,
    /// Autoscroll downward toward the live bottom.
    Down,
}

/// Surface geometry passed to `libghostty-vt`'s native selection gesture engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GestureGeometry {
    /// Terminal width in columns.
    pub columns: u32,
    /// Width of one cell in surface logical pixels.
    pub cell_width: u32,
    /// Left grid padding in surface logical pixels.
    pub padding_left: u32,
    /// Height of the terminal surface in logical pixels.
    pub screen_height: u32,
}

/// Result of a native `libghostty-vt` selection gesture press event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GesturePressOutcome {
    /// Detected repeat click count (`1` = single, `2` = double, `3` = triple).
    pub click_count: u8,
    /// Whether the press immediately produced a non-empty selection (e.g. double/triple click).
    pub has_selection: bool,
}

/// Custom DA1 / DA2 / DA3 device attribute identity reported to terminal queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceAttributesConfig {
    /// DA1 conformance level (e.g. `62` for VT220).
    pub primary_conformance: u16,
    /// DA1 feature codes (up to 64 entries, e.g. `[22]` for ANSI color).
    pub primary_features: Vec<u16>,
    /// DA2 device type (e.g. `1` for VT220).
    pub secondary_device_type: u16,
    /// DA2 firmware version number.
    pub secondary_firmware_version: u16,
    /// DA2 ROM cartridge number.
    pub secondary_rom_cartridge: u16,
    /// DA3 unit identifier.
    pub tertiary_unit_id: u32,
}

impl Default for DeviceAttributesConfig {
    fn default() -> Self {
        Self {
            primary_conformance: 62,
            primary_features: vec![22],
            secondary_device_type: 1,
            secondary_firmware_version: 10,
            secondary_rom_cartridge: 0,
            tertiary_unit_id: 0,
        }
    }
}

/// A scrollback- and reflow-stable anchor tracking a cell inside `libghostty-vt`.
#[derive(Debug)]
pub struct GridAnchor {
    inner: TrackedGridRef,
}

impl GridAnchor {
    /// Returns `true` while this anchor still points to a live cell in its terminal.
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.inner.has_value()
    }
}

/// Diagnostic breakdown of heap memory retained by [`GhosttyEngine`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryUsage {
    /// Heap capacity retained by the reusable viewport row pool and slot tables (bytes).
    pub viewport_bytes: usize,
    /// Heap bytes retained by decoded Kitty Graphics RGBA textures.
    pub kitty_image_cache_bytes: usize,
    /// Heap bytes retained by injected inline images.
    pub injected_image_bytes: usize,
    /// Heap capacity of reusable scratch buffers (bytes).
    pub scratch_bytes: usize,
    /// Configured `libghostty-vt` scrollback byte ceiling.
    pub scrollback_budget_bytes: usize,
    /// Total lines currently held by `libghostty-vt` (scrollback + active screen).
    pub total_rows: usize,
    /// Number of visible viewport rows.
    pub viewport_rows: u16,
    /// Number of viewport row cache hits on the last [`GhosttyEngine::sync_viewport`] call.
    pub last_sync_reused_rows: usize,
    /// Number of rows re-extracted on the last [`GhosttyEngine::sync_viewport`] call.
    pub last_sync_extracted_rows: usize,
}

/// In-place reusable snapshot of the visible terminal viewport.
///
/// Backed by a fixed-size slot pool so untouched rows are reused with zero cell iteration and
/// zero heap allocations across frames.
#[derive(Debug)]
pub struct ViewportBuffer {
    /// Viewport width in columns.
    pub cols: u16,
    /// Viewport height in rows.
    pub rows: u16,
    /// Monotonically increasing revision counter (bumped only when visible content changes).
    pub revision: u64,
    /// Effective default foreground color (respecting OSC 10 overrides).
    pub fg: Rgb,
    /// Effective default background color (respecting OSC 11 overrides).
    pub bg: Rgb,
    /// Effective cursor color (respecting OSC 12 overrides).
    pub cursor_color: Rgb,
    /// Effective 256-color palette (respecting OSC 4 overrides).
    pub palette: [Rgb; 256],
    /// Whether DEC reverse-video mode (DECSCNM / mode 5) is active.
    pub reverse_video: bool,
    /// Whether the alternate screen buffer was active when this viewport was built.
    alt_screen: bool,
    /// Cursor position, visibility, blink, and visual style.
    pub cursor: ViewportCursor,
    /// Scrollbar geometry.
    pub scrollbar: ScrollbarInfo,
    /// Search match highlight spans visible in the current viewport.
    pub search_highlights: Vec<HighlightSpan>,
    /// Visible Kitty Graphics image placements sorted by `(layer, z)`.
    #[cfg(feature = "kitty-graphics")]
    pub images: Vec<ImagePlacement>,
    /// Slot pool holding reusable [`CachedRow`] arenas (length `<= rows`).
    row_pool: Vec<CachedRow>,
    /// Viewport row index `0..rows` -> slot index into [`Self::row_pool`].
    active_slots: Vec<usize>,
    /// Previous frame's `(RowId, slot)` lookup table (small L1-resident slice).
    prev_ids: Vec<([u64; 2], usize)>,
    /// Reusable per-slot claim flags during 2-pass sync.
    slot_claimed: Vec<bool>,
    /// Reusable per-row planned slot mapping during 2-pass sync.
    planned_slots: Vec<Option<usize>>,
    /// Per-viewport-row dirty snapshot captured from `Terminal` right before `RenderState::update`,
    /// allowing `RowId` slot reuse even across `Dirty::Full` scroll frames.
    term_row_dirty: Vec<bool>,
}

impl ViewportBuffer {
    fn new(cols: u16, rows: u16, theme: &TerminalTheme) -> Self {
        let count = usize::from(rows);
        let mut row_pool = Vec::with_capacity(count);
        let mut active_slots = Vec::with_capacity(count);
        for i in 0..count {
            row_pool.push(CachedRow::default());
            active_slots.push(i);
        }
        Self {
            cols,
            rows,
            revision: 0,
            fg: theme.foreground,
            bg: theme.background,
            cursor_color: theme.cursor,
            palette: theme.palette,
            reverse_video: false,
            alt_screen: false,
            cursor: ViewportCursor {
                col: 0,
                row: 0,
                visible: true,
                in_viewport: true,
                blinking: false,
                password_input: false,
                style: CursorStyle::Block,
                at_wide_tail: false,
            },
            scrollbar: ScrollbarInfo { total: u64::from(rows), offset: 0, len: u64::from(rows) },
            search_highlights: Vec::new(),
            #[cfg(feature = "kitty-graphics")]
            images: Vec::new(),
            row_pool,
            active_slots,
            prev_ids: Vec::with_capacity(count),
            slot_claimed: Vec::with_capacity(count),
            planned_slots: Vec::with_capacity(count),
            term_row_dirty: Vec::with_capacity(count),
        }
    }

    /// Returns the number of visible rows in this buffer.
    #[inline]
    pub fn row_count(&self) -> usize {
        self.active_slots.len()
    }

    /// Returns the [`CachedRow`] at 0-based viewport row `index`.
    #[inline]
    pub fn row(&self, index: usize) -> Option<&CachedRow> {
        let &slot = self.active_slots.get(index)?;
        self.row_pool.get(slot)
    }

    fn heap_bytes(&self) -> usize {
        let rows_bytes: usize = self.row_pool.iter().map(CachedRow::heap_bytes).sum();
        let meta = self.row_pool.capacity() * std::mem::size_of::<CachedRow>()
            + self.active_slots.capacity() * std::mem::size_of::<usize>()
            + self.prev_ids.capacity() * std::mem::size_of::<([u64; 2], usize)>()
            + self.slot_claimed.capacity() * std::mem::size_of::<bool>()
            + self.planned_slots.capacity() * std::mem::size_of::<Option<usize>>()
            + self.term_row_dirty.capacity() * std::mem::size_of::<bool>()
            + self.search_highlights.capacity() * std::mem::size_of::<HighlightSpan>();
        #[cfg(feature = "kitty-graphics")]
        let img = self.images.capacity() * std::mem::size_of::<ImagePlacement>();
        #[cfg(not(feature = "kitty-graphics"))]
        let img = 0;
        rows_bytes + meta + img
    }

    fn shrink_to_fit(&mut self) {
        let keep = self.active_slots.len();
        if self.row_pool.len() > keep {
            // Compact active slots down to `0..keep` before truncating excess slots.
            let mut compacted = Vec::with_capacity(keep);
            for &slot in &self.active_slots {
                compacted.push(std::mem::take(&mut self.row_pool[slot]));
            }
            self.row_pool = compacted;
            self.active_slots.clear();
            self.active_slots.extend(0..keep);
            self.prev_ids.clear();
            for (i, r) in self.row_pool.iter().enumerate() {
                if r.id != [0, 0] {
                    self.prev_ids.push((r.id, i));
                }
            }
        }
        for row in &mut self.row_pool {
            row.shrink_to_fit();
        }
        self.row_pool.shrink_to_fit();
        self.active_slots.shrink_to_fit();
        self.prev_ids.shrink_to_fit();
        self.slot_claimed.shrink_to_fit();
        self.planned_slots.shrink_to_fit();
        self.term_row_dirty.clear();
        self.term_row_dirty.shrink_to_fit();
        self.search_highlights.shrink_to_fit();
        #[cfg(feature = "kitty-graphics")]
        self.images.shrink_to_fit();
    }
}

#[cfg(feature = "kitty-graphics")]
#[derive(Clone, Debug)]
struct CachedTexture {
    data: ImageTexture,
    last_used: u64,
}

#[cfg(feature = "kitty-graphics")]
#[derive(Clone, Debug)]
struct InjectedImage {
    placement: ImagePlacement,
    texture: ImageTexture,
    screen_row: usize,
}

/// Lazy capture buffer for DEC 2026 synchronized output (`render_hold`).
/// Allocates nothing until a program actually emits `\x1b[?2026h` mid-chunk with uncommitted
/// pre-hold output.
struct HoldCapture {
    held: bool,
    has_uncommitted_pre_hold: bool,
    render_state: Option<RenderState>,
    row_iter: Option<RowIterator>,
    cell_iter: Option<CellIterator>,
    captured_rows: Vec<CachedRow>,
    captured_cursor: ViewportCursor,
    captured_fg: Rgb,
    captured_bg: Rgb,
    captured_cursor_color: Rgb,
    captured_palette: [Rgb; 256],
    captured_cols: u16,
    captured_rows_count: u16,
    theme: TerminalTheme,
}

impl HoldCapture {
    fn new(theme: TerminalTheme) -> Self {
        Self {
            held: false,
            has_uncommitted_pre_hold: false,
            render_state: None,
            row_iter: None,
            cell_iter: None,
            captured_rows: Vec::new(),
            captured_cursor: ViewportCursor::default(),
            captured_fg: theme.foreground,
            captured_bg: theme.background,
            captured_cursor_color: theme.cursor,
            captured_palette: theme.palette,
            captured_cols: 0,
            captured_rows_count: 0,
            theme,
        }
    }

    fn clear_capture(&mut self) {
        self.has_uncommitted_pre_hold = false;
        self.captured_rows.clear();
    }
}

/// Lightweight streaming scanner for OSC 52 `?` clipboard read queries.
#[derive(Debug, Default)]
struct Osc52ReadScanner {
    state: u8, // 0=Ground, 1=Esc, 2=Osc, 3=OscEsc
    buf: Vec<u8>,
    overflowed: bool,
}

impl Osc52ReadScanner {
    fn reset(&mut self) {
        self.state = 0;
        self.buf.clear();
        self.overflowed = false;
    }

    fn scan(&mut self, bytes: &[u8], allow_read: bool, events: &mut Vec<TerminalEvent>) {
        for &b in bytes {
            match self.state {
                0 => {
                    if b == 0x1b {
                        self.state = 1;
                    }
                }
                1 => {
                    if b == b']' {
                        self.state = 2;
                        self.buf.clear();
                        self.overflowed = false;
                    } else if b != 0x1b {
                        self.state = 0;
                    }
                }
                2 => {
                    if b == 0x07 {
                        self.finish(allow_read, events);
                        self.state = 0;
                    } else if b == 0x1b {
                        self.state = 3;
                    } else if !self.overflowed {
                        if self.buf.len() < 128 {
                            self.buf.push(b);
                        } else {
                            self.overflowed = true;
                        }
                    }
                }
                _ => {
                    if b == b'\\' {
                        self.finish(allow_read, events);
                        self.state = 0;
                    } else if b == b']' {
                        self.buf.clear();
                        self.overflowed = false;
                        self.state = 2;
                    } else {
                        self.state = 0;
                    }
                }
            }
        }
    }

    fn finish(&mut self, allow_read: bool, events: &mut Vec<TerminalEvent>) {
        if !allow_read || self.overflowed {
            self.buf.clear();
            return;
        }
        if let Ok(s) = std::str::from_utf8(&self.buf)
            && let Some(rest) = s.strip_prefix("52;")
            && let Some((loc, payload)) = rest.split_once(';')
            && payload == "?"
        {
            let location = if loc.is_empty() { String::from("c") } else { loc.to_owned() };
            events.push(TerminalEvent::ClipboardRead { location });
        }
        self.buf.clear();
    }
}

/// Persistent terminal policies re-applied across `new()` and `restore_snapshot()`.
#[derive(Clone, Debug)]
struct TerminalPolicies {
    clipboard_write_max_bytes: Option<usize>,
    resize_pull_scrollback: bool,
    title_report: bool,
    size_reports: bool,
    enquiry_response: Option<Vec<u8>>,
    semantic_prompt_line_selection: bool,
    sync_output_timeout_ms: u64,
    xtversion: Option<String>,
    terminfo_name: Option<String>,
    glyph_protocol_enabled: bool,
    device_attributes: Option<DeviceAttributesConfig>,
    word_boundary_chars: Vec<char>,
    render_overscan: (u16, u16),
    #[cfg(feature = "kitty-graphics")]
    kitty_storage_limit_bytes: u64,
    #[cfg(feature = "kitty-graphics")]
    kitty_allow_file_transfer: bool,
    #[cfg(feature = "kitty-graphics")]
    kitty_allow_shared_mem_transfer: bool,
    #[cfg(feature = "kitty-graphics")]
    kitty_temp_file_dir: Option<String>,
    #[cfg(feature = "kitty-graphics")]
    kitty_apc_max_bytes: Option<usize>,
}

impl TerminalPolicies {
    fn from_config(config: &TerminalConfig) -> Self {
        Self {
            clipboard_write_max_bytes: config.clipboard_write_max_bytes,
            resize_pull_scrollback: config.resize_pull_scrollback,
            title_report: config.title_report,
            size_reports: config.size_reports,
            enquiry_response: config.enquiry_response.clone(),
            semantic_prompt_line_selection: config.semantic_prompt_line_selection,
            sync_output_timeout_ms: config.sync_output_timeout_ms,
            xtversion: config.xtversion.clone(),
            terminfo_name: config.terminfo_name.clone(),
            glyph_protocol_enabled: config.glyph_protocol_enabled,
            device_attributes: None,
            word_boundary_chars: config
                .selection_word_chars
                .as_deref()
                .map(|s| s.chars().collect())
                .unwrap_or_default(),
            render_overscan: (config.render_overscan_rows, config.render_overscan_rows),
            #[cfg(feature = "kitty-graphics")]
            kitty_storage_limit_bytes: config.kitty_storage_limit_bytes,
            #[cfg(feature = "kitty-graphics")]
            kitty_allow_file_transfer: config.kitty_allow_file_transfer,
            #[cfg(feature = "kitty-graphics")]
            kitty_allow_shared_mem_transfer: config.kitty_allow_shared_mem_transfer,
            #[cfg(feature = "kitty-graphics")]
            kitty_temp_file_dir: config.kitty_temp_file_dir.clone(),
            #[cfg(feature = "kitty-graphics")]
            kitty_apc_max_bytes: config.kitty_apc_max_bytes,
        }
    }

    fn apply_to(&self, term: &mut Terminal) {
        let _ = term.set_clipboard_write_max_bytes(self.clipboard_write_max_bytes);
        let _ = term.set_resize_pull_scrollback(self.resize_pull_scrollback);
        let _ = term.set_title_report(self.title_report);
        term.set_size_reports(self.size_reports);
        term.set_enquiry_response(self.enquiry_response.clone());
        let xtver = self
            .xtversion
            .clone()
            .unwrap_or_else(|| format!("cpui-ghostty {}", env!("CARGO_PKG_VERSION")));
        term.set_xtversion(Some(xtver));
        let _ = term.set_terminfo_name(self.terminfo_name.as_deref());
        let _ = term.set_glyph_protocol_enabled(self.glyph_protocol_enabled);
        term.set_device_attributes(self.device_attributes.as_ref().map(to_vt_device_attributes));
        #[cfg(feature = "kitty-graphics")]
        {
            let _ = term.set_kitty_image_storage_limit(self.kitty_storage_limit_bytes);
            let _ = term.set_kitty_image_from_file_allowed(self.kitty_allow_file_transfer);
            let _ =
                term.set_kitty_image_from_shared_mem_allowed(self.kitty_allow_shared_mem_transfer);
            let _ = term.set_kitty_image_temp_file_dir(self.kitty_temp_file_dir.as_deref());
            let _ = term.set_apc_max_bytes_kitty(self.kitty_apc_max_bytes);
        }
    }
}

/// High-performance, low-memory terminal emulation engine backed by Ghostty's `libghostty-vt`.
pub struct GhosttyEngine {
    term: Terminal,
    render_state: RenderState,
    row_iter: RowIterator,
    cell_iter: CellIterator,
    #[cfg(feature = "kitty-graphics")]
    image_iter: ImageIterator,
    #[cfg(feature = "kitty-graphics")]
    image_cache: HashMap<(u32, u64), CachedTexture>,
    #[cfg(feature = "kitty-graphics")]
    image_cache_bytes: usize,
    #[cfg(feature = "kitty-graphics")]
    image_cache_max_entries: usize,
    #[cfg(feature = "kitty-graphics")]
    image_cache_max_bytes: usize,
    #[cfg(feature = "kitty-graphics")]
    image_use_clock: u64,
    #[cfg(feature = "kitty-graphics")]
    last_image_gen: u64,
    #[cfg(feature = "kitty-graphics")]
    injected_images: Vec<InjectedImage>,
    #[cfg(feature = "kitty-graphics")]
    next_injected_id: u32,
    #[cfg(feature = "kitty-graphics")]
    next_injected_gen: u64,
    key_encoder: key::Encoder,
    mouse_encoder: mouse::Encoder,
    gesture: Gesture,
    gesture_press: PressEvent,
    gesture_drag: DragEvent,
    gesture_release: ReleaseEvent,
    gesture_autoscroll: AutoscrollTickEvent,
    gesture_deep_press: DeepPressEvent,
    search: Search,
    search_query: String,
    search_dirty: bool,
    theme: TerminalTheme,
    default_cursor_style: CursorStyle,
    default_cursor_blink: bool,
    option_as_alt: OptionAsAlt,
    clipboard_write_allowed: bool,
    clipboard_read_allowed: bool,
    osc52_scanner: Osc52ReadScanner,
    last_prompt_row: Option<usize>,
    cols: u16,
    rows: u16,
    cell_width_px: u32,
    cell_height_px: u32,
    max_scrollback_lines: usize,
    max_scrollback_bytes: usize,
    force_rebuild: bool,
    has_synced_once: bool,
    term_mutated: bool,
    viewport: ViewportBuffer,
    grapheme_scratch: String,
    search_scratch: Vec<HighlightSpan>,
    hold_capture: Rc<RefCell<HoldCapture>>,
    hold_started_ms: Option<u64>,
    policies: TerminalPolicies,
    last_compression_activity: Option<CompressionActivity>,
    compression_pending: bool,
    last_sync_reused: usize,
    last_sync_extracted: usize,
}

impl GhosttyEngine {
    /// Creates a new engine configured from `config` and resolved `theme`.
    ///
    /// # Panics
    ///
    /// Panics if the underlying `libghostty-vt` allocator fails to initialize (out of memory).
    pub fn new(config: &TerminalConfig, theme: TerminalTheme) -> Self {
        let cols = config.initial_cols.max(1);
        let rows = config.initial_rows.max(1);
        let cell_width_px = (config.font_size * 0.6).round().max(1.0) as u32;
        let cell_height_px = (config.font_size * config.line_height).round().max(1.0) as u32;
        let max_scrollback_lines = config.scrollback_lines;
        let max_scrollback_bytes = config.effective_scrollback_bytes();
        let policies = TerminalPolicies::from_config(config);

        let mut term =
            Terminal::new(TerminalOptions { cols, rows, max_scrollback: max_scrollback_bytes })
                .expect("libghostty-vt terminal allocation failed");
        let _ = term.resize(cols, rows, cell_width_px, cell_height_px);
        let _ = term.set_scrollback_max_lines(Some(max_scrollback_lines));
        let _ = term.set_continuation_max_bytes(65_536);
        term.set_clipboard_write_policy(if config.clipboard_write_allowed {
            ClipboardWritePolicy::Allow
        } else {
            ClipboardWritePolicy::Deny
        });
        policies.apply_to(&mut term);
        apply_theme_to_terminal(&mut term, &theme);
        let _ = term.set_default_cursor_style(Some(to_vt_cursor_style(config.cursor_style)));
        let _ = term.set_default_cursor_blink(Some(config.cursor_blink));

        #[cfg(feature = "kitty-graphics")]
        ensure_kitty_png_decoder();

        let hold_capture = Rc::new(RefCell::new(HoldCapture::new(theme.clone())));
        install_render_hold_cb(&mut term, Rc::clone(&hold_capture));

        let mut render_state = RenderState::new().expect("libghostty-vt render state failed");
        if policies.render_overscan != (0, 0) {
            let _ = render_state.set_overscan(Overscan {
                above: policies.render_overscan.0,
                below: policies.render_overscan.1,
            });
        }
        let row_iter = RowIterator::new().expect("libghostty-vt row iterator failed");
        let cell_iter = CellIterator::new().expect("libghostty-vt cell iterator failed");
        #[cfg(feature = "kitty-graphics")]
        let image_iter = ImageIterator::new().expect("libghostty-vt image iterator failed");
        let key_encoder = key::Encoder::new().expect("libghostty-vt key encoder failed");
        let mouse_encoder = mouse::Encoder::new().expect("libghostty-vt mouse encoder failed");
        let gesture = Gesture::new().expect("libghostty-vt selection gesture failed");
        let mut gesture_press = PressEvent::new().expect("libghostty-vt gesture press failed");
        let mut gesture_drag = DragEvent::new().expect("libghostty-vt gesture drag failed");
        let gesture_release = ReleaseEvent::new().expect("libghostty-vt gesture release failed");
        let mut gesture_autoscroll =
            AutoscrollTickEvent::new().expect("libghostty-vt gesture autoscroll failed");
        let mut gesture_deep_press =
            DeepPressEvent::new().expect("libghostty-vt gesture deep press failed");
        if !policies.word_boundary_chars.is_empty() {
            let _ = gesture_press.set_word_boundary_codepoints(&policies.word_boundary_chars);
            let _ = gesture_drag.set_word_boundary_codepoints(&policies.word_boundary_chars);
            let _ = gesture_autoscroll.set_word_boundary_codepoints(&policies.word_boundary_chars);
            let _ = gesture_deep_press.set_word_boundary_codepoints(&policies.word_boundary_chars);
        }
        let search = Search::new(&term).expect("libghostty-vt search failed");

        let viewport = ViewportBuffer::new(cols, rows, &theme);

        Self {
            term,
            render_state,
            row_iter,
            cell_iter,
            #[cfg(feature = "kitty-graphics")]
            image_iter,
            #[cfg(feature = "kitty-graphics")]
            image_cache: HashMap::new(),
            #[cfg(feature = "kitty-graphics")]
            image_cache_bytes: 0,
            #[cfg(feature = "kitty-graphics")]
            image_cache_max_entries: config.kitty_image_cache_entries.max(1),
            #[cfg(feature = "kitty-graphics")]
            image_cache_max_bytes: config.kitty_image_cache_bytes,
            #[cfg(feature = "kitty-graphics")]
            image_use_clock: 0,
            #[cfg(feature = "kitty-graphics")]
            last_image_gen: 0,
            #[cfg(feature = "kitty-graphics")]
            injected_images: Vec::new(),
            #[cfg(feature = "kitty-graphics")]
            next_injected_id: 0x8000_0001,
            #[cfg(feature = "kitty-graphics")]
            next_injected_gen: 1,
            key_encoder,
            mouse_encoder,
            gesture,
            gesture_press,
            gesture_drag,
            gesture_release,
            gesture_autoscroll,
            gesture_deep_press,
            search,
            search_query: String::new(),
            search_dirty: false,
            theme,
            default_cursor_style: config.cursor_style,
            default_cursor_blink: config.cursor_blink,
            option_as_alt: config.option_as_alt,
            clipboard_write_allowed: config.clipboard_write_allowed,
            clipboard_read_allowed: config.clipboard_read_allowed,
            osc52_scanner: Osc52ReadScanner::default(),
            last_prompt_row: None,
            cols,
            rows,
            cell_width_px,
            cell_height_px,
            max_scrollback_lines,
            max_scrollback_bytes,
            force_rebuild: true,
            has_synced_once: false,
            term_mutated: true,
            viewport,
            grapheme_scratch: String::with_capacity(64),
            search_scratch: Vec::new(),
            hold_capture,
            hold_started_ms: None,
            policies,
            last_compression_activity: None,
            compression_pending: false,
            last_sync_reused: 0,
            last_sync_extracted: 0,
        }
    }

    /// Returns the currently active [`TerminalTheme`].
    #[inline]
    pub fn theme(&self) -> &TerminalTheme {
        &self.theme
    }

    /// Replaces the active [`TerminalTheme`] and updates default colors/palette in `libghostty-vt`.
    pub fn set_theme(&mut self, theme: TerminalTheme) {
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        self.hold_capture.borrow_mut().theme = self.theme.clone();
        apply_theme_to_terminal(&mut self.term, &self.theme);
        self.viewport.prev_ids.clear();
        self.force_rebuild = true;
    }

    /// Replaces the active [`TerminalTheme`] and, if dark/light polarity changed while DEC mode
    /// 2031 (`COLOR_SCHEME_REPORT`) is enabled, appends the unsolicited `CSI ? 997 ; 1|2 n`
    /// report to `out` and returns `true`.
    pub fn set_theme_with_report(&mut self, theme: TerminalTheme, out: &mut Vec<u8>) -> bool {
        let was_dark = self.theme.background.is_dark();
        let now_dark = theme.background.is_dark();
        self.set_theme(theme);
        if was_dark != now_dark && self.is_color_scheme_reporting() {
            self.encode_color_scheme_report(now_dark, out)
        } else {
            false
        }
    }

    /// Encodes a DEC 2031 / CSI ? 997 color-scheme report (`dark = true` -> `ESC [ ? 997 ; 1 n`,
    /// `dark = false` -> `ESC [ ? 997 ; 2 n`) into `out`.
    pub fn encode_color_scheme_report(&self, dark: bool, out: &mut Vec<u8>) -> bool {
        let scheme = if dark { ColorScheme::Dark } else { ColorScheme::Light };
        let mut buf = [0u8; 16];
        if let Ok(len) = scheme.encode_report(&mut buf) {
            out.extend_from_slice(&buf[..len]);
            true
        } else {
            false
        }
    }

    /// Configures the default cursor style and blink flag (used on DECSCUSR 0).
    pub fn set_default_cursor_style(&mut self, style: CursorStyle, blink: bool) {
        if self.default_cursor_style == style && self.default_cursor_blink == blink {
            return;
        }
        self.default_cursor_style = style;
        self.default_cursor_blink = blink;
        let _ = self.term.set_default_cursor_style(Some(to_vt_cursor_style(style)));
        let _ = self.term.set_default_cursor_blink(Some(blink));
        self.force_rebuild = true;
    }

    /// Sets whether OSC 52 / OSC 5522 clipboard writes are permitted.
    pub fn set_clipboard_write_allowed(&mut self, allowed: bool) {
        self.clipboard_write_allowed = allowed;
        self.term.set_clipboard_write_policy(if allowed {
            ClipboardWritePolicy::Allow
        } else {
            ClipboardWritePolicy::Deny
        });
    }

    /// Sets whether OSC 52 `?` clipboard read queries emit [`TerminalEvent::ClipboardRead`].
    pub fn set_clipboard_read_allowed(&mut self, allowed: bool) {
        self.clipboard_read_allowed = allowed;
    }

    /// Sets how macOS Option keys are interpreted during key encoding.
    pub fn set_option_as_alt(&mut self, mode: OptionAsAlt) {
        self.option_as_alt = mode;
    }

    /// Returns the current macOS Option-as-Alt mode.
    #[inline]
    pub const fn option_as_alt(&self) -> OptionAsAlt {
        self.option_as_alt
    }

    /// Feeds raw VT/ANSI output bytes into `libghostty-vt`, appending side-effect events into
    /// `out_events`.
    pub fn feed(&mut self, bytes: &[u8], out_events: &mut Vec<TerminalEvent>) {
        if bytes.is_empty() {
            return;
        }
        self.term.vt_write(bytes);
        self.term_mutated = true;
        if !self.search_query.is_empty() {
            self.search_dirty = true;
        }

        if self.clipboard_read_allowed {
            self.osc52_scanner.scan(bytes, true, out_events);
        }

        self.drain_events(out_events);
    }

    /// Feeds VT bytes until the parser reaches a clean ground boundary, returning the number of
    /// consumed bytes if a ground boundary was hit inside `bytes` (`None` if all bytes were
    /// consumed without an early stop).
    pub fn feed_until_ground(
        &mut self,
        bytes: &[u8],
        out_events: &mut Vec<TerminalEvent>,
    ) -> Option<usize> {
        if bytes.is_empty() {
            return None;
        }
        let stopped = self.term.vt_write_until_ground(bytes).ok().flatten();
        let consumed = stopped.unwrap_or(bytes.len());
        self.term_mutated = true;
        if !self.search_query.is_empty() {
            self.search_dirty = true;
        }
        if self.clipboard_read_allowed && consumed > 0 {
            self.osc52_scanner.scan(&bytes[..consumed], true, out_events);
        }
        self.drain_events(out_events);
        stopped
    }

    /// Configures off-viewport overscan rows tracked by `libghostty-vt`'s `RenderState`.
    pub fn set_render_overscan(&mut self, top: u16, bottom: u16) -> bool {
        self.policies.render_overscan = (top, bottom);
        let ok = self.render_state.set_overscan(Overscan { above: top, below: bottom }).is_ok();
        if ok {
            self.force_rebuild = true;
        }
        ok
    }

    /// Returns the configured `(top, bottom)` `RenderState` overscan rows.
    #[inline]
    pub const fn render_overscan(&self) -> (u16, u16) {
        self.policies.render_overscan
    }

    /// Configures custom DA1/DA2/DA3 device attributes (`None` restores `libghostty-vt` defaults).
    pub fn set_device_attributes(&mut self, attrs: Option<DeviceAttributesConfig>) {
        self.term.set_device_attributes(attrs.as_ref().map(to_vt_device_attributes));
        self.policies.device_attributes = attrs;
    }

    /// Configures the `XTVERSION` (`CSI > q`) response string (`None` restores the crate default).
    pub fn set_xtversion(&mut self, version: Option<String>) {
        self.policies.xtversion = version;
        let effective = self
            .policies
            .xtversion
            .clone()
            .unwrap_or_else(|| format!("cpui-ghostty {}", env!("CARGO_PKG_VERSION")));
        self.term.set_xtversion(Some(effective));
    }

    /// Configures the terminfo entry name used by `libghostty-vt` for `XTGETTCAP` queries.
    pub fn set_terminfo_name(&mut self, name: Option<&str>) -> bool {
        self.policies.terminfo_name = name.map(ToOwned::to_owned);
        self.term.set_terminfo_name(name).is_ok()
    }

    /// Enables or disables `libghostty-vt`'s custom glyph protocol.
    pub fn set_glyph_protocol_enabled(&mut self, enabled: bool) -> bool {
        self.policies.glyph_protocol_enabled = enabled;
        self.term.set_glyph_protocol_enabled(enabled).is_ok()
    }

    /// Configures the default reset state of an arbitrary DEC private mode number (`CSI ? <mode>`).
    pub fn set_dec_mode_default(&mut self, mode: u16, value: bool) -> bool {
        self.term.set_mode_default(Mode::new(mode, ModeKind::Dec), value).is_ok()
    }

    /// Creates a scrollback- and reflow-stable [`GridAnchor`] tracking viewport cell `(col, row)`.
    pub fn track_viewport_cell(&self, col: u16, row: u16) -> Option<GridAnchor> {
        let pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        self.term.track_grid_ref(pt).ok().map(|inner| GridAnchor { inner })
    }

    /// Resolves a tracked [`GridAnchor`] back to its current 0-based viewport `(col, row)`,
    /// returning `None` if scrolled out of the visible viewport or evicted.
    pub fn resolve_anchor_viewport(&self, anchor: &GridAnchor) -> Option<(u16, u16)> {
        let grid_ref = anchor.inner.snapshot(&self.term).ok()??;
        let coord = self.term.point_from_grid_ref(&grid_ref, PointSpace::Viewport).ok()??;
        let row = u16::try_from(coord.y).ok()?;
        (row < self.rows()).then_some((coord.x, row))
    }

    /// Resolves a tracked [`GridAnchor`] back to its absolute 0-based screen `(col, row)` across
    /// scrollback + active screen, returning `None` if evicted.
    pub fn resolve_anchor_screen(&self, anchor: &GridAnchor) -> Option<(u16, usize)> {
        let grid_ref = anchor.inner.snapshot(&self.term).ok()??;
        let coord = self.term.point_from_grid_ref(&grid_ref, PointSpace::Screen).ok()??;
        Some((coord.x, coord.y as usize))
    }

    /// Updates custom word boundary codepoints used by word selection and selection gestures
    /// (`None` or empty restores `libghostty-vt`'s defaults).
    pub fn set_word_boundary_chars(&mut self, chars: Option<&str>) {
        self.policies.word_boundary_chars = chars.map(|s| s.chars().collect()).unwrap_or_default();
        if !self.policies.word_boundary_chars.is_empty() {
            let _ =
                self.gesture_press.set_word_boundary_codepoints(&self.policies.word_boundary_chars);
            let _ =
                self.gesture_drag.set_word_boundary_codepoints(&self.policies.word_boundary_chars);
            let _ = self
                .gesture_autoscroll
                .set_word_boundary_codepoints(&self.policies.word_boundary_chars);
            let _ = self
                .gesture_deep_press
                .set_word_boundary_codepoints(&self.policies.word_boundary_chars);
        }
    }

    /// Drains any pending side-effect events queued inside `libghostty-vt` (for example DEC 2048
    /// in-band resize reports emitted by [`Self::resize`]).
    pub fn drain_events(&mut self, out_events: &mut Vec<TerminalEvent>) {
        if !self.term.has_events() {
            return;
        }
        for ev in self.term.events() {
            match ev {
                VtEvent::PtyWrite(data) => out_events.push(TerminalEvent::PtyWrite(data)),
                VtEvent::TitleChanged(title) => out_events.push(TerminalEvent::TitleChanged(title)),
                VtEvent::PwdChanged(pwd) => out_events.push(TerminalEvent::PwdChanged(pwd)),
                VtEvent::Bell => out_events.push(TerminalEvent::Bell),
                VtEvent::ClipboardWrite(cw) => {
                    let text = cw
                        .contents
                        .iter()
                        .find(|c| c.mime.starts_with("text/plain") || c.mime.is_empty())
                        .or_else(|| cw.contents.first())
                        .map(|c| String::from_utf8_lossy(&c.data).into_owned())
                        .unwrap_or_default();
                    out_events.push(TerminalEvent::ClipboardWrite(text));
                }
                VtEvent::DesktopNotification { title, body } => {
                    out_events.push(TerminalEvent::DesktopNotification { title, body });
                }
                VtEvent::ProgressReport { state, progress } => {
                    out_events.push(TerminalEvent::ProgressReport {
                        state: from_vt_progress_state(state),
                        progress,
                    });
                }
                VtEvent::RenderHold(held) => {
                    if !held {
                        self.hold_started_ms = None;
                    }
                    out_events.push(TerminalEvent::RenderHold(held));
                }
            }
        }
    }

    /// Convenience wrapper over [`Self::feed`] returning a newly allocated event vector.
    pub fn feed_vec(&mut self, bytes: &[u8]) -> Vec<TerminalEvent> {
        let mut events = Vec::new();
        self.feed(bytes, &mut events);
        events
    }

    /// Resizes the terminal grid to `cols` × `rows` with physical cell pixel dimensions.
    ///
    /// Returns `true` if the dimensions changed.
    pub fn resize(
        &mut self,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> bool {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let cell_width_px = cell_width_px.max(1);
        let cell_height_px = cell_height_px.max(1);
        if cols == self.cols
            && rows == self.rows
            && cell_width_px == self.cell_width_px
            && cell_height_px == self.cell_height_px
            && self.has_synced_once
        {
            return false;
        }
        if cols == self.cols && rows == self.rows && self.has_synced_once {
            self.cell_width_px = cell_width_px;
            self.cell_height_px = cell_height_px;
            let _ = self.term.resize(cols, rows, cell_width_px, cell_height_px);
            return false;
        }
        self.cols = cols;
        self.rows = rows;
        self.cell_width_px = cell_width_px;
        self.cell_height_px = cell_height_px;
        let _ = self.term.resize(cols, rows, cell_width_px, cell_height_px);
        {
            let mut hold = self.hold_capture.borrow_mut();
            hold.held = false;
            hold.clear_capture();
        }
        self.hold_started_ms = None;
        self.last_prompt_row = None;
        self.viewport.prev_ids.clear();
        self.force_rebuild = true;
        if !self.search_query.is_empty() {
            self.search_dirty = true;
        }
        true
    }

    /// Performs a full terminal reset (RIS), clearing screen, scrollback, modes, and image caches.
    pub fn reset(&mut self) {
        self.gesture.reset(&self.term);
        self.term.reset();
        {
            let mut hold = self.hold_capture.borrow_mut();
            hold.held = false;
            hold.clear_capture();
        }
        self.hold_started_ms = None;
        self.last_compression_activity = None;
        self.compression_pending = false;
        self.last_prompt_row = None;
        self.osc52_scanner.reset();
        #[cfg(feature = "kitty-graphics")]
        {
            self.image_cache.clear();
            self.image_cache_bytes = 0;
            self.injected_images.clear();
            self.last_image_gen = 0;
        }
        self.viewport.prev_ids.clear();
        self.force_rebuild = true;
        if !self.search_query.is_empty() {
            self.search_dirty = true;
        }
    }

    /// Clears retained scrollback history while keeping the active screen intact.
    pub fn clear_scrollback(&mut self) {
        let _ = self.term.set_scrollback_max_bytes(Some(0));
        let _ = self.term.set_scrollback_max_bytes(Some(self.max_scrollback_bytes));
        let _ = self.term.set_scrollback_max_lines(Some(self.max_scrollback_lines));
        self.term.scroll_viewport(ScrollViewport::Bottom);
        self.last_prompt_row = None;
        self.force_rebuild = true;
        if !self.search_query.is_empty() {
            self.search_dirty = true;
        }
    }

    /// Current terminal width in columns.
    #[inline]
    pub fn cols(&self) -> u16 {
        self.term.cols().unwrap_or(self.cols)
    }

    /// Current terminal height in rows.
    #[inline]
    pub fn rows(&self) -> u16 {
        self.term.rows().unwrap_or(self.rows)
    }

    /// Current window title set by OSC 0 / OSC 2.
    pub fn title(&self) -> &str {
        self.term.title().unwrap_or("")
    }

    /// Current working directory reported by OSC 7 / OSC 9 / OSC 1337.
    pub fn pwd(&self) -> &str {
        self.term.pwd().unwrap_or("")
    }

    /// Returns `true` when the alternate screen buffer is active.
    #[inline]
    pub fn is_alternate_screen(&self) -> bool {
        matches!(self.term.active_screen(), Ok(Screen::Alternate))
    }

    /// Returns `true` when any terminal mouse tracking mode is active.
    #[inline]
    pub fn is_mouse_tracking(&self) -> bool {
        self.term.is_mouse_tracking().unwrap_or(false)
    }

    /// Returns `true` when alternate-scroll mode (DEC mode 1007) is active.
    #[inline]
    pub fn is_alt_scroll(&self) -> bool {
        self.term.mode(Mode::ALT_SCROLL).unwrap_or(false)
    }

    /// Returns `true` when focus reporting mode (DEC mode 1004) is active.
    #[inline]
    pub fn is_focus_reporting(&self) -> bool {
        self.term.mode(Mode::FOCUS_EVENT).unwrap_or(false)
    }

    /// Returns `true` when bracketed paste mode (DEC mode 2004) is active.
    #[inline]
    pub fn is_bracketed_paste(&self) -> bool {
        self.term.mode(Mode::BRACKETED_PASTE).unwrap_or(false)
    }

    /// Returns `true` when application cursor keys mode (DECCKM / mode 1) is active.
    #[inline]
    pub fn is_application_cursor(&self) -> bool {
        self.term.mode(Mode::DECCKM).unwrap_or(false)
    }

    /// Returns `true` when screen reverse-video mode (DECSCNM / mode 5) is active.
    #[inline]
    pub fn is_reverse_video(&self) -> bool {
        self.term.mode(Mode::REVERSE_COLORS).unwrap_or(false)
    }

    /// Returns `true` while DEC mode 2026 synchronized output hold is active.
    #[inline]
    pub fn is_render_held(&self) -> bool {
        self.term.mode(Mode::SYNC_OUTPUT).unwrap_or(false)
    }

    /// Forces an active DEC 2026 synchronized output hold to end by resetting `Mode::SYNC_OUTPUT`.
    ///
    /// Returns `true` if a hold was active and released.
    pub fn release_render_hold(&mut self) -> bool {
        if !self.is_render_held() {
            self.hold_started_ms = None;
            return false;
        }
        let _ = self.term.set_mode(Mode::SYNC_OUTPUT, false);
        {
            let mut hold = self.hold_capture.borrow_mut();
            hold.held = false;
            hold.clear_capture();
        }
        self.hold_started_ms = None;
        self.term_mutated = true;
        true
    }

    /// Updates the DEC 2026 synchronized output timeout clock.
    ///
    /// `libghostty-vt` has no internal clock and never releases a stalled `\x1b[?2026h` hold on
    /// its own. Call this with a monotonic `now_ms` before [`Self::sync_viewport`]. When the hold
    /// exceeds `TerminalConfig::sync_output_timeout_ms`, it automatically resets
    /// `Mode::SYNC_OUTPUT` and returns `None`; while still held within the deadline, it returns
    /// `Some(remaining_ms)` so the UI can schedule a wakeup.
    pub fn update_render_hold_clock(&mut self, now_ms: u64) -> Option<u64> {
        if !self.is_render_held() {
            self.hold_started_ms = None;
            return None;
        }
        let timeout = self.policies.sync_output_timeout_ms;
        if timeout == 0 {
            return None;
        }
        let start = *self.hold_started_ms.get_or_insert(now_ms);
        let elapsed = now_ms.saturating_sub(start);
        if elapsed >= timeout {
            self.release_render_hold();
            None
        } else {
            Some(timeout - elapsed)
        }
    }

    /// Returns `true` when DEC mode 2031 (unsolicited dark/light color-scheme reports) is active.
    #[inline]
    pub fn is_color_scheme_reporting(&self) -> bool {
        self.term.mode(Mode::COLOR_SCHEME_REPORT).unwrap_or(false)
    }

    /// Returns `true` when DEC mode 2048 (in-band resize reporting) is active.
    #[inline]
    pub fn is_in_band_resize(&self) -> bool {
        self.term.mode(Mode::IN_BAND_RESIZE).unwrap_or(false)
    }

    /// Returns `true` when DEC mode 2027 (Unicode grapheme-cluster width mode) is active.
    #[inline]
    pub fn is_grapheme_cluster_mode(&self) -> bool {
        self.term.mode(Mode::GRAPHEME_CLUSTER).unwrap_or(false)
    }

    /// Returns `true` when `libghostty-vt` classifies the cursor as inside a password input field.
    #[inline]
    pub fn is_password_input(&self) -> bool {
        self.viewport.cursor.password_input
    }

    /// Returns `true` when the cursor sits inside an OSC 133 shell prompt region.
    #[inline]
    pub fn is_cursor_at_prompt(&self) -> bool {
        self.term.is_cursor_at_prompt().unwrap_or(false)
    }

    /// Returns `true` when the VT parser is currently at the ground state.
    #[inline]
    pub fn is_vt_ground(&self) -> bool {
        self.term.is_vt_ground().unwrap_or(true)
    }

    /// Returns `true` if `libghostty-vt` recorded a VT processing error on recent input.
    #[inline]
    pub fn has_vt_processing_error(&self) -> bool {
        self.term.has_vt_processing_error().unwrap_or(false)
    }

    /// Queries an arbitrary DEC private mode number (`CSI ? <mode> h/l`).
    #[inline]
    pub fn dec_mode(&self, mode: u16) -> bool {
        self.term.mode(Mode::new(mode, ModeKind::Dec)).unwrap_or(false)
    }

    /// Queries an arbitrary ANSI mode number (`CSI <mode> h/l`).
    #[inline]
    pub fn ansi_mode(&self, mode: u16) -> bool {
        self.term.mode(Mode::new(mode, ModeKind::Ansi)).unwrap_or(false)
    }

    /// Sets or resets an arbitrary DEC private mode number (`CSI ? <mode> h/l`).
    pub fn set_dec_mode(&mut self, mode: u16, value: bool) -> bool {
        let ok = self.term.set_mode(Mode::new(mode, ModeKind::Dec), value).is_ok();
        if ok {
            self.term_mutated = true;
        }
        ok
    }

    /// Sets or resets an arbitrary ANSI mode number (`CSI <mode> h/l`).
    pub fn set_ansi_mode(&mut self, mode: u16, value: bool) -> bool {
        let ok = self.term.set_mode(Mode::new(mode, ModeKind::Ansi), value).is_ok();
        if ok {
            self.term_mutated = true;
        }
        ok
    }

    /// Runs `libghostty-vt` scrollback page memory compression (`Incremental` or `Full`).
    pub fn compress(&mut self, mode: CompressionMode) -> CompressionResult {
        let vt_mode = match mode {
            CompressionMode::Incremental => VtCompressionMode::Incremental,
            CompressionMode::Full => VtCompressionMode::Full,
        };
        let res = self
            .term
            .compress(vt_mode)
            .map(from_vt_compression_result)
            .unwrap_or(CompressionResult::Unsupported);
        self.compression_pending = res == CompressionResult::Pending;
        if let Ok(act) = self.term.compression_activity() {
            self.last_compression_activity = Some(act);
        }
        res
    }

    /// Runs a single bounded incremental compression step only when `libghostty-vt`'s
    /// `compression_activity()` changed or a previous incremental pass returned `Pending`.
    ///
    /// Performs O(1) work and zero allocations when no new scrollback pages are eligible.
    pub fn compress_incremental_if_needed(&mut self) -> CompressionResult {
        let Ok(act) = self.term.compression_activity() else {
            return CompressionResult::Unsupported;
        };
        if !self.compression_pending && self.last_compression_activity == Some(act) {
            return CompressionResult::Complete;
        }
        self.compress(CompressionMode::Incremental)
    }

    /// Returns the number of scrollback rows above the active screen.
    #[inline]
    pub fn scrollback_rows(&self) -> usize {
        self.term.scrollback_rows().unwrap_or(0)
    }

    /// Returns `true` when any Kitty keyboard protocol flags are enabled on the active screen.
    #[inline]
    pub fn has_kitty_keyboard_protocol(&self) -> bool {
        self.term.kitty_keyboard_flags().is_ok_and(|f| !f.is_empty())
    }

    /// Returns `true` when Kitty keyboard protocol `REPORT_ALL` flag is active.
    #[inline]
    pub fn is_kitty_report_all_keys(&self) -> bool {
        self.term.kitty_keyboard_flags().is_ok_and(|f| f.contains(KittyKeyFlags::REPORT_ALL))
    }

    /// Returns current scrollbar geometry.
    pub fn scrollbar(&self) -> ScrollbarInfo {
        match self.term.scrollbar() {
            Ok(sb) => ScrollbarInfo { total: sb.total, offset: sb.offset, len: sb.len },
            Err(_) => {
                let rows = u64::from(self.rows());
                ScrollbarInfo { total: rows, offset: 0, len: rows }
            }
        }
    }

    /// Scrolls the viewport by `delta` rows (negative scrolls up into scrollback, positive scrolls
    /// down toward the live bottom).
    pub fn scroll_lines(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        self.term.scroll_viewport(ScrollViewport::Delta(delta as isize));
        self.last_prompt_row = None;
        self.term_mutated = true;
    }

    /// Scrolls the viewport to the oldest retained line in scrollback.
    pub fn scroll_to_top(&mut self) {
        self.term.scroll_viewport(ScrollViewport::Top);
        self.last_prompt_row = None;
        self.term_mutated = true;
    }

    /// Pins the viewport to the live bottom.
    pub fn scroll_to_bottom(&mut self) {
        if self.scrollbar().at_bottom() {
            return;
        }
        self.term.scroll_viewport(ScrollViewport::Bottom);
        self.last_prompt_row = None;
        self.term_mutated = true;
    }

    /// Scrolls the viewport to an absolute 0-based row offset from the top of scrollback.
    pub fn scroll_to_row(&mut self, row: usize) {
        self.term.scroll_viewport(ScrollViewport::Row(row));
        self.last_prompt_row = None;
        self.term_mutated = true;
    }

    fn collect_prompt_rows(&self) -> Vec<usize> {
        let total = self.line_count();
        let mut prompts = Vec::new();
        for y in 0..total {
            let Ok(y32) = u32::try_from(y) else {
                break;
            };
            if let Ok(grid_ref) =
                self.term.grid_ref(Point::Screen(PointCoordinate { x: 0, y: y32 }))
                && let Ok(row) = grid_ref.row()
                && matches!(row.semantic_prompt(), Ok(RowSemanticPrompt::Prompt))
            {
                prompts.push(y);
            }
        }
        prompts
    }

    /// Jumps upward to the previous OSC 133 shell prompt row.
    pub fn jump_to_prev_prompt(&mut self) -> bool {
        let prompts = self.collect_prompt_rows();
        let sb = self.scrollbar();
        let Some(target) = resolve_prompt_jump(&prompts, sb, self.last_prompt_row, true) else {
            return false;
        };
        self.term.scroll_viewport(ScrollViewport::Row(target));
        self.last_prompt_row = Some(target);
        self.force_rebuild = true;
        true
    }

    /// Jumps downward to the next OSC 133 shell prompt row.
    pub fn jump_to_next_prompt(&mut self) -> bool {
        let prompts = self.collect_prompt_rows();
        let sb = self.scrollbar();
        let Some(target) = resolve_prompt_jump(&prompts, sb, self.last_prompt_row, false) else {
            return false;
        };
        self.term.scroll_viewport(ScrollViewport::Row(target));
        self.last_prompt_row = Some(target);
        self.force_rebuild = true;
        true
    }

    /// Selects the OSC 133 command output block containing viewport cell `(col, row)` and returns
    /// its plain text.
    pub fn select_command_output(&mut self, col: u16, row: u16) -> Option<String> {
        let pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        let grid_ref = self.term.grid_ref(pt).ok()?;
        let sel = self.term.select_output(grid_ref).ok()??;
        let _ = self.term.set_selection(Some(&sel));
        self.force_rebuild = true;
        self.selection_text()
    }

    /// Searches scrollback and active screen for `query`, returning `(total_matches, active_index)`.
    pub fn search(&mut self, query: &str) -> (usize, Option<usize>) {
        if query.is_empty() {
            self.clear_search();
            return (0, None);
        }
        self.search_query.clear();
        self.search_query.push_str(query);
        let _ = self.search.set_needle(&self.term, Some(query));
        let _ = self.search.run(&self.term);
        self.search_dirty = false;

        let total = self.search.total_matches().unwrap_or(0);
        if total > 0 && self.search.selected_index().ok().flatten().is_none() {
            let _ = self.search.select_next(&self.term);
        }
        let active = self.search.selected_index().ok().flatten();
        self.force_rebuild = true;
        (total, active)
    }

    /// Returns the active search query (empty if search is inactive).
    #[inline]
    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    /// Advances to the next search match.
    pub fn find_next(&mut self) -> Option<usize> {
        if self.search_query.is_empty() {
            return None;
        }
        if self.search_dirty {
            let _ = self.search.run(&self.term);
            self.search_dirty = false;
        }
        if self.search.select_next(&self.term).unwrap_or(false) {
            self.force_rebuild = true;
            self.search.selected_index().ok().flatten()
        } else {
            None
        }
    }

    /// Moves to the previous search match.
    pub fn find_prev(&mut self) -> Option<usize> {
        if self.search_query.is_empty() {
            return None;
        }
        if self.search_dirty {
            let _ = self.search.run(&self.term);
            self.search_dirty = false;
        }
        if self.search.select_prev(&self.term).unwrap_or(false) {
            self.force_rebuild = true;
            self.search.selected_index().ok().flatten()
        } else {
            None
        }
    }

    /// Clears the active search query and all highlights.
    pub fn clear_search(&mut self) {
        if self.search_query.is_empty() && self.viewport.search_highlights.is_empty() {
            return;
        }
        self.search_query.clear();
        self.search_dirty = false;
        let _ = self.search.set_needle(&self.term, None);
        self.force_rebuild = true;
    }

    /// Selects a cell range between two 0-based viewport coordinates.
    pub fn select_range(
        &mut self,
        start_col: u16,
        start_row: u16,
        end_col: u16,
        end_row: u16,
        rectangle: bool,
    ) {
        let max_x = self.cols().saturating_sub(1);
        let max_y = u32::from(self.rows().saturating_sub(1));
        let start = Point::Viewport(PointCoordinate {
            x: start_col.min(max_x),
            y: u32::from(start_row).min(max_y),
        });
        let end = Point::Viewport(PointCoordinate {
            x: end_col.min(max_x),
            y: u32::from(end_row).min(max_y),
        });
        if let (Ok(s_ref), Ok(e_ref)) = (self.term.grid_ref(start), self.term.grid_ref(end)) {
            let sel = Selection::new(s_ref, e_ref, rectangle);
            let _ = self.term.set_selection(Some(&sel));
            self.force_rebuild = true;
        }
    }

    /// Selects the word containing viewport cell `(col, row)`.
    pub fn select_word(&mut self, col: u16, row: u16) {
        let pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        if let Ok(grid_ref) = self.term.grid_ref(pt) {
            let mut opts = SelectWordOptions::new(grid_ref);
            if !self.policies.word_boundary_chars.is_empty() {
                opts = opts.with_boundary_codepoints(&self.policies.word_boundary_chars);
            }
            if let Ok(Some(sel)) = self.term.select_word(opts) {
                let _ = self.term.set_selection(Some(&sel));
                self.force_rebuild = true;
            }
        }
    }

    /// Selects the word containing viewport cell `(col, row)` using custom boundary codepoints.
    pub fn select_word_with_boundaries(&mut self, col: u16, row: u16, boundaries: &[char]) -> bool {
        let pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        if let Ok(grid_ref) = self.term.grid_ref(pt)
            && let Ok(Some(sel)) = self
                .term
                .select_word(SelectWordOptions::new(grid_ref).with_boundary_codepoints(boundaries))
        {
            let _ = self.term.set_selection(Some(&sel));
            self.force_rebuild = true;
            true
        } else {
            false
        }
    }

    /// Extends a double-click-and-drag word selection smoothly between `(anchor_col, anchor_row)`
    /// and `(end_col, end_row)` using `libghostty-vt`'s `select_word_between` algorithm.
    pub fn select_word_drag(
        &mut self,
        anchor_col: u16,
        anchor_row: u16,
        end_col: u16,
        end_row: u16,
    ) {
        let max_x = self.cols().saturating_sub(1);
        let max_y = u32::from(self.rows().saturating_sub(1));
        let a_pt = Point::Viewport(PointCoordinate {
            x: anchor_col.min(max_x),
            y: u32::from(anchor_row).min(max_y),
        });
        let e_pt = Point::Viewport(PointCoordinate {
            x: end_col.min(max_x),
            y: u32::from(end_row).min(max_y),
        });
        let (Ok(a1), Ok(e1), Ok(e2), Ok(a2)) = (
            self.term.grid_ref(a_pt),
            self.term.grid_ref(e_pt),
            self.term.grid_ref(e_pt),
            self.term.grid_ref(a_pt),
        ) else {
            return;
        };
        let fwd =
            self.term.select_word_between(SelectWordBetweenOptions::new(a1, e1)).ok().flatten();
        let rev =
            self.term.select_word_between(SelectWordBetweenOptions::new(e2, a2)).ok().flatten();
        match (fwd, rev) {
            (Some(s_fwd), Some(s_rev)) => {
                let ordered_fwd =
                    s_fwd.to_ordered(&self.term, selection::Order::Forward).unwrap_or(s_fwd);
                let ordered_rev =
                    s_rev.to_ordered(&self.term, selection::Order::Forward).unwrap_or(s_rev);
                let forward_drag = (end_row, end_col) >= (anchor_row, anchor_col);
                let combined = if forward_drag {
                    Selection::new(ordered_fwd.start(), ordered_rev.end(), false)
                } else {
                    Selection::new(ordered_rev.start(), ordered_fwd.end(), false)
                };
                let _ = self.term.set_selection(Some(&combined));
                self.force_rebuild = true;
            }
            (Some(sel), None) | (None, Some(sel)) => {
                let _ = self.term.set_selection(Some(&sel));
                self.force_rebuild = true;
            }
            (None, None) => {
                self.select_range(anchor_col, anchor_row, end_col, end_row, false);
            }
        }
    }

    /// Selects the full logical line containing viewport row `row` (bounding at OSC 133 prompt
    /// transitions when `TerminalConfig::semantic_prompt_line_selection` is enabled).
    pub fn select_line(&mut self, row: u16) {
        self.select_line_at(0, row);
    }

    /// Selects the logical line containing viewport cell `(col, row)`, respecting OSC 133 semantic
    /// prompt boundaries when configured.
    pub fn select_line_at(&mut self, col: u16, row: u16) {
        let pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        if let Ok(grid_ref) = self.term.grid_ref(pt) {
            let opts = SelectLineOptions::new(grid_ref)
                .with_semantic_prompt_boundary(self.policies.semantic_prompt_line_selection);
            if let Ok(Some(sel)) = self.term.select_line(opts) {
                let _ = self.term.set_selection(Some(&sel));
                self.force_rebuild = true;
            }
        }
    }

    /// Extends a triple-click-and-drag line selection from `anchor_row` to `end_row`.
    pub fn select_line_range(&mut self, anchor_row: u16, end_row: u16) {
        let max_y = u32::from(self.rows().saturating_sub(1));
        let top = u32::from(anchor_row.min(end_row)).min(max_y);
        let bot = u32::from(anchor_row.max(end_row)).min(max_y);
        let semantic = self.policies.semantic_prompt_line_selection;
        let top_sel = self
            .term
            .grid_ref(Point::Viewport(PointCoordinate { x: 0, y: top }))
            .ok()
            .and_then(|g| {
                self.term
                    .select_line(SelectLineOptions::new(g).with_semantic_prompt_boundary(semantic))
                    .ok()
                    .flatten()
            });
        let bot_sel = self
            .term
            .grid_ref(Point::Viewport(PointCoordinate { x: 0, y: bot }))
            .ok()
            .and_then(|g| {
                self.term
                    .select_line(SelectLineOptions::new(g).with_semantic_prompt_boundary(semantic))
                    .ok()
                    .flatten()
            });
        if let (Some(ts), Some(bs)) = (top_sel, bot_sel) {
            let t_ord = ts.to_ordered(&self.term, selection::Order::Forward).unwrap_or(ts);
            let b_ord = bs.to_ordered(&self.term, selection::Order::Forward).unwrap_or(bs);
            let combined = Selection::new(t_ord.start(), b_ord.end(), false);
            let _ = self.term.set_selection(Some(&combined));
            self.force_rebuild = true;
        }
    }

    /// Selects the OSC 133 command output block containing viewport cell `(col, row)`.
    ///
    /// Returns `true` if a semantic command output block was found and selected.
    pub fn select_output(&mut self, col: u16, row: u16) -> bool {
        let pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        if let Ok(grid_ref) = self.term.grid_ref(pt)
            && let Ok(Some(sel)) = self.term.select_output(grid_ref)
        {
            let _ = self.term.set_selection(Some(&sel));
            self.force_rebuild = true;
            true
        } else {
            false
        }
    }

    /// Returns `true` if viewport cell `(col, row)` sits inside an OSC 133 command output block.
    pub fn has_output_at(&self, col: u16, row: u16) -> bool {
        let pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        self.term
            .grid_ref(pt)
            .ok()
            .and_then(|g| self.term.select_output(g).ok().flatten())
            .is_some()
    }

    /// Extends the active selection to viewport cell `(col, row)` (used for `Shift+Click`).
    ///
    /// If no selection exists yet, anchors from the current cursor cell when in viewport.
    pub fn extend_selection_to(&mut self, col: u16, row: u16) -> bool {
        let target_pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        let Ok(end_ref) = self.term.grid_ref(target_pt) else {
            return false;
        };
        if let Ok(Some(existing)) = self.term.selection() {
            let sel = Selection::new(existing.start(), end_ref, existing.is_rectangle());
            let _ = self.term.set_selection(Some(&sel));
            self.force_rebuild = true;
            return true;
        }
        let cursor_pt = Point::Active(PointCoordinate {
            x: self.term.cursor_x().unwrap_or(0).min(self.cols().saturating_sub(1)),
            y: u32::from(self.term.cursor_y().unwrap_or(0).min(self.rows().saturating_sub(1))),
        });
        if let Ok(start_ref) = self.term.grid_ref(cursor_pt) {
            let sel = Selection::new(start_ref, end_ref, false);
            let _ = self.term.set_selection(Some(&sel));
            self.force_rebuild = true;
            return true;
        }
        false
    }

    /// Applies a pointer press to `libghostty-vt`'s native selection [`Gesture`] state machine
    /// (handling multi-click counting, repeat distance/interval, and semantic-prompt behavior).
    pub fn gesture_press(
        &mut self,
        x_px: f64,
        y_px: f64,
        col: u16,
        row: u16,
        time_ms: u64,
    ) -> GesturePressOutcome {
        let pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        let Ok(grid_ref) = self.term.grid_ref(pt) else {
            return GesturePressOutcome::default();
        };
        let _ = self.gesture_press.set_position(x_px, y_px);
        let _ = self.gesture_press.set_time(Duration::from_millis(time_ms));
        let _ = self.gesture_press.set_repeat_interval(Duration::from_millis(450));
        let _ = self.gesture_press.set_repeat_distance(12.0);
        let maybe_sel =
            self.gesture_press.apply(&mut self.gesture, &self.term, grid_ref).ok().flatten();
        let click_count = self.gesture.click_count(&self.term).unwrap_or(1);
        if let Some(sel) = maybe_sel {
            // Honor OSC 133 semantic prompt boundary on triple-click line selection.
            if click_count >= 3 && self.policies.semantic_prompt_line_selection {
                self.select_line_at(col, row);
            } else {
                let _ = self.term.set_selection(Some(&sel));
                self.force_rebuild = true;
            }
            GesturePressOutcome { click_count, has_selection: true }
        } else {
            self.clear_selection();
            GesturePressOutcome { click_count, has_selection: false }
        }
    }

    /// Applies a pointer drag update to `libghostty-vt`'s native selection [`Gesture`] state
    /// machine, returning any requested viewport edge [`AutoscrollDirection`].
    #[allow(clippy::too_many_arguments)]
    pub fn gesture_drag(
        &mut self,
        x_px: f64,
        y_px: f64,
        col: u16,
        row: u16,
        rectangle: bool,
        geometry: GestureGeometry,
    ) -> AutoscrollDirection {
        let pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        let Ok(grid_ref) = self.term.grid_ref(pt) else {
            return AutoscrollDirection::None;
        };
        let _ = self.gesture_drag.set_position(x_px, y_px);
        let _ = self.gesture_drag.set_rectangle(rectangle);
        let vt_geom = to_vt_gesture_geometry(geometry);
        if let Ok(Some(sel)) =
            self.gesture_drag.apply(&mut self.gesture, &self.term, grid_ref, vt_geom)
        {
            let _ = self.term.set_selection(Some(&sel));
            self.force_rebuild = true;
        }
        self.gesture.autoscroll(&self.term).map(from_vt_autoscroll).unwrap_or_default()
    }

    /// Advances an active drag-selection edge autoscroll tick, scrolling the viewport and extending
    /// the selection cleanly into scrollback.
    #[allow(clippy::too_many_arguments)]
    pub fn gesture_autoscroll_tick(
        &mut self,
        x_px: f64,
        y_px: f64,
        col: u16,
        row: u16,
        rectangle: bool,
        geometry: GestureGeometry,
    ) -> AutoscrollDirection {
        let dir = self.gesture.autoscroll(&self.term).map(from_vt_autoscroll).unwrap_or_default();
        match dir {
            AutoscrollDirection::Up => self.scroll_lines(-1),
            AutoscrollDirection::Down => self.scroll_lines(1),
            AutoscrollDirection::None => return AutoscrollDirection::None,
        }
        let vp_coord = PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        };
        let _ = self.gesture_autoscroll.set_position(x_px, y_px);
        let _ = self.gesture_autoscroll.set_rectangle(rectangle);
        let vt_geom = to_vt_gesture_geometry(geometry);
        if let Ok(Some(sel)) =
            self.gesture_autoscroll.apply(&mut self.gesture, &self.term, vp_coord, vt_geom)
        {
            let _ = self.term.set_selection(Some(&sel));
            self.force_rebuild = true;
        }
        self.gesture.autoscroll(&self.term).map(from_vt_autoscroll).unwrap_or_default()
    }

    /// Completes a pointer selection gesture, returning whether dragging occurred.
    pub fn gesture_release(&mut self, cell: Option<(u16, u16)>) -> bool {
        let dragged = self.gesture.dragged(&self.term).unwrap_or(false);
        let max_x = self.cols().saturating_sub(1);
        let max_y = self.rows().saturating_sub(1);
        let grid_ref = cell.and_then(|(c, r)| {
            self.term
                .grid_ref(Point::Viewport(PointCoordinate {
                    x: c.min(max_x),
                    y: u32::from(r.min(max_y)),
                }))
                .ok()
        });
        let _ = self.gesture_release.apply(&mut self.gesture, &self.term, grid_ref);
        dragged
    }

    /// Triggers a deep-press (force-touch) word selection gesture at the active gesture anchor.
    pub fn gesture_deep_press(&mut self) -> bool {
        if let Ok(Some(sel)) = self.gesture_deep_press.apply(&mut self.gesture, &self.term) {
            let _ = self.term.set_selection(Some(&sel));
            self.force_rebuild = true;
            true
        } else {
            false
        }
    }

    /// Resets any active selection gesture state and eagerly frees tracked grid references.
    pub fn gesture_reset(&mut self) {
        self.gesture.reset(&self.term);
    }

    /// Selects all content across scrollback and the active screen.
    pub fn select_all(&mut self) {
        if let Ok(Some(sel)) = self.term.select_all() {
            let _ = self.term.set_selection(Some(&sel));
            self.force_rebuild = true;
        }
    }

    /// Clears any active selection.
    pub fn clear_selection(&mut self) {
        if self.has_selection() {
            let _ = self.term.set_selection(None);
            self.force_rebuild = true;
        }
    }

    /// Returns `true` if a non-empty selection is currently active.
    pub fn has_selection(&self) -> bool {
        self.term.selection().ok().flatten().is_some()
    }

    /// Returns the plain text of the active selection, if any.
    pub fn selection_text(&self) -> Option<String> {
        self.format_selection(FormatKind::Plain, true)
    }

    /// Formats the active selection as [`FormatKind::Plain`], [`FormatKind::Vt`] (ANSI escapes),
    /// or [`FormatKind::Html`].
    pub fn format_selection(&self, format: FormatKind, unwrap: bool) -> Option<String> {
        let opts = FormatOptions::new()
            .with_emit_format(to_vt_format(format))
            .with_unwrap(unwrap)
            .with_trim(true);
        let bytes = self.term.format_selection_alloc(opts).ok()??;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Returns the explicit OSC 8 hyperlink URI at viewport cell `(col, row)`, if any.
    pub fn hyperlink_at(&self, col: u16, row: u16) -> Option<String> {
        let pt = Point::Viewport(PointCoordinate {
            x: col.min(self.cols().saturating_sub(1)),
            y: u32::from(row.min(self.rows().saturating_sub(1))),
        });
        let grid_ref = self.term.grid_ref(pt).ok()?;
        let cell = grid_ref.cell().ok()?;
        if !cell.has_hyperlink().unwrap_or(false) {
            return None;
        }
        let mut stack = [0u8; 256];
        match grid_ref.hyperlink_uri(&mut stack) {
            Ok(0) => None,
            Ok(len) => Some(String::from_utf8_lossy(&stack[..len]).into_owned()),
            Err(ghostty_vt::Error::OutOfSpace { required }) => {
                let mut heap = vec![0u8; required];
                let len = grid_ref.hyperlink_uri(&mut heap).ok()?;
                (len > 0).then(|| String::from_utf8_lossy(&heap[..len]).into_owned())
            }
            Err(_) => None,
        }
    }

    /// Detects a clickable link at viewport cell `(col, row)` (OSC 8, URL, or `path/file.rs:42:5`).
    pub fn detect_link_at(&self, col: u16, row: u16) -> Option<DetectedLink> {
        let cols = self.cols();
        let rows = self.rows();
        if col >= cols || row >= rows {
            return None;
        }
        if let Some(url) = self.hyperlink_at(col, row) {
            let mut start_col = col;
            while start_col > 0
                && self.hyperlink_at(start_col - 1, row).as_deref() == Some(url.as_str())
            {
                start_col -= 1;
            }
            let mut end_col = col;
            while end_col + 1 < cols
                && self.hyperlink_at(end_col + 1, row).as_deref() == Some(url.as_str())
            {
                end_col += 1;
            }
            return Some(DetectedLink {
                url,
                row,
                start_col,
                end_col,
                kind: DetectedLinkKind::Osc8,
            });
        }
        let line_idx = (self.scrollbar().offset as usize).saturating_add(usize::from(row));
        let text = self.line(line_idx);
        detect_auto_link_in_line(&text, row, col)
    }

    /// Returns the total number of rows (scrollback + active screen).
    #[inline]
    pub fn line_count(&self) -> usize {
        self.term.total_rows().unwrap_or(usize::from(self.rows()))
    }

    /// Returns the plain text of 0-based screen row `index` (scrollback + active).
    pub fn line(&self, index: usize) -> String {
        let total = self.line_count();
        if index >= total {
            return String::new();
        }
        let Ok(y) = u32::try_from(index) else {
            return String::new();
        };
        let cols = self.cols();
        let mut out = String::with_capacity(usize::from(cols));
        let mut grapheme_stack = ['\0'; 16];
        for x in 0..cols {
            let Ok(grid_ref) = self.term.grid_ref(Point::Screen(PointCoordinate { x, y })) else {
                break;
            };
            let Ok(cell) = grid_ref.cell() else {
                continue;
            };
            if matches!(
                cell.wide().unwrap_or(CellWide::Narrow),
                CellWide::SpacerTail | CellWide::SpacerHead
            ) {
                continue;
            }
            match cell.content_tag().unwrap_or(CellContentTag::Codepoint) {
                CellContentTag::CodepointGrapheme => {
                    match grid_ref.graphemes(&mut grapheme_stack) {
                        Ok(len) if len > 0 => out.extend(grapheme_stack[..len].iter().copied()),
                        Err(ghostty_vt::Error::OutOfSpace { required }) => {
                            let mut heap = vec!['\0'; required];
                            if let Ok(len) = grid_ref.graphemes(&mut heap) {
                                out.extend(heap[..len].iter().copied());
                            }
                        }
                        _ => out.push(' '),
                    }
                }
                CellContentTag::Codepoint => {
                    let cp = cell.codepoint().unwrap_or(0);
                    if cp == 0 {
                        out.push(' ');
                    } else {
                        out.push(char::from_u32(cp).unwrap_or(' '));
                    }
                }
                CellContentTag::BgColorPalette | CellContentTag::BgColorRgb => out.push(' '),
            }
        }
        while out.ends_with(' ') {
            out.pop();
        }
        out
    }

    /// Returns plain text of the currently visible viewport rows, joined by `\n`.
    pub fn screen_text(&self) -> String {
        let sb = self.scrollbar();
        let rows = usize::from(self.rows());
        let start = sb.offset as usize;
        let mut lines = Vec::with_capacity(rows);
        for i in 0..rows {
            lines.push(self.line(start + i));
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines.join("\n")
    }

    /// Returns plain text of the entire buffer including scrollback.
    pub fn full_text(&self) -> String {
        self.format_screen(FormatKind::Plain, false)
    }

    /// Formats the terminal buffer as [`FormatKind::Plain`], [`FormatKind::Vt`] (preserving
    /// ANSI colors, styles, palette, modes, cursor, and OSC 8 hyperlinks), or [`FormatKind::Html`].
    pub fn format_screen(&self, format: FormatKind, unwrap: bool) -> String {
        let mut opts = fmt::FormatterOptions::new()
            .with_format(to_vt_format(format))
            .with_unwrap(unwrap)
            .with_trim(true);
        if format == FormatKind::Vt {
            opts = opts
                .with_palette(true)
                .with_modes(true)
                .with_scrolling_region(true)
                .with_tabstops(true)
                .with_pwd(true)
                .with_keyboard(true)
                .with_cursor(true)
                .with_style(true)
                .with_hyperlink(true)
                .with_protection(true)
                .with_kitty_keyboard(true)
                .with_charsets(true);
        }
        let Ok(mut formatter) = fmt::Formatter::new(&self.term, opts) else {
            return self.screen_text();
        };
        match formatter.format_alloc() {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(_) => self.screen_text(),
        }
    }

    /// Returns the unfinished VT parser continuation bytes recorded by `libghostty-vt` (useful for
    /// lossless session handoff or snapshot resume when the parser was mid-sequence).
    pub fn continuation(&self) -> Vec<u8> {
        self.term.continuation().unwrap_or_default()
    }

    /// Encodes a CRC-protected binary snapshot of the full terminal state.
    pub fn snapshot(&self) -> Vec<u8> {
        snapshot::encode(&self.term).map(|b| b.to_vec()).unwrap_or_default()
    }

    /// Restores terminal state from a binary snapshot produced by [`Self::snapshot`].
    pub fn restore_snapshot(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let Ok(restored) = snapshot::Decoder::from_slice(bytes).decode() else {
            return false;
        };
        self.install_restored_terminal(restored)
    }

    /// Restores terminal state progressively page-by-page from a binary snapshot, invoking
    /// `on_progress(rows_restored, estimated_total_rows)` after each history page is loaded.
    pub fn restore_snapshot_with_progress(
        &mut self,
        bytes: &[u8],
        mut on_progress: impl FnMut(u64, Option<u64>),
    ) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let mut decoder = snapshot::Decoder::from_slice(bytes);
        if decoder.ready().is_err() {
            return false;
        }
        let total = decoder.history_rows_primary().ok().flatten();
        let mut restored_rows = 0u64;
        loop {
            match decoder.next_page() {
                Ok(Some(snapshot::Progress::Page { rows, .. })) => {
                    restored_rows = restored_rows.saturating_add(rows as u64);
                    on_progress(restored_rows, total);
                }
                Ok(Some(snapshot::Progress::Image { .. })) => {
                    on_progress(restored_rows, total);
                }
                Ok(None) => break,
                Err(_) => return false,
            }
        }
        let Some(restored) = decoder.into_terminal() else {
            return false;
        };
        self.install_restored_terminal(restored)
    }

    fn install_restored_terminal(&mut self, mut restored: Terminal) -> bool {
        let _ = restored.set_scrollback_max_bytes(Some(self.max_scrollback_bytes));
        let _ = restored.set_scrollback_max_lines(Some(self.max_scrollback_lines));
        let _ = restored.set_continuation_max_bytes(65_536);
        restored.set_clipboard_write_policy(if self.clipboard_write_allowed {
            ClipboardWritePolicy::Allow
        } else {
            ClipboardWritePolicy::Deny
        });
        self.policies.apply_to(&mut restored);
        apply_theme_to_terminal(&mut restored, &self.theme);
        let _ =
            restored.set_default_cursor_style(Some(to_vt_cursor_style(self.default_cursor_style)));
        let _ = restored.set_default_cursor_blink(Some(self.default_cursor_blink));

        let hold_capture = Rc::new(RefCell::new(HoldCapture::new(self.theme.clone())));
        install_render_hold_cb(&mut restored, Rc::clone(&hold_capture));

        let Ok(search) = Search::new(&restored) else {
            return false;
        };

        self.gesture.reset(&self.term);
        self.cols = restored.cols().unwrap_or(self.cols);
        self.rows = restored.rows().unwrap_or(self.rows);
        self.term = restored;
        self.search = search;
        self.search_query.clear();
        self.search_dirty = false;
        self.hold_capture = hold_capture;
        self.hold_started_ms = None;
        self.last_compression_activity = None;
        self.compression_pending = false;
        self.last_prompt_row = None;
        self.osc52_scanner.reset();
        #[cfg(feature = "kitty-graphics")]
        {
            self.image_cache.clear();
            self.image_cache_bytes = 0;
            self.injected_images.clear();
            self.last_image_gen = 0;
        }
        self.viewport.prev_ids.clear();
        self.force_rebuild = true;
        true
    }

    /// Encodes a `ghostty_vt::key::Event` using the terminal's current modes (Kitty keyboard
    /// protocol, DECCKM, option-as-alt, etc.), appending bytes into `out`.
    pub fn encode_vt_key(&mut self, event: &key::Event, out: &mut Vec<u8>) {
        self.key_encoder.set_options_from_terminal(&self.term);
        self.key_encoder.set_macos_option_as_alt(to_vt_option_as_alt(self.option_as_alt));
        let _ = self.key_encoder.encode_to_vec(event, out);
    }

    /// Encodes a mouse button press/release or wheel tick when mouse tracking is active,
    /// appending bytes into `out`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_mouse_button(
        &mut self,
        button: MouseButton,
        pressed: bool,
        x_px: f32,
        y_px: f32,
        cell_w: u32,
        cell_h: u32,
        mods: key::Mods,
        out: &mut Vec<u8>,
    ) {
        if !self.is_mouse_tracking() {
            return;
        }
        if !pressed
            && matches!(
                button,
                MouseButton::WheelUp
                    | MouseButton::WheelDown
                    | MouseButton::WheelLeft
                    | MouseButton::WheelRight
            )
        {
            return;
        }
        let vt_btn = to_vt_mouse_button(button);
        let action = if pressed { mouse::Action::Press } else { mouse::Action::Release };
        self.configure_mouse_encoder(cell_w, cell_h, pressed);
        let Ok(mut ev) = mouse::Event::new() else {
            return;
        };
        ev.set_action(action)
            .set_button(Some(vt_btn))
            .set_mods(mods)
            .set_position(mouse::Position { x: x_px.max(0.0), y: y_px.max(0.0) });
        let _ = self.mouse_encoder.encode_to_vec(&ev, out);
    }

    /// Encodes a mouse motion event when motion tracking is active, appending bytes into `out`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_mouse_motion(
        &mut self,
        button: Option<MouseButton>,
        x_px: f32,
        y_px: f32,
        cell_w: u32,
        cell_h: u32,
        mods: key::Mods,
        out: &mut Vec<u8>,
    ) {
        if !self.is_mouse_tracking() {
            return;
        }
        let vt_btn = button.map(to_vt_mouse_button);
        self.configure_mouse_encoder(cell_w, cell_h, vt_btn.is_some());
        let Ok(mut ev) = mouse::Event::new() else {
            return;
        };
        ev.set_action(mouse::Action::Motion)
            .set_button(vt_btn)
            .set_mods(mods)
            .set_position(mouse::Position { x: x_px.max(0.0), y: y_px.max(0.0) });
        let _ = self.mouse_encoder.encode_to_vec(&ev, out);
    }

    fn configure_mouse_encoder(&mut self, cell_w: u32, cell_h: u32, any_button_pressed: bool) {
        let cw = cell_w.max(1);
        let ch = cell_h.max(1);
        let cols = u32::from(self.cols());
        let rows = u32::from(self.rows());
        self.mouse_encoder
            .set_options_from_terminal(&self.term)
            .set_size(mouse::EncoderSize {
                screen_width: cols.saturating_mul(cw),
                screen_height: rows.saturating_mul(ch),
                cell_width: cw,
                cell_height: ch,
                padding_top: 0,
                padding_bottom: 0,
                padding_right: 0,
                padding_left: 0,
            })
            .set_any_button_pressed(any_button_pressed)
            .set_track_last_cell(true);
    }

    /// Encodes focus gained/lost (`CSI I` / `CSI O`) when DEC mode 1004 is enabled.
    pub fn encode_focus(&self, focused: bool, out: &mut Vec<u8>) {
        if !self.is_focus_reporting() {
            return;
        }
        let ev = if focused { focus::Event::Gained } else { focus::Event::Lost };
        let mut buf = [0u8; 8];
        if let Ok(len) = ev.encode(&mut buf) {
            out.extend_from_slice(&buf[..len]);
        }
    }

    /// Sanitizes and encodes clipboard paste text (honoring DEC mode 2004 bracketed paste).
    pub fn encode_paste(&self, text: &str, out: &mut Vec<u8>) {
        if text.is_empty() {
            return;
        }
        let bracketed = self.is_bracketed_paste();
        let mut input = text.as_bytes().to_vec();
        let start = out.len();
        out.resize(start + input.len().saturating_add(32), 0);
        match paste::encode(&mut input, bracketed, &mut out[start..]) {
            Ok(len) => out.truncate(start + len),
            Err(ghostty_vt::Error::OutOfSpace { required }) => {
                let mut retry = text.as_bytes().to_vec();
                out.resize(start + required, 0);
                match paste::encode(&mut retry, bracketed, &mut out[start..]) {
                    Ok(len) => out.truncate(start + len),
                    Err(_) => out.truncate(start),
                }
            }
            Err(_) => out.truncate(start),
        }
    }

    /// Encodes a clipboard reply for an OSC 52 `?` query (`\x1b]52;c;<base64>\x1b\\`).
    pub fn encode_clipboard_read_reply(&self, text: &str) -> Vec<u8> {
        self.encode_clipboard_read_reply_for("c", text)
    }

    /// Encodes a clipboard reply targeting a specific OSC 52 `location` (e.g. `"c"` or `"p"`).
    pub fn encode_clipboard_read_reply_for(&self, location: &str, text: &str) -> Vec<u8> {
        let loc = if location.is_empty() { "c" } else { location };
        let encoded = base64_encode(text.as_bytes());
        let mut out = Vec::with_capacity(encoded.len() + loc.len() + 9);
        out.extend_from_slice(b"\x1b]52;");
        out.extend_from_slice(loc.as_bytes());
        out.push(b';');
        out.extend_from_slice(encoded.as_bytes());
        out.extend_from_slice(b"\x1b\\");
        out
    }

    /// Fast O(1) check whether any native Kitty Graphics images have been uploaded.
    #[cfg(feature = "kitty-graphics")]
    #[inline]
    pub fn has_native_kitty_graphics(&self) -> bool {
        self.term.kitty_graphics().ok().and_then(|g| g.generation().ok()).is_some_and(|g| g > 0)
    }

    /// Advances playing Kitty Graphics animations (GIF/APNG) to `now_ms` and returns the remaining
    /// delay in milliseconds until the next animation frame is due, or `None` when idle.
    #[cfg(feature = "kitty-graphics")]
    pub fn tick_kitty_animations(&mut self, now_ms: u64) -> Option<u64> {
        let gen_before = self.term.kitty_graphics().ok().and_then(|g| g.generation().ok());
        let next_due_ms = self.term.tick_kitty_animations(now_ms).ok().flatten();
        let gen_after = self.term.kitty_graphics().ok().and_then(|g| g.generation().ok());
        if gen_after != gen_before {
            // Invalidate image placement generation without forcing text row re-extraction.
            self.last_image_gen = self.last_image_gen.wrapping_sub(1);
        }
        next_due_ms.map(|due| due.saturating_sub(now_ms).max(1))
    }

    /// Returns the configured `libghostty-vt` raw Kitty Graphics storage limit in bytes.
    #[cfg(feature = "kitty-graphics")]
    pub fn kitty_storage_limit(&self) -> u64 {
        self.term.kitty_image_storage_limit().unwrap_or(self.policies.kitty_storage_limit_bytes)
    }

    /// Updates the `libghostty-vt` raw Kitty Graphics storage limit in bytes (`0` disables Kitty
    /// Graphics storage and evicts existing images).
    #[cfg(feature = "kitty-graphics")]
    pub fn set_kitty_storage_limit(&mut self, limit_bytes: u64) {
        self.policies.kitty_storage_limit_bytes = limit_bytes;
        let _ = self.term.set_kitty_image_storage_limit(limit_bytes);
        if limit_bytes == 0 {
            self.image_cache.clear();
            self.image_cache_bytes = 0;
            self.last_image_gen = self.last_image_gen.wrapping_sub(1);
        }
    }

    /// Updates the allowed directory for Kitty Graphics temporary file transfers (`t=t`).
    #[cfg(feature = "kitty-graphics")]
    pub fn set_kitty_temp_file_dir(&mut self, dir: Option<&str>) {
        self.policies.kitty_temp_file_dir = dir.map(str::to_owned);
        let _ = self.term.set_kitty_image_temp_file_dir(dir);
    }

    /// Returns the number of currently active Kitty Graphics placements (native + injected).
    #[cfg(feature = "kitty-graphics")]
    pub fn kitty_image_count(&self) -> usize {
        let mut native_count = 0usize;
        if let Ok(graphics) = self.term.kitty_graphics()
            && graphics.generation().unwrap_or(0) > 0
            && let Ok(mut iter) = PlacementIterator::new()
            && let Ok(mut it) = iter.update(&graphics)
        {
            while it.next().is_some() {
                native_count += 1;
            }
        }
        native_count.saturating_add(self.injected_images.len())
    }

    /// Injects a raw straight-alpha RGBA8 inline image at viewport cell `(col, row)`, returning
    /// its assigned image ID (or `0` if dimensions/length are invalid).
    #[cfg(feature = "kitty-graphics")]
    #[allow(clippy::too_many_arguments)]
    pub fn inject_inline_image_rgba(
        &mut self,
        col: u16,
        row: u16,
        cols: u16,
        rows: u16,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        layer: ImageLayerKind,
        z: i32,
    ) -> u32 {
        let expected = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4));
        if width == 0 || height == 0 || expected != Some(rgba.len()) {
            return 0;
        }
        let id = self.next_injected_id;
        self.next_injected_id = self.next_injected_id.wrapping_add(1).max(0x8000_0001);
        let generation = self.next_injected_gen;
        self.next_injected_gen = self.next_injected_gen.wrapping_add(1).max(1);
        let screen_row = (self.scrollbar().offset as usize).saturating_add(usize::from(row));
        let placement = ImagePlacement {
            image_id: id,
            image_generation: generation,
            placement_id: id,
            layer,
            z,
            viewport_col: i32::from(col),
            viewport_row: i32::from(row),
            grid_cols: u32::from(cols.max(1)),
            grid_rows: u32::from(rows.max(1)),
            cell_offset_x: 0,
            cell_offset_y: 0,
            pixel_width: 0,
            pixel_height: 0,
            source_x: 0,
            source_y: 0,
            source_width: width,
            source_height: height,
        };
        let texture = ImageTexture { id, generation, width, height, rgba: Arc::from(rgba) };
        self.injected_images.push(InjectedImage { placement, texture, screen_row });
        self.force_rebuild = true;
        id
    }

    /// Removes all injected inline images.
    #[cfg(feature = "kitty-graphics")]
    pub fn clear_injected_images(&mut self) {
        if !self.injected_images.is_empty() {
            self.injected_images.clear();
            self.force_rebuild = true;
        }
    }

    /// Looks up a decoded RGBA8 texture by `(image_id, generation)` for rendering.
    #[cfg(feature = "kitty-graphics")]
    pub fn image_texture(&self, image_id: u32, generation: u64) -> Option<&ImageTexture> {
        if let Some(cached) = self.image_cache.get(&(image_id, generation)) {
            return Some(&cached.data);
        }
        self.injected_images
            .iter()
            .find(|img| img.texture.id == image_id && img.texture.generation == generation)
            .map(|img| &img.texture)
    }

    /// Synchronizes the reusable [`ViewportBuffer`] from `libghostty-vt` in place.
    ///
    /// Returns `true` if any visible state changed (and [`ViewportBuffer::revision`] was bumped),
    /// or `false` on the O(1) idle fast path (zero cell iteration, zero allocations).
    pub fn sync_viewport(&mut self) -> bool {
        // 1. Honor DEC 2026 synchronized output hold: freeze the last committed viewport.
        if self.is_render_held() {
            let mut hold = self.hold_capture.borrow_mut();
            if hold.has_uncommitted_pre_hold {
                hold.has_uncommitted_pre_hold = false;
                let same_as_viewport = self.has_synced_once
                    && self.viewport.cols == hold.captured_cols
                    && self.viewport.rows == hold.captured_rows_count
                    && self.viewport.fg == hold.captured_fg
                    && self.viewport.bg == hold.captured_bg
                    && self.viewport.cursor_color == hold.captured_cursor_color
                    && self.viewport.cursor == hold.captured_cursor
                    && self.viewport.row_count() == hold.captured_rows.len()
                    && (0..hold.captured_rows.len()).all(|i| {
                        self.viewport.row(i).is_some_and(|r| r.same_content(&hold.captured_rows[i]))
                    });

                if !same_as_viewport {
                    // Commit the pre-hold snapshot captured right before `\x1b[?2026h`.
                    let target_rows = hold.captured_rows.len();
                    if self.viewport.row_pool.len() < target_rows {
                        self.viewport.row_pool.resize_with(target_rows, CachedRow::default);
                    }
                    self.viewport.active_slots.clear();
                    self.viewport.prev_ids.clear();
                    for (i, src) in hold.captured_rows.iter_mut().enumerate() {
                        std::mem::swap(&mut self.viewport.row_pool[i], src);
                        self.viewport.active_slots.push(i);
                        let id = self.viewport.row_pool[i].id;
                        if id != [0, 0] {
                            self.viewport.prev_ids.push((id, i));
                        }
                    }
                    self.viewport.cols = hold.captured_cols;
                    self.viewport.rows = hold.captured_rows_count;
                    self.viewport.fg = hold.captured_fg;
                    self.viewport.bg = hold.captured_bg;
                    self.viewport.cursor_color = hold.captured_cursor_color;
                    self.viewport.palette = hold.captured_palette;
                    self.viewport.cursor = hold.captured_cursor;
                    self.viewport.revision = self.viewport.revision.wrapping_add(1).max(1);
                    self.force_rebuild = true;
                    self.has_synced_once = true;
                    self.last_sync_reused = 0;
                    self.last_sync_extracted = target_rows;
                    return true;
                }
            }
            drop(hold);
            if self.has_synced_once {
                self.last_sync_reused = self.viewport.row_count();
                self.last_sync_extracted = 0;
                return false;
            }
        }

        // 2. Refresh active search if terminal output mutated.
        if !self.search_query.is_empty() && self.search_dirty {
            let _ = self.search.run(&self.term);
            self.search_dirty = false;
            self.force_rebuild = true;
        }

        let scrollbar = self.scrollbar();
        let reverse_video = self.is_reverse_video();
        let alt_screen = self.is_alternate_screen();
        self.collect_search_highlights_into(scrollbar);

        // Capture per-row dirty bits from `Terminal` BEFORE `render_state.update` consumes them.
        // This lets `sync_rows_in_place` reuse unchanged scrolled rows via `RowId` even when
        // `snapshot.dirty() == Dirty::Full` (e.g. 1-line terminal scroll or wheel scroll).
        self.viewport.term_row_dirty.clear();
        if self.term_mutated && self.has_synced_once && !self.force_rebuild {
            for y in 0..self.rows {
                let row_dirty = self
                    .term
                    .grid_ref(Point::Viewport(PointCoordinate { x: 0, y: u32::from(y) }))
                    .ok()
                    .and_then(|g| g.row().ok())
                    .and_then(|r| r.is_dirty().ok())
                    .unwrap_or(true);
                self.viewport.term_row_dirty.push(row_dirty);
            }
        }
        self.term_mutated = false;

        // 3. Update persistent RenderState from Terminal.
        let Ok(snapshot) = self.render_state.update(&self.term) else {
            return false;
        };

        let dirty = snapshot.dirty().unwrap_or(Dirty::Full);
        #[cfg(feature = "kitty-graphics")]
        let img_gen = snapshot.image_placements_generation().unwrap_or(0);
        #[cfg(feature = "kitty-graphics")]
        let images_changed = img_gen != self.last_image_gen;
        #[cfg(not(feature = "kitty-graphics"))]
        let images_changed = false;

        // O(1) idle fast path: zero work, zero allocations.
        if self.has_synced_once
            && dirty == Dirty::Clean
            && !self.force_rebuild
            && !images_changed
            && self.viewport.scrollbar == scrollbar
            && self.viewport.reverse_video == reverse_video
            && self.viewport.alt_screen == alt_screen
            && self.viewport.search_highlights == self.search_scratch
        {
            let _ = snapshot.clean();
            self.last_sync_reused = self.viewport.row_count();
            self.last_sync_extracted = 0;
            return false;
        }

        let cols = snapshot.cols().unwrap_or(self.cols);
        let rows = snapshot.rows().unwrap_or(self.rows);
        let colors = snapshot.colors().ok();
        let default_fg =
            colors.as_ref().map(|c| from_vt_rgb(c.foreground)).unwrap_or(self.theme.foreground);
        let default_bg =
            colors.as_ref().map(|c| from_vt_rgb(c.background)).unwrap_or(self.theme.background);
        let cursor_color =
            colors.as_ref().and_then(|c| c.cursor.map(from_vt_rgb)).unwrap_or(self.theme.cursor);
        let palette: [Rgb; 256] =
            colors.as_ref().map(|c| c.palette.map(from_vt_rgb)).unwrap_or(self.theme.palette);

        let cursor = extract_cursor(&snapshot, &self.term);

        let can_reuse = self.has_synced_once
            && !self.force_rebuild
            && self.viewport.cols == cols
            && self.viewport.rows == rows
            && self.viewport.fg == default_fg
            && self.viewport.bg == default_bg
            && self.viewport.palette == palette
            && self.viewport.alt_screen == alt_screen;

        let (reused, extracted) = sync_rows_in_place(
            &snapshot,
            &mut self.row_iter,
            &mut self.cell_iter,
            rows,
            dirty,
            can_reuse,
            default_fg,
            &palette,
            &mut self.viewport,
            &mut self.grapheme_scratch,
        );
        self.last_sync_reused = reused;
        self.last_sync_extracted = extracted;

        // 4. Sync visible Kitty Graphics placements with bounded LRU RGBA cache.
        #[cfg(feature = "kitty-graphics")]
        {
            sync_kitty_images(
                &self.term,
                &snapshot,
                &mut self.image_iter,
                &mut self.image_cache,
                &mut self.image_cache_bytes,
                self.image_cache_max_entries,
                self.image_cache_max_bytes,
                &mut self.image_use_clock,
                &self.injected_images,
                scrollbar,
                rows,
                &mut self.viewport.images,
            );
            self.last_image_gen = img_gen;
        }

        let _ = snapshot.clean();
        self.viewport.cols = cols;
        self.viewport.rows = rows;
        self.viewport.fg = default_fg;
        self.viewport.bg = default_bg;
        self.viewport.cursor_color = cursor_color;
        self.viewport.palette = palette;
        self.viewport.reverse_video = reverse_video;
        self.viewport.alt_screen = alt_screen;
        self.viewport.cursor = cursor;
        self.viewport.scrollbar = scrollbar;
        std::mem::swap(&mut self.viewport.search_highlights, &mut self.search_scratch);
        self.viewport.revision = self.viewport.revision.wrapping_add(1).max(1);
        self.force_rebuild = false;
        self.has_synced_once = true;
        true
    }

    /// Returns a reference to the current reusable [`ViewportBuffer`].
    #[inline]
    pub fn viewport(&self) -> &ViewportBuffer {
        &self.viewport
    }

    /// Returns current heap memory diagnostics for this engine.
    pub fn memory_usage(&self) -> MemoryUsage {
        #[cfg(feature = "kitty-graphics")]
        let (kitty_image_cache_bytes, injected_image_bytes) = (
            self.image_cache_bytes,
            self.injected_images.iter().map(|img| img.texture.rgba.len()).sum(),
        );
        #[cfg(not(feature = "kitty-graphics"))]
        let (kitty_image_cache_bytes, injected_image_bytes) = (0, 0);

        let scratch_bytes = self.grapheme_scratch.capacity()
            + self.search_scratch.capacity() * std::mem::size_of::<HighlightSpan>()
            + self.search_query.capacity()
            + self.osc52_scanner.buf.capacity();

        MemoryUsage {
            viewport_bytes: self.viewport.heap_bytes(),
            kitty_image_cache_bytes,
            injected_image_bytes,
            scratch_bytes,
            scrollback_budget_bytes: self.max_scrollback_bytes,
            total_rows: self.line_count(),
            viewport_rows: self.rows(),
            last_sync_reused_rows: self.last_sync_reused,
            last_sync_extracted_rows: self.last_sync_extracted,
        }
    }

    /// Releases excess capacity in reusable buffers, compresses cold `libghostty-vt` scrollback
    /// pages, drops unused Kitty Graphics cache entries, and releases lazy DEC 2026 capture state
    /// when not currently held.
    pub fn shrink_to_fit(&mut self) {
        self.gesture.reset(&self.term);
        let _ = self.compress(CompressionMode::Full);
        self.viewport.shrink_to_fit();
        self.grapheme_scratch.clear();
        self.grapheme_scratch.shrink_to_fit();
        self.search_scratch.clear();
        self.search_scratch.shrink_to_fit();
        self.osc52_scanner.buf.shrink_to_fit();
        {
            let mut hold = self.hold_capture.borrow_mut();
            if !hold.held {
                hold.clear_capture();
                hold.captured_rows.shrink_to_fit();
                hold.render_state = None;
                hold.row_iter = None;
                hold.cell_iter = None;
            }
        }
        #[cfg(feature = "kitty-graphics")]
        {
            let visible = &self.viewport.images;
            self.image_cache.retain(|&(id, gen_), _| {
                visible.iter().any(|p| p.image_id == id && p.image_generation == gen_)
            });
            self.image_cache_bytes =
                self.image_cache.values().map(|entry| entry.data.rgba.len()).sum();
            self.image_cache.shrink_to_fit();
        }
    }

    fn collect_search_highlights_into(&mut self, scrollbar: ScrollbarInfo) {
        self.search_scratch.clear();
        if self.search_query.is_empty() {
            return;
        }
        let Ok(matches) = self.search.viewport_matches(&self.term) else {
            return;
        };
        if matches.is_empty() {
            return;
        }
        let selected = self.search.selected_match(&self.term).ok().flatten();
        let cols = self.cols();
        let rows = u32::from(self.rows());
        let vp_top = scrollbar.offset as u32;
        let vp_bottom = vp_top.saturating_add(rows);

        for m in matches {
            let active =
                selected.as_ref().is_some_and(|s| m.equals(&self.term, s).unwrap_or(false));
            let ordered = m.to_ordered(&self.term, selection::Order::Forward).unwrap_or(m);
            let Ok(Some(start)) =
                self.term.point_from_grid_ref(&ordered.start(), PointSpace::Screen)
            else {
                continue;
            };
            let Ok(Some(end)) = self.term.point_from_grid_ref(&ordered.end(), PointSpace::Screen)
            else {
                continue;
            };
            if end.y < vp_top || start.y >= vp_bottom {
                continue;
            }
            let r_start = start.y.max(vp_top);
            let r_end = end.y.min(vp_bottom.saturating_sub(1));
            for sy in r_start..=r_end {
                let start_col = if sy == start.y { start.x } else { 0 };
                let end_col = if sy == end.y { end.x } else { cols.saturating_sub(1) };
                self.search_scratch.push(HighlightSpan {
                    row: (sy - vp_top) as u16,
                    start_col,
                    end_col,
                    active,
                });
            }
        }
    }
}

#[cfg(feature = "kitty-graphics")]
#[allow(clippy::too_many_arguments)]
fn sync_kitty_images(
    term: &Terminal,
    snapshot: &render::Snapshot<'_>,
    image_iter: &mut ImageIterator,
    image_cache: &mut HashMap<(u32, u64), CachedTexture>,
    image_cache_bytes: &mut usize,
    image_cache_max_entries: usize,
    image_cache_max_bytes: usize,
    image_use_clock: &mut u64,
    injected_images: &[InjectedImage],
    scrollbar: ScrollbarInfo,
    rows: u16,
    out_images: &mut Vec<ImagePlacement>,
) {
    out_images.clear();
    *image_use_clock = image_use_clock.wrapping_add(1);
    let clock = *image_use_clock;

    let graphics = term.kitty_graphics().ok();
    if let Ok(mut img_iteration) = image_iter.update(snapshot) {
        while let Some(Ok(p)) = img_iteration.next() {
            let key = (p.image_id, p.image_generation);
            let has_tex = if let Some(entry) = image_cache.get_mut(&key) {
                entry.last_used = clock;
                true
            } else if let Some(g) = graphics.as_ref()
                && let Some(img) = g.image(p.image_id)
            {
                let decoded = (|| {
                    let width = img.width().ok()?;
                    let height = img.height().ok()?;
                    let format = img.format().ok()?;
                    let raw = img.data().ok()?;
                    decode_kitty_image_rgba(
                        p.image_id,
                        p.image_generation,
                        width,
                        height,
                        format,
                        raw,
                    )
                })();
                if let Some(tex) = decoded {
                    let bytes = tex.rgba.len();
                    image_cache.insert(key, CachedTexture { data: tex, last_used: clock });
                    *image_cache_bytes = image_cache_bytes.saturating_add(bytes);
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if has_tex {
                out_images.push(ImagePlacement {
                    image_id: p.image_id,
                    image_generation: p.image_generation,
                    placement_id: p.placement_id,
                    layer: from_vt_image_layer(p.layer),
                    z: p.z,
                    viewport_col: p.viewport_col,
                    viewport_row: p.viewport_row,
                    grid_cols: p.grid_cols,
                    grid_rows: p.grid_rows,
                    cell_offset_x: p.cell_offset_x,
                    cell_offset_y: p.cell_offset_y,
                    pixel_width: p.pixel_width,
                    pixel_height: p.pixel_height,
                    source_x: p.source_x,
                    source_y: p.source_y,
                    source_width: p.source_width,
                    source_height: p.source_height,
                });
            }
        }
    }

    // Enforce strict LRU entry count and byte ceiling on decoded Kitty images.
    while image_cache.len() > image_cache_max_entries
        || (*image_cache_bytes > image_cache_max_bytes && image_cache.len() > 1)
    {
        let evict_key = image_cache
            .iter()
            .filter(|(_, v)| v.last_used < clock)
            .min_by_key(|(_, v)| v.last_used)
            .map(|(&k, _)| k);
        let Some(k) = evict_key else {
            break;
        };
        if let Some(removed) = image_cache.remove(&k) {
            *image_cache_bytes = image_cache_bytes.saturating_sub(removed.data.rgba.len());
        }
    }

    if !injected_images.is_empty() {
        let vp_top = scrollbar.offset as i64;
        let vp_rows = i64::from(rows);
        for img in injected_images {
            let rel_row = img.screen_row as i64 - vp_top;
            let bottom = rel_row.saturating_add(i64::from(img.placement.grid_rows.max(1)));
            if bottom <= 0 || rel_row >= vp_rows {
                continue;
            }
            let mut p = img.placement;
            p.viewport_row = rel_row.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            out_images.push(p);
        }
    }

    if out_images.len() > 1 {
        out_images.sort_unstable_by_key(|p| (p.layer, p.z, p.image_id, p.placement_id));
    }
}

/// Two-pass zero-allocation in-place row synchronization using [`ViewportBuffer`]'s slot pool.
///
/// Returns `(reused_rows, extracted_rows)`.
#[allow(clippy::too_many_arguments)]
fn sync_rows_in_place(
    snapshot: &render::Snapshot<'_>,
    row_iter: &mut RowIterator,
    cell_iter: &mut CellIterator,
    rows: u16,
    dirty: Dirty,
    can_reuse: bool,
    default_fg: Rgb,
    palette: &[Rgb; 256],
    viewport: &mut ViewportBuffer,
    grapheme_scratch: &mut String,
) -> (usize, usize) {
    let target_rows = usize::from(rows);

    // Ensure slot pool has at least `target_rows` reusable rows.
    if viewport.row_pool.len() < target_rows {
        viewport.row_pool.resize_with(target_rows, CachedRow::default);
    }

    viewport.slot_claimed.clear();
    viewport.slot_claimed.resize(viewport.row_pool.len(), false);
    viewport.planned_slots.clear();

    let mut reused_count = 0usize;
    let mut extracted_count = 0usize;

    // Pass 1: match clean rows against previous frame's `(RowId, slot)` table and claim their
    // slots before overwriting any evicted slot (skipping any off-viewport overscan rows).
    if let Ok(mut iter) = row_iter.update(snapshot) {
        let mut idx = 0usize;
        while let Some(row) = iter.next() {
            let vy = row.viewport_y().unwrap_or(idx as i32);
            if vy < 0 || vy >= i32::from(rows) {
                continue;
            }
            let row_id = row.id().map(|id| id.0).unwrap_or([0, 0]);
            let row_dirty = if dirty == Dirty::Partial {
                row.dirty().unwrap_or(true)
            } else {
                viewport.term_row_dirty.get(idx).copied().unwrap_or(true)
            };
            let row_sel = row.selection().ok().flatten().map(|s| (s.start_x, s.end_x));

            let matched = if can_reuse && !row_dirty && row_id != [0, 0] {
                viewport.prev_ids.iter().find_map(|&(prev_id, slot)| {
                    if prev_id == row_id
                        && !viewport.slot_claimed[slot]
                        && viewport.row_pool[slot].selection == row_sel
                    {
                        Some(slot)
                    } else {
                        None
                    }
                })
            } else {
                None
            };

            if let Some(slot) = matched {
                viewport.slot_claimed[slot] = true;
                viewport.planned_slots.push(Some(slot));
                reused_count += 1;
            } else {
                viewport.planned_slots.push(None);
            }
            idx += 1;
        }
    }

    // Pass 2: extract only dirty/unmatched rows into unclaimed pool slots in place.
    let mut free_cursor = 0usize;
    let mut next_free = |claimed: &mut Vec<bool>, pool: &mut Vec<CachedRow>| -> usize {
        while free_cursor < claimed.len() && claimed[free_cursor] {
            free_cursor += 1;
        }
        if free_cursor < claimed.len() {
            let slot = free_cursor;
            claimed[slot] = true;
            free_cursor += 1;
            slot
        } else {
            let slot = pool.len();
            pool.push(CachedRow::default());
            claimed.push(true);
            free_cursor = slot + 1;
            slot
        }
    };

    if let Ok(mut iter) = row_iter.update(snapshot) {
        let mut idx = 0usize;
        while let Some(row) = iter.next() {
            let vy = row.viewport_y().unwrap_or(idx as i32);
            if vy < 0 || vy >= i32::from(rows) {
                continue;
            }
            if idx < viewport.planned_slots.len() && viewport.planned_slots[idx].is_none() {
                let slot = next_free(&mut viewport.slot_claimed, &mut viewport.row_pool);
                let row_id = row.id().map(|id| id.0).unwrap_or([0, 0]);
                let row_sel = row.selection().ok().flatten().map(|s| (s.start_x, s.end_x));
                extract_row_into(
                    row,
                    cell_iter,
                    row_id,
                    row_sel,
                    default_fg,
                    palette,
                    &mut viewport.row_pool[slot],
                    grapheme_scratch,
                );
                viewport.planned_slots[idx] = Some(slot);
                extracted_count += 1;
            }
            idx += 1;
        }
    }

    // Pad with blank rows if libghostty-vt yielded fewer rows than `target_rows`.
    while viewport.planned_slots.len() < target_rows {
        let slot = next_free(&mut viewport.slot_claimed, &mut viewport.row_pool);
        viewport.row_pool[slot].clear_for_reuse();
        viewport.planned_slots.push(Some(slot));
    }

    // Commit active slot list and rebuild L1-resident `(RowId, slot)` table.
    viewport.active_slots.clear();
    viewport.prev_ids.clear();
    for slot_opt in &viewport.planned_slots {
        if let Some(slot) = *slot_opt {
            viewport.active_slots.push(slot);
            let id = viewport.row_pool[slot].id;
            if id != [0, 0] {
                viewport.prev_ids.push((id, slot));
            }
        }
    }

    (reused_count, extracted_count)
}

#[allow(clippy::too_many_arguments)]
fn extract_row_into(
    row: &render::RowIteration<'_>,
    cell_iter: &mut CellIterator,
    id: [u64; 2],
    selection: Option<(u16, u16)>,
    default_fg: Rgb,
    palette: &[Rgb; 256],
    out: &mut CachedRow,
    grapheme_scratch: &mut String,
) {
    out.clear_for_reuse();
    out.id = id;
    out.selection = selection;

    let raw_row = row.raw_row().ok();
    out.wrapped = raw_row.and_then(|r| r.is_wrapped().ok()).unwrap_or(false);
    out.semantic_prompt = raw_row
        .and_then(|r| r.semantic_prompt().ok())
        .map(from_vt_semantic_prompt)
        .unwrap_or(SemanticPromptKind::None);

    let mut raw_col: u16 = 0;
    let mut pending_spaces: u16 = 0;
    let mut pending_start_col: u16 = 0;
    let mut pending_attrs = CellAttrs::default();

    if let Ok(mut cells) = cell_iter.update(row) {
        while let Some(cell) = cells.next() {
            let col = raw_col;
            raw_col = raw_col.saturating_add(1);

            let Ok(raw_cell) = cell.raw_cell() else {
                continue;
            };
            let wide = raw_cell.wide().unwrap_or(CellWide::Narrow);
            if matches!(wide, CellWide::SpacerTail | CellWide::SpacerHead) {
                continue;
            }
            let cell_cols: u16 = if wide == CellWide::Wide { 2 } else { 1 };
            let content_tag = raw_cell.content_tag().unwrap_or(CellContentTag::Codepoint);

            let mut attrs = CellAttrs::default();
            if cell.has_styling().unwrap_or(false) {
                if let Ok(gs) = cell.style() {
                    attrs.flags = StyleFlags::from_parts(
                        gs.bold,
                        gs.italic,
                        gs.faint,
                        gs.blink,
                        gs.inverse,
                        gs.invisible,
                        gs.strikethrough,
                        gs.overline,
                        from_vt_underline(gs.underline),
                    );
                    attrs.underline_color = resolve_style_color(gs.underline_color, palette);
                    if let StyleColor::Palette(idx) = gs.fg_color
                        && idx.0 < 8
                    {
                        attrs.fg_ansi_base = Some(idx.0);
                    }
                }
                attrs.fg = cell.fg_color().ok().flatten().map(from_vt_rgb);
                attrs.bg = cell.bg_color().ok().flatten().map(from_vt_rgb);
            } else if matches!(
                content_tag,
                CellContentTag::BgColorPalette | CellContentTag::BgColorRgb
            ) {
                attrs.bg = cell.bg_color().ok().flatten().map(from_vt_rgb);
            }

            let eff_bg =
                if attrs.flags.inverse() { Some(attrs.fg.unwrap_or(default_fg)) } else { attrs.bg };
            if let Some(bg_rgb) = eff_bg {
                push_bg_span(&mut out.bgs, col, cell_cols, bg_rgb);
            }

            grapheme_scratch.clear();
            let mut is_blank_space = false;
            let mut cell_ascii_narrow = wide == CellWide::Narrow;
            let mut cell_has_ligature = false;

            if raw_cell.has_text().unwrap_or(false) {
                match content_tag {
                    CellContentTag::Codepoint => {
                        let cp = raw_cell.codepoint().unwrap_or(0);
                        if cp == 0 || cp == u32::from(' ') {
                            is_blank_space = true;
                        } else if let Some(ch) = char::from_u32(cp) {
                            grapheme_scratch.push(ch);
                            if !ch.is_ascii() {
                                cell_ascii_narrow = false;
                            } else if is_ligature_ascii(ch) {
                                cell_has_ligature = true;
                            }
                        } else {
                            is_blank_space = true;
                        }
                    }
                    CellContentTag::CodepointGrapheme => {
                        cell_ascii_narrow = false;
                        if cell.graphemes_utf8(grapheme_scratch).is_err()
                            || grapheme_scratch.is_empty()
                        {
                            is_blank_space = true;
                        }
                    }
                    CellContentTag::BgColorPalette | CellContentTag::BgColorRgb => {
                        is_blank_space = true;
                    }
                }
            } else {
                is_blank_space = true;
            }

            let has_decor = attrs.flags.has_decoration();

            if is_blank_space && !has_decor {
                if pending_spaces == 0 {
                    pending_start_col = col;
                    pending_attrs = attrs;
                    pending_spaces = cell_cols;
                } else if pending_attrs == attrs
                    && pending_start_col.saturating_add(pending_spaces) == col
                {
                    pending_spaces = pending_spaces.saturating_add(cell_cols);
                } else {
                    pending_spaces = 0;
                }
                continue;
            }

            if is_blank_space && has_decor {
                grapheme_scratch.push(' ');
            }

            if pending_spaces > 0 {
                let can_bridge = pending_spaces <= 4
                    && pending_attrs == attrs
                    && cell_ascii_narrow
                    && out.runs.last().is_some_and(|last| {
                        last.attrs == attrs
                            && last.ascii_narrow
                            && last.col.saturating_add(last.cols) == pending_start_col
                            && pending_start_col.saturating_add(pending_spaces) == col
                    });
                if can_bridge && let Some(last) = out.runs.last_mut() {
                    for _ in 0..pending_spaces {
                        out.text.push(' ');
                    }
                    last.text_len += u32::from(pending_spaces);
                    last.cols = last.cols.saturating_add(pending_spaces);
                }
                pending_spaces = 0;
            }

            let can_merge = out.runs.last().is_some_and(|last| {
                last.attrs == attrs && last.col.saturating_add(last.cols) == col
            });
            if can_merge && let Some(last) = out.runs.last_mut() {
                out.text.push_str(grapheme_scratch);
                last.text_len += grapheme_scratch.len() as u32;
                last.cols = last.cols.saturating_add(cell_cols);
                last.ascii_narrow &= cell_ascii_narrow;
                last.has_ligature_chars |= cell_has_ligature;
            } else {
                let text_start = out.text.len() as u32;
                out.text.push_str(grapheme_scratch);
                out.runs.push(CellRun {
                    col,
                    cols: cell_cols,
                    text_start,
                    text_len: grapheme_scratch.len() as u32,
                    attrs,
                    ascii_narrow: cell_ascii_narrow,
                    has_ligature_chars: cell_has_ligature,
                });
            }
        }
    }
}

#[inline]
fn is_ligature_ascii(c: char) -> bool {
    matches!(
        c,
        '!' | '#'
            | '$'
            | '%'
            | '&'
            | '*'
            | '+'
            | '-'
            | '.'
            | '/'
            | ':'
            | ';'
            | '<'
            | '='
            | '>'
            | '?'
            | '@'
            | '\\'
            | '^'
            | '|'
            | '~'
    )
}

fn push_bg_span(bgs: &mut Vec<BgSpan>, col: u16, cols: u16, color: Rgb) {
    if let Some(last) = bgs.last_mut()
        && last.col.saturating_add(last.cols) == col
        && last.color == color
    {
        last.cols = last.cols.saturating_add(cols);
        return;
    }
    bgs.push(BgSpan { col, cols, color });
}

fn extract_cursor(snapshot: &render::Snapshot<'_>, term: &Terminal) -> ViewportCursor {
    match snapshot.cursor().ok() {
        Some(c) => match c.viewport {
            Some(vp) => ViewportCursor {
                col: vp.x,
                row: vp.y,
                visible: c.visible,
                in_viewport: true,
                blinking: c.blinking,
                password_input: c.password_input,
                style: from_vt_cursor_style(c.visual_style),
                at_wide_tail: vp.at_wide_tail,
            },
            None => ViewportCursor {
                col: term.cursor_x().unwrap_or(0),
                row: term.cursor_y().unwrap_or(0),
                visible: c.visible,
                in_viewport: false,
                blinking: c.blinking,
                password_input: c.password_input,
                style: from_vt_cursor_style(c.visual_style),
                at_wide_tail: false,
            },
        },
        None => ViewportCursor::default(),
    }
}

fn install_render_hold_cb(term: &mut Terminal, hold: Rc<RefCell<HoldCapture>>) {
    term.set_render_hold(Some(Box::new(move |t, held| {
        let mut guard = hold.borrow_mut();
        if !held {
            guard.held = false;
            guard.clear_capture();
            return;
        }
        if guard.held {
            return;
        }
        guard.held = true;

        let HoldCapture {
            render_state,
            row_iter,
            cell_iter,
            captured_rows,
            captured_cursor,
            captured_fg,
            captured_bg,
            captured_cursor_color,
            captured_palette,
            captured_cols,
            captured_rows_count,
            has_uncommitted_pre_hold,
            theme,
            ..
        } = &mut *guard;

        let rs = match render_state.as_mut() {
            Some(rs) => rs,
            None => match RenderState::new() {
                Ok(rs) => render_state.insert(rs),
                Err(_) => return,
            },
        };
        let r_iter = match row_iter.as_mut() {
            Some(ri) => ri,
            None => match RowIterator::new() {
                Ok(ri) => row_iter.insert(ri),
                Err(_) => return,
            },
        };
        let c_iter = match cell_iter.as_mut() {
            Some(ci) => ci,
            None => match CellIterator::new() {
                Ok(ci) => cell_iter.insert(ci),
                Err(_) => return,
            },
        };

        let Ok(snapshot) = rs.update(t) else {
            return;
        };
        let cols = snapshot.cols().unwrap_or_else(|_| t.cols().unwrap_or(80));
        let rows = snapshot.rows().unwrap_or_else(|_| t.rows().unwrap_or(24));
        let colors = snapshot.colors().ok();
        let default_fg =
            colors.as_ref().map(|c| from_vt_rgb(c.foreground)).unwrap_or(theme.foreground);
        let default_bg =
            colors.as_ref().map(|c| from_vt_rgb(c.background)).unwrap_or(theme.background);
        let cursor_color =
            colors.as_ref().and_then(|c| c.cursor.map(from_vt_rgb)).unwrap_or(theme.cursor);
        let palette: [Rgb; 256] =
            colors.as_ref().map(|c| c.palette.map(from_vt_rgb)).unwrap_or(theme.palette);

        let target_rows = usize::from(rows);
        if captured_rows.len() < target_rows {
            captured_rows.resize_with(target_rows, CachedRow::default);
        }
        let mut grapheme_scratch = String::new();
        let mut idx = 0usize;
        if let Ok(mut iter) = r_iter.update(&snapshot) {
            while let Some(row) = iter.next() {
                if idx >= captured_rows.len() {
                    captured_rows.push(CachedRow::default());
                }
                let row_id = row.id().map(|id| id.0).unwrap_or([0, 0]);
                let row_sel = row.selection().ok().flatten().map(|s| (s.start_x, s.end_x));
                extract_row_into(
                    row,
                    c_iter,
                    row_id,
                    row_sel,
                    default_fg,
                    &palette,
                    &mut captured_rows[idx],
                    &mut grapheme_scratch,
                );
                idx += 1;
            }
        }
        while idx < target_rows {
            captured_rows[idx].clear_for_reuse();
            idx += 1;
        }
        captured_rows.truncate(target_rows);

        *captured_cols = cols;
        *captured_rows_count = rows;
        *captured_fg = default_fg;
        *captured_bg = default_bg;
        *captured_cursor_color = cursor_color;
        *captured_palette = palette;
        *captured_cursor = extract_cursor(&snapshot, t);
        *has_uncommitted_pre_hold = true;
        let _ = snapshot.clean();
    })));
}

fn apply_theme_to_terminal(term: &mut Terminal, theme: &TerminalTheme) {
    let _ = term.set_default_fg_color(Some(to_vt_rgb(theme.foreground)));
    let _ = term.set_default_bg_color(Some(to_vt_rgb(theme.background)));
    let _ = term.set_default_cursor_color(Some(to_vt_rgb(theme.cursor)));
    let palette = Palette(theme.palette.map(to_vt_rgb));
    let _ = term.set_default_color_palette(Some(palette));
    term.set_color_scheme(Some(if theme.background.is_dark() {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    }));
}

#[inline]
fn to_vt_rgb(c: Rgb) -> RgbColor {
    RgbColor { r: c.0, g: c.1, b: c.2 }
}

#[inline]
fn from_vt_rgb(c: RgbColor) -> Rgb {
    Rgb(c.r, c.g, c.b)
}

fn resolve_style_color(color: StyleColor, palette: &[Rgb; 256]) -> Option<Rgb> {
    match color {
        StyleColor::None => None,
        StyleColor::Palette(idx) => Some(palette[usize::from(idx.0)]),
        StyleColor::Rgb(rgb) => Some(from_vt_rgb(rgb)),
    }
}

fn to_vt_cursor_style(style: CursorStyle) -> VtCursorStyle {
    match style {
        CursorStyle::Block => VtCursorStyle::Block,
        CursorStyle::Bar => VtCursorStyle::Bar,
        CursorStyle::Underline => VtCursorStyle::Underline,
        CursorStyle::Hollow => VtCursorStyle::BlockHollow,
    }
}

fn from_vt_cursor_style(style: CursorVisualStyle) -> CursorStyle {
    match style {
        CursorVisualStyle::Block => CursorStyle::Block,
        CursorVisualStyle::Bar => CursorStyle::Bar,
        CursorVisualStyle::Underline => CursorStyle::Underline,
        CursorVisualStyle::BlockHollow => CursorStyle::Hollow,
        _ => CursorStyle::Block,
    }
}

fn from_vt_underline(u: Underline) -> UnderlineKind {
    match u {
        Underline::None => UnderlineKind::None,
        Underline::Single => UnderlineKind::Single,
        Underline::Double => UnderlineKind::Double,
        Underline::Curly => UnderlineKind::Curly,
        Underline::Dotted => UnderlineKind::Dotted,
        Underline::Dashed => UnderlineKind::Dashed,
        _ => UnderlineKind::Single,
    }
}

fn from_vt_semantic_prompt(sp: RowSemanticPrompt) -> SemanticPromptKind {
    match sp {
        RowSemanticPrompt::None => SemanticPromptKind::None,
        RowSemanticPrompt::Prompt => SemanticPromptKind::Prompt,
        RowSemanticPrompt::Continuation => SemanticPromptKind::Continuation,
    }
}

fn from_vt_progress_state(state: VtProgressState) -> ProgressState {
    match state {
        VtProgressState::Remove => ProgressState::Remove,
        VtProgressState::Set => ProgressState::Set,
        VtProgressState::Error => ProgressState::Error,
        VtProgressState::Indeterminate => ProgressState::Indeterminate,
        VtProgressState::Pause => ProgressState::Pause,
    }
}

fn to_vt_format(format: FormatKind) -> fmt::Format {
    match format {
        FormatKind::Plain => fmt::Format::Plain,
        FormatKind::Vt => fmt::Format::Vt,
        FormatKind::Html => fmt::Format::Html,
    }
}

fn from_vt_compression_result(res: VtCompressionResult) -> CompressionResult {
    match res {
        VtCompressionResult::Unsupported => CompressionResult::Unsupported,
        VtCompressionResult::Pending => CompressionResult::Pending,
        VtCompressionResult::Complete => CompressionResult::Complete,
    }
}

fn to_vt_option_as_alt(mode: OptionAsAlt) -> key::OptionAsAlt {
    match mode {
        OptionAsAlt::False => key::OptionAsAlt::False,
        OptionAsAlt::True => key::OptionAsAlt::True,
        OptionAsAlt::Left => key::OptionAsAlt::Left,
        OptionAsAlt::Right => key::OptionAsAlt::Right,
    }
}

impl Drop for GhosttyEngine {
    fn drop(&mut self) {
        self.gesture.reset(&self.term);
    }
}

fn to_vt_mouse_button(button: MouseButton) -> mouse::Button {
    match button {
        MouseButton::Left => mouse::Button::Left,
        MouseButton::Middle => mouse::Button::Middle,
        MouseButton::Right => mouse::Button::Right,
        MouseButton::WheelUp => mouse::Button::Four,
        MouseButton::WheelDown => mouse::Button::Five,
        MouseButton::WheelLeft => mouse::Button::Six,
        MouseButton::WheelRight => mouse::Button::Seven,
    }
}

fn to_vt_gesture_geometry(g: GestureGeometry) -> VtGestureGeometry {
    VtGestureGeometry {
        columns: g.columns.max(1),
        cell_width: g.cell_width.max(1),
        padding_left: g.padding_left,
        screen_height: g.screen_height.max(1),
    }
}

fn from_vt_autoscroll(a: VtAutoscroll) -> AutoscrollDirection {
    match a {
        VtAutoscroll::Up => AutoscrollDirection::Up,
        VtAutoscroll::Down => AutoscrollDirection::Down,
        _ => AutoscrollDirection::None,
    }
}

fn to_vt_device_attributes(cfg: &DeviceAttributesConfig) -> DeviceAttributes {
    let mut features = [DeviceAttributeFeature(0); 64];
    let count = cfg.primary_features.len().min(64);
    for (slot, &code) in features.iter_mut().take(count).zip(cfg.primary_features.iter()) {
        *slot = DeviceAttributeFeature(code);
    }
    DeviceAttributes {
        primary: PrimaryDeviceAttributes::new(
            ConformanceLevel(cfg.primary_conformance),
            &features[..count],
        ),
        secondary: SecondaryDeviceAttributes {
            device_type: DeviceType(cfg.secondary_device_type),
            firmware_version: cfg.secondary_firmware_version,
            rom_cartridge: cfg.secondary_rom_cartridge,
        },
        tertiary: TertiaryDeviceAttributes { unit_id: cfg.tertiary_unit_id },
    }
}

#[cfg(feature = "kitty-graphics")]
fn from_vt_image_layer(layer: ImageLayer) -> ImageLayerKind {
    match layer {
        ImageLayer::BelowBackground => ImageLayerKind::BelowBackground,
        ImageLayer::BelowText => ImageLayerKind::BelowText,
        ImageLayer::AboveText => ImageLayerKind::AboveText,
    }
}

#[cfg(feature = "kitty-graphics")]
fn ensure_kitty_png_decoder() {
    use std::cell::Cell;
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    INSTALLED.with(|flag| {
        if !flag.get() {
            let _ = set_png_decoder(Some(Box::new(RustPngDecoder::new())));
            flag.set(true);
        }
    });
}

#[cfg(feature = "kitty-graphics")]
fn decode_kitty_image_rgba(
    id: u32,
    generation: u64,
    width: u32,
    height: u32,
    format: VtImageFormat,
    raw: &[u8],
) -> Option<ImageTexture> {
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    if pixel_count == 0 {
        return None;
    }
    let expected_rgba = pixel_count.checked_mul(4)?;
    let rgba_vec: Vec<u8> = match format {
        VtImageFormat::Rgba | VtImageFormat::Png => {
            if raw.len() < expected_rgba {
                return None;
            }
            raw[..expected_rgba].to_vec()
        }
        VtImageFormat::Rgb => {
            let expected_rgb = pixel_count.checked_mul(3)?;
            if raw.len() < expected_rgb {
                return None;
            }
            let mut out = Vec::with_capacity(expected_rgba);
            let (chunks, _) = raw[..expected_rgb].as_chunks::<3>();
            for &[r, g, b] in chunks {
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        VtImageFormat::GrayAlpha => {
            let expected_ga = pixel_count.checked_mul(2)?;
            if raw.len() < expected_ga {
                return None;
            }
            let mut out = Vec::with_capacity(expected_rgba);
            let (chunks, _) = raw[..expected_ga].as_chunks::<2>();
            for &[y, a] in chunks {
                out.extend_from_slice(&[y, y, y, a]);
            }
            out
        }
        VtImageFormat::Gray => {
            if raw.len() < pixel_count {
                return None;
            }
            let mut out = Vec::with_capacity(expected_rgba);
            for &y in &raw[..pixel_count] {
                out.extend_from_slice(&[y, y, y, 255]);
            }
            out
        }
        _ => return None,
    };
    Some(ImageTexture { id, generation, width, height, rgba: Arc::from(rgba_vec) })
}

fn resolve_prompt_jump(
    prompt_rows: &[usize],
    sb: ScrollbarInfo,
    last_prompt_row: Option<usize>,
    prev: bool,
) -> Option<usize> {
    if prompt_rows.is_empty() {
        return None;
    }
    let anchor = if let Some(r) = last_prompt_row {
        r
    } else if sb.at_bottom() {
        prompt_rows
            .last()
            .copied()
            .filter(|&p| p >= sb.offset as usize)
            .unwrap_or(sb.offset as usize)
    } else {
        sb.offset as usize
    };
    if prev {
        prompt_rows.iter().copied().rev().find(|&p| p < anchor)
    } else {
        prompt_rows.iter().copied().find(|&p| p > anchor)
    }
}

fn detect_auto_link_in_line(line: &str, row: u16, target_col: u16) -> Option<DetectedLink> {
    if line.is_empty() {
        return None;
    }
    let mut entries: Vec<(usize, char, u16, u16)> = Vec::with_capacity(line.len());
    let mut col: u16 = 0;
    for (byte_idx, ch) in line.char_indices() {
        let w = ch.width().unwrap_or(1).max(1) as u16;
        entries.push((byte_idx, ch, col, w));
        col = col.saturating_add(w);
    }

    let target_idx = entries
        .iter()
        .position(|&(_, _, c, w)| target_col >= c && target_col < c.saturating_add(w))?;

    let is_break = |ch: char| {
        ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '`' | '\u{0000}'..='\u{001f}')
    };
    if is_break(entries[target_idx].1) {
        return None;
    }
    let mut start_i = target_idx;
    while start_i > 0 && !is_break(entries[start_i - 1].1) {
        start_i -= 1;
    }
    let mut end_i = target_idx;
    while end_i + 1 < entries.len() && !is_break(entries[end_i + 1].1) {
        end_i += 1;
    }
    while start_i < end_i && matches!(entries[start_i].1, '(' | '[' | '{' | '\'') {
        start_i += 1;
    }

    let start_byte = entries[start_i].0;
    let end_byte = entries[end_i].0 + entries[end_i].1.len_utf8();
    let raw_token = &line[start_byte..end_byte];

    for scheme in ["https://", "http://", "file://", "mailto:"] {
        if let Some(rel) = raw_token.find(scheme) {
            let abs_start_byte = start_byte + rel;
            let Some(url_start_i) = entries.iter().position(|e| e.0 == abs_start_byte) else {
                continue;
            };
            let mut url_end_i = end_i;
            while url_end_i > url_start_i {
                let ch = entries[url_end_i].1;
                let trim = match ch {
                    '.' | ',' | ';' | ':' | '!' | '?' | '\'' => true,
                    ')' => unmatched_closer(
                        &line[entries[url_start_i].0..entries[url_end_i].0 + 1],
                        b'(',
                        b')',
                    ),
                    ']' => unmatched_closer(
                        &line[entries[url_start_i].0..entries[url_end_i].0 + 1],
                        b'[',
                        b']',
                    ),
                    '}' => unmatched_closer(
                        &line[entries[url_start_i].0..entries[url_end_i].0 + 1],
                        b'{',
                        b'}',
                    ),
                    _ => false,
                };
                if trim {
                    url_end_i -= 1;
                } else {
                    break;
                }
            }
            let s_col = entries[url_start_i].2;
            let e_col = entries[url_end_i].2.saturating_add(entries[url_end_i].3).saturating_sub(1);
            if target_col >= s_col && target_col <= e_col {
                let url_str = &line[entries[url_start_i].0
                    ..entries[url_end_i].0 + entries[url_end_i].1.len_utf8()];
                if url_str.len() > scheme.len() {
                    return Some(DetectedLink {
                        url: url_str.to_owned(),
                        row,
                        start_col: s_col,
                        end_col: e_col,
                        kind: DetectedLinkKind::Url,
                    });
                }
            }
        }
    }

    let mut fp_end_i = end_i;
    while fp_end_i > start_i
        && matches!(entries[fp_end_i].1, ')' | ']' | '}' | ',' | ';' | ':' | '!' | '?' | '\'' | '.')
    {
        fp_end_i -= 1;
    }
    let fp_s_col = entries[start_i].2;
    let fp_e_col = entries[fp_end_i].2.saturating_add(entries[fp_end_i].3).saturating_sub(1);
    if target_col >= fp_s_col && target_col <= fp_e_col {
        let cand = &line[entries[start_i].0..entries[fp_end_i].0 + entries[fp_end_i].1.len_utf8()];
        if is_file_path_with_line(cand) {
            return Some(DetectedLink {
                url: cand.to_owned(),
                row,
                start_col: fp_s_col,
                end_col: fp_e_col,
                kind: DetectedLinkKind::FilePath,
            });
        }
    }
    None
}

fn unmatched_closer(slice: &str, open: u8, close: u8) -> bool {
    let opens = slice.bytes().filter(|&b| b == open).count();
    let closes = slice.bytes().filter(|&b| b == close).count();
    closes > opens
}

fn is_file_path_with_line(token: &str) -> bool {
    let Some((prefix, last)) = token.rsplit_once(':') else {
        return false;
    };
    if last.is_empty() || !last.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let path_part = match prefix.rsplit_once(':') {
        Some((p2, maybe_line))
            if !maybe_line.is_empty() && maybe_line.bytes().all(|b| b.is_ascii_digit()) =>
        {
            p2
        }
        _ => prefix,
    };
    if path_part.len() < 3 || path_part.contains("://") {
        return false;
    }
    if !path_part
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'~' | b'+'))
    {
        return false;
    }
    let file_name = path_part.rsplit('/').next().unwrap_or(path_part);
    match file_name.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && !ext.is_empty()
                && ext.len() <= 10
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        None => false,
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3f) as usize] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_pool_reuses_scrolled_rows_and_never_serves_stale_mutations() {
        let config = TerminalConfig::new().initial_size(40, 10);
        let mut eng = GhosttyEngine::new(&config, TerminalTheme::default());
        let mut ev = Vec::new();
        for i in 0..10 {
            eng.feed(format!("row-{i:02}\r\n").as_bytes(), &mut ev);
        }
        assert!(eng.sync_viewport());

        // 1. 1-line scroll: untouched shifted rows must be reused in place via RowId.
        eng.feed(b"scroll-1\r\n", &mut ev);
        assert!(eng.sync_viewport());
        let mem = eng.memory_usage();
        assert!(
            mem.last_sync_reused_rows >= 8,
            "expected >= 8/10 reused rows on 1-line scroll, got {}",
            mem.last_sync_reused_rows
        );
        assert!(eng.viewport().row(8).is_some_and(|r| r.text.contains("scroll-1")));

        // 2. Mutate an existing row in place AND scroll in the same batch: mutated row must NOT
        // be served stale from cache.
        eng.feed(b"\x1b[3;1HMUTATED\x1b[10;1H\r\nscroll-2\r\n", &mut ev);
        assert!(eng.sync_viewport());
        assert!(
            eng.viewport().row(0).is_some_and(|r| r.text.contains("MUTATED")),
            "mutated+scrolled row must reflect updated text"
        );
        assert!(
            eng.viewport().row(8).is_some_and(|r| r.text.contains("scroll-2")),
            "newly scrolled row must reflect updated text"
        );

        // 3. Clear screen (`\x1b[2J`) must clear cached viewport rows cleanly.
        eng.feed(b"\x1b[2J", &mut ev);
        assert!(eng.sync_viewport());
        for y in 0..10 {
            assert!(
                eng.viewport().row(y).is_some_and(|r| r.text.is_empty()),
                "row {y} should be blank after ED 2"
            );
        }
    }
}
