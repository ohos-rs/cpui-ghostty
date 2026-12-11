//! Direct zero-allocation CPU renderer onto [`cpui::Frame`].
//!
//! Draws terminal grids directly through [`cpui::Frame`] primitives (`cell_char`,
//! `cell_text`, `cell_sequence`, `cell_ligatures`, `rect_clipped`, `stroke`, `pixels_scaled`),
//! sharing CPUI's glyph cache and parallel band compositor with zero GPU overhead:
//! - Merged non-default background fills and layered selection/search highlights.
//! - Fast ASCII narrow run path with optional programming font ligatures.
//! - Winc-grade pixel-exact geometric rendering for Unicode Block Elements (`U+2580..=259F`) and
//!   Powerline separators (`U+E0B0..=E0BF`) with stack-allocated buffers (zero heap allocations).
//! - All 5 underline styles (single, double, dotted, dashed, curly) with stack-chunked waves.
//! - WCAG 2.1 minimum contrast adjustment that skips graphic shapes and dimmed/concealed text.
//! - Block/Bar/Underline/Hollow cursors with inverted-ink cell redraw and wide-character span.
//! - Inline IME preedit rendering with active segment highlight and caret.
//! - Optional Kitty Graphics Protocol inline images across all 3 z-layers.

use std::ops::Range;

use cpui::{Color, Font, FontKind, Frame, Metrics, Rect, Stroke};
use unicode_width::UnicodeWidthChar;

use crate::config::{CursorStyle, TerminalConfig};
#[cfg(feature = "kitty-graphics")]
use crate::engine::ImageLayerKind;
use crate::engine::{
    CachedRow, CellAttrs, CellRun, DetectedLink, GhosttyEngine, UnderlineKind, ViewportBuffer,
};
use crate::theme::{Rgb, TerminalTheme, ensure_contrast};

/// Width of the overlay scrollbar thumb in logical pixels.
pub const SCROLLBAR_WIDTH: f32 = 6.0;
/// Margin from the right edge of the terminal card to the scrollbar thumb.
pub const SCROLLBAR_MARGIN: f32 = 3.0;
/// Minimum scrollbar thumb height in logical pixels.
pub const SCROLLBAR_MIN_THUMB: f32 = 24.0;
/// Half-wavelength of curly underlines in logical pixels.
const CURLY_STEP: f32 = 3.0;

/// Cached cell geometry derived from [`cpui::Frame::metrics`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellMetrics {
    /// Width of one monospaced cell in logical pixels.
    pub cell_width: f32,
    /// Height of one terminal row in logical pixels.
    pub line_height: f32,
    /// Font ascent in logical pixels.
    pub ascent: f32,
    /// Font descent in logical pixels.
    pub descent: f32,
    /// Font x-height in logical pixels.
    pub x_height: f32,
    /// Display scale factor (physical pixels per logical pixel).
    pub scale: f32,
    /// Whether these metrics were measured from an actual [`Frame`].
    pub measured: bool,
}

impl CellMetrics {
    /// Returns a reasonable initial estimate before the first [`Frame`] is painted.
    pub fn estimate(config: &TerminalConfig) -> Self {
        let size = config.font_size;
        let ascent = (size * 0.92).ceil();
        let descent = (size * 0.28).ceil();
        let line_height = ((ascent + descent) * config.line_height).ceil().max(1.0);
        Self {
            cell_width: (size * 0.6).max(1.0),
            line_height,
            ascent,
            descent,
            x_height: size * 0.52,
            scale: 1.0,
            measured: false,
        }
    }

    /// Computes exact cell metrics from CPUI font [`Metrics`], display `scale`, and `config`.
    pub fn from_cpui_metrics(m: Metrics, scale: f32, config: &TerminalConfig) -> Self {
        let cell_width = m.cell.max(1.0);
        let base_h = (m.ascent + m.descent).max(config.font_size);
        let line_height = (base_h * config.line_height).ceil().max(1.0);
        Self {
            cell_width,
            line_height,
            ascent: m.ascent,
            descent: m.descent,
            x_height: m.x_height.max(config.font_size * 0.45),
            scale: scale.max(1.0),
            measured: true,
        }
    }

    /// Computes exact cell metrics from `frame` and `config`.
    pub fn measure(frame: &Frame<'_>, config: &TerminalConfig) -> Self {
        let font = Font::new(config.font_kind, config.font_size);
        Self::from_cpui_metrics(frame.metrics(font), frame.scale(), config)
    }

    /// Computes the `(cols, rows)` cell grid that fits inside `rect` with uniform `padding`.
    pub fn grid_size(self, rect: Rect, padding: f32) -> (u16, u16) {
        self.grid_size_xy(rect, padding, padding)
    }

    /// Computes the `(cols, rows)` cell grid that fits inside `rect` with independent horizontal
    /// and vertical padding `(pad_x, pad_y)`.
    pub fn grid_size_xy(self, rect: Rect, pad_x: f32, pad_y: f32) -> (u16, u16) {
        let inner_w = (rect.w - 2.0 * pad_x).max(0.0);
        let inner_h = (rect.h - 2.0 * pad_y).max(0.0);
        let cols = (inner_w / self.cell_width).floor().clamp(1.0, 2000.0) as u16;
        let rows = (inner_h / self.line_height).floor().clamp(1.0, 1000.0) as u16;
        (cols, rows)
    }

    /// Converts a window-space logical pointer `(px, py)` into a clamped 0-based `(col, row)`.
    pub fn cell_at(
        self,
        rect: Rect,
        padding: f32,
        cols: u16,
        rows: u16,
        pos: (f32, f32),
    ) -> (u16, u16) {
        self.cell_at_xy(rect, padding, padding, cols, rows, pos)
    }

    /// Converts a window-space logical pointer `(px, py)` into a clamped 0-based `(col, row)`
    /// using independent horizontal and vertical padding `(pad_x, pad_y)`.
    pub fn cell_at_xy(
        self,
        rect: Rect,
        pad_x: f32,
        pad_y: f32,
        cols: u16,
        rows: u16,
        (px, py): (f32, f32),
    ) -> (u16, u16) {
        let gx = (px - (rect.x + pad_x)).max(0.0);
        let gy = (py - (rect.y + pad_y)).max(0.0);
        let col = (gx / self.cell_width).floor() as u16;
        let row = (gy / self.line_height).floor() as u16;
        (col.min(cols.saturating_sub(1)), row.min(rows.saturating_sub(1)))
    }

    /// Returns the baseline y coordinate within a row starting at `row_y`.
    #[inline]
    pub fn baseline(self, row_y: f32) -> f32 {
        let top = (self.line_height - self.ascent - self.descent) * 0.5;
        ((row_y + top + self.ascent) * self.scale).round() / self.scale
    }

    /// Computes the overlay scrollbar thumb rectangle if scrollback history is present.
    pub fn scrollbar_thumb(rect: Rect, total: u64, offset: u64, len: u64) -> Option<Rect> {
        if total <= len || len == 0 || rect.h <= SCROLLBAR_MARGIN * 2.0 {
            return None;
        }
        let track_y = rect.y + SCROLLBAR_MARGIN;
        let track_h = (rect.h - SCROLLBAR_MARGIN * 2.0).max(1.0);
        let ratio = (len as f32 / total as f32).clamp(0.0, 1.0);
        let thumb_h = (track_h * ratio).max(SCROLLBAR_MIN_THUMB.min(track_h));
        let max_offset = total.saturating_sub(len).max(1) as f32;
        let frac = (offset as f32 / max_offset).clamp(0.0, 1.0);
        let thumb_y = track_y + frac * (track_h - thumb_h);
        let thumb_x = rect.right() - SCROLLBAR_MARGIN - SCROLLBAR_WIDTH;
        Some(Rect::new(thumb_x, thumb_y, SCROLLBAR_WIDTH, thumb_h))
    }
}

/// Ephemeral per-frame UI overlay state borrowed during painting (zero allocations).
#[derive(Clone, Copy, Debug)]
pub struct PaintOverlay<'a> {
    /// Whether the terminal currently holds keyboard focus.
    pub focused: bool,
    /// Whether a blinking cursor is currently in its visible phase.
    pub cursor_blink_on: bool,
    /// Resolved terminal color theme.
    pub theme: &'a TerminalTheme,
    /// Currently hovered link (highlighted with an accent underline).
    pub hovered_link: Option<&'a DetectedLink>,
    /// Active IME preedit composition string (empty if not composing).
    pub preedit: &'a str,
    /// Active conversion segment byte range inside `preedit`.
    pub preedit_cursor: Option<(usize, usize)>,
    /// Whether the scrollbar thumb is hovered.
    pub scrollbar_hovered: bool,
    /// Whether the scrollbar thumb is being dragged.
    pub scrollbar_dragging: bool,
    /// Visual bell flash intensity in `0.0..=1.0` (`0.0` when inactive).
    pub visual_bell_alpha: f32,
    /// Whether files are currently being dragged over the terminal widget.
    pub file_hover: bool,
}

/// Inline direct-mapped cache entry remembering whether a short ASCII symbol run (e.g. `->`, `=>`)
/// actually substitutes a ligature in the active font. Eliminates repeated `cell_ligatures` probes
/// (and their internal allocations in `cpui-render`) for non-ligated operators and fonts.
#[derive(Clone, Copy, Debug, Default)]
struct LigatureCacheEntry {
    kind: Option<FontKind>,
    italic: bool,
    len: u8,
    bytes: [u8; 8],
    supported: bool,
}

const LIGATURE_CACHE_SLOTS: usize = 64;

/// Reusable scratch buffer kept across frames so [`paint_terminal`] allocates nothing in steady
/// state.
#[derive(Debug)]
pub struct PaintScratch {
    #[cfg(feature = "kitty-graphics")]
    crop_rgba: Vec<u8>,
    ligature_cache: [LigatureCacheEntry; LIGATURE_CACHE_SLOTS],
}

impl Default for PaintScratch {
    fn default() -> Self {
        Self {
            #[cfg(feature = "kitty-graphics")]
            crop_rgba: Vec::new(),
            ligature_cache: [LigatureCacheEntry::default(); LIGATURE_CACHE_SLOTS],
        }
    }
}

impl PaintScratch {
    /// Releases scratch capacity and resets the inline ligature probe cache.
    pub fn shrink_to_fit(&mut self) {
        #[cfg(feature = "kitty-graphics")]
        {
            self.crop_rgba.clear();
            self.crop_rgba.shrink_to_fit();
        }
        self.ligature_cache = [LigatureCacheEntry::default(); LIGATURE_CACHE_SLOTS];
    }

    /// Current heap capacity of paint scratch buffers in bytes.
    pub fn heap_bytes(&self) -> usize {
        #[cfg(feature = "kitty-graphics")]
        {
            self.crop_rgba.capacity()
        }
        #[cfg(not(feature = "kitty-graphics"))]
        {
            0
        }
    }

    #[inline]
    fn ligature_slot(kind: FontKind, italic: bool, run: &[u8]) -> usize {
        let mut h: u32 = 0x811c_9dc5 ^ if italic { 1 } else { 0 };
        let kind_tag: u32 = match kind {
            FontKind::Ui => 1,
            FontKind::Mono => 2,
            FontKind::Math => 3,
            _ => 4,
        };
        h ^= kind_tag;
        h = h.wrapping_mul(0x0100_0193);
        for &b in run {
            h ^= u32::from(b);
            h = h.wrapping_mul(0x0100_0193);
        }
        (h as usize) & (LIGATURE_CACHE_SLOTS - 1)
    }

    #[inline]
    fn known_unsupported_ligature(&self, font: Font, run: &[u8]) -> bool {
        if run.len() < 2 || run.len() > 8 {
            return true;
        }
        let e = self.ligature_cache[Self::ligature_slot(font.kind, font.italic, run)];
        e.kind == Some(font.kind)
            && e.italic == font.italic
            && usize::from(e.len) == run.len()
            && &e.bytes[..run.len()] == run
            && !e.supported
    }

    #[inline]
    fn record_ligature_probe(&mut self, font: Font, run: &[u8], supported: bool) {
        if run.len() < 2 || run.len() > 8 {
            return;
        }
        let slot = Self::ligature_slot(font.kind, font.italic, run);
        let mut buf = [0u8; 8];
        buf[..run.len()].copy_from_slice(run);
        self.ligature_cache[slot] = LigatureCacheEntry {
            kind: Some(font.kind),
            italic: font.italic,
            len: run.len() as u8,
            bytes: buf,
            supported,
        };
    }
}

/// Paints the current viewport of `engine` directly onto `frame` within `rect`.
///
/// Returns the measured [`CellMetrics`] used for this frame.
pub fn paint_terminal(
    engine: &GhosttyEngine,
    config: &TerminalConfig,
    frame: &mut Frame<'_>,
    rect: Rect,
    overlay: &PaintOverlay<'_>,
    scratch: &mut PaintScratch,
) -> CellMetrics {
    let metrics = CellMetrics::measure(frame, config);
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return metrics;
    }

    let vp = engine.viewport();
    let (default_fg_rgb, default_bg_rgb) =
        if vp.reverse_video { (vp.bg, vp.fg) } else { (vp.fg, vp.bg) };
    let default_fg = default_fg_rgb.to_color();
    let default_bg = default_bg_rgb.to_color();
    let bg_opacity = config.background_opacity.clamp(0.0, 1.0);
    let cursor_base = if vp.reverse_video { default_fg } else { vp.cursor_color.to_color() };
    let cursor_color = cursor_base.alpha(config.cursor_opacity.clamp(0.0, 1.0));

    // 1. Background surface fill covering the entire custom widget rect.
    if bg_opacity >= 0.999 {
        frame.rect(rect, default_bg);
    } else if bg_opacity > 0.001 {
        frame.rect(rect, default_bg.alpha(bg_opacity));
    }

    let (pad_x, pad_y) = config.effective_padding();
    let grid = Rect::new(
        rect.x + pad_x,
        rect.y + pad_y,
        (rect.w - 2.0 * pad_x).max(0.0),
        (rect.h - 2.0 * pad_y).max(0.0),
    );
    if grid.w <= 0.0 || grid.h <= 0.0 {
        return metrics;
    }

    let cell_w = metrics.cell_width;
    let lh = metrics.line_height;
    let row_count = vp.row_count();

    // 2. Kitty Graphics: BelowBackground layer.
    #[cfg(feature = "kitty-graphics")]
    draw_kitty_layer(engine, vp, ImageLayerKind::BelowBackground, frame, grid, metrics, scratch);

    // 3. Per-row merged backgrounds, selection fills, and search highlights.
    let sel_color = if overlay.focused {
        overlay.theme.selection_bg.to_color()
    } else {
        overlay.theme.selection_bg.to_color_alpha(0.55)
    };
    let search_match_color = overlay.theme.search_match_bg.to_color_alpha(0.72);
    let search_active_color = overlay.theme.search_active_bg.to_color_alpha(0.92);

    for row_idx in 0..row_count {
        let row_y = grid.y + row_idx as f32 * lh;
        if row_y >= grid.bottom() {
            break;
        }
        let Some(row) = vp.row(row_idx) else {
            continue;
        };

        for bg in &row.bgs {
            let span = Rect::new(
                grid.x + f32::from(bg.col) * cell_w,
                row_y,
                f32::from(bg.cols) * cell_w,
                lh,
            );
            frame.rect_clipped(span, 0.0, bg.color.to_color(), grid);
        }

        if let Some((start_col, end_col)) = row.selection {
            let count = end_col.saturating_sub(start_col).saturating_add(1);
            let span = Rect::new(
                grid.x + f32::from(start_col) * cell_w,
                row_y,
                f32::from(count) * cell_w,
                lh,
            );
            frame.rect_clipped(span, 0.0, sel_color, grid);
        }
    }

    for hl in &vp.search_highlights {
        let row_y = grid.y + f32::from(hl.row) * lh;
        if row_y >= grid.bottom() {
            continue;
        }
        let count = hl.end_col.saturating_sub(hl.start_col).saturating_add(1);
        let span = Rect::new(
            grid.x + f32::from(hl.start_col) * cell_w,
            row_y,
            f32::from(count) * cell_w,
            lh,
        );
        let color = if hl.active { search_active_color } else { search_match_color };
        frame.rect_clipped(span, 0.0, color, grid);
    }

    // 4. Kitty Graphics: BelowText layer.
    #[cfg(feature = "kitty-graphics")]
    draw_kitty_layer(engine, vp, ImageLayerKind::BelowText, frame, grid, metrics, scratch);

    // 5. Styled text runs and decorations.
    let base_font = Font::new(config.font_kind, config.font_size);
    let sel_fg = overlay.theme.selection_fg.map(Rgb::to_color);
    for row_idx in 0..row_count {
        let row_y = grid.y + row_idx as f32 * lh;
        if row_y >= grid.bottom() {
            break;
        }
        let Some(row) = vp.row(row_idx) else {
            continue;
        };
        let baseline = metrics.baseline(row_y);

        for run in &row.runs {
            draw_run(
                frame, config, vp, row, run, base_font, metrics, grid, row_y, baseline, default_fg,
                default_bg, sel_fg, scratch,
            );
        }
    }

    // 6. Hovered link underline.
    if let Some(link) = overlay.hovered_link
        && usize::from(link.row) < row_count
    {
        let row_y = grid.y + f32::from(link.row) * lh;
        let baseline = metrics.baseline(row_y);
        let count = link.end_col.saturating_sub(link.start_col).saturating_add(1);
        let under = Rect::new(
            grid.x + f32::from(link.start_col) * cell_w,
            baseline + 2.0,
            f32::from(count) * cell_w,
            1.0,
        );
        frame.rect_clipped(under, 0.0, cursor_color, grid);
    }

    // 7. Kitty Graphics: AboveText layer.
    #[cfg(feature = "kitty-graphics")]
    draw_kitty_layer(engine, vp, ImageLayerKind::AboveText, frame, grid, metrics, scratch);

    // 8. Cursor OR active IME preedit overlay.
    let cursor = vp.cursor;
    if cursor.in_viewport && usize::from(cursor.row) < row_count {
        let row_y = grid.y + f32::from(cursor.row) * lh;
        let cursor_col =
            if cursor.at_wide_tail { cursor.col.saturating_sub(1) } else { cursor.col };
        let cursor_x = grid.x + f32::from(cursor_col) * cell_w;

        if overlay.focused && !overlay.preedit.is_empty() {
            let baseline = metrics.baseline(row_y);
            draw_ime_preedit(
                frame,
                base_font,
                metrics,
                (cursor_x, row_y, baseline),
                grid,
                overlay.preedit,
                overlay.preedit_cursor,
                default_fg,
                default_bg,
                cursor_color,
            );
        } else if cursor.visible {
            let span_cols = cursor_cell_span(vp, cursor.row, cursor_col);
            let cursor_rect = Rect::new(cursor_x, row_y, f32::from(span_cols) * cell_w, lh);
            let block_ink = overlay.theme.cursor_text.map(Rgb::to_color).unwrap_or(default_bg);
            draw_cursor(
                frame,
                config,
                vp,
                base_font,
                metrics,
                cursor_rect,
                cursor_col,
                cursor.row,
                cursor.style,
                overlay.focused,
                !config.cursor_blink || !cursor.blinking || overlay.cursor_blink_on,
                cursor_color,
                block_ink,
                grid,
            );
        }
    }

    // 9. Overlay scrollbar thumb when scrollback history exists.
    if config.show_scrollbar
        && let Some(thumb) = CellMetrics::scrollbar_thumb(
            rect,
            vp.scrollbar.total,
            vp.scrollbar.offset,
            vp.scrollbar.len,
        )
    {
        let alpha = if overlay.scrollbar_dragging {
            0.55
        } else if overlay.scrollbar_hovered {
            0.40
        } else {
            0.22
        };
        frame.rect_clipped(thumb, SCROLLBAR_WIDTH * 0.5, default_fg.alpha(alpha), rect);
    }

    // 10. Unfocused dimming (Ghostty `unfocused-split-opacity`).
    if !overlay.focused && config.unfocused_opacity < 0.999 {
        let dim = (1.0 - config.unfocused_opacity.clamp(0.15, 1.0)).clamp(0.0, 0.85);
        frame.rect(rect, default_bg.alpha(dim));
    }

    // 11. Visual bell flash tint (zero allocations, decays on unified wake timer).
    if overlay.visual_bell_alpha > 0.001 {
        let alpha = (overlay.visual_bell_alpha.clamp(0.0, 1.0) * 0.18).min(0.25);
        frame.rect(rect, default_fg.alpha(alpha));
    }

    // 12. File drag-over drop target frame highlight.
    if overlay.file_hover {
        let border = cursor_base.alpha(0.75);
        let t = 2.0f32.min(rect.w * 0.5).min(rect.h * 0.5);
        frame.rect_clipped(Rect::new(rect.x, rect.y, rect.w, t), 0.0, border, rect);
        frame.rect_clipped(Rect::new(rect.x, rect.bottom() - t, rect.w, t), 0.0, border, rect);
        frame.rect_clipped(Rect::new(rect.x, rect.y, t, rect.h), 0.0, border, rect);
        frame.rect_clipped(Rect::new(rect.right() - t, rect.y, t, rect.h), 0.0, border, rect);
    }

    metrics
}

#[allow(clippy::too_many_arguments)]
fn draw_run(
    frame: &mut Frame<'_>,
    config: &TerminalConfig,
    vp: &ViewportBuffer,
    row: &CachedRow,
    run: &CellRun,
    base_font: Font,
    metrics: CellMetrics,
    grid: Rect,
    row_y: f32,
    baseline: f32,
    default_fg: Color,
    default_bg: Color,
    sel_fg: Option<Color>,
    scratch: &mut PaintScratch,
) {
    let attrs = run.attrs;
    let flags = attrs.flags;
    let (fg, shape_fg) = resolve_run_colors(
        attrs,
        vp,
        default_fg,
        default_bg,
        config.minimum_contrast,
        config.bold_is_bright,
    );

    let mut font = base_font;
    if flags.bold() {
        font = font.bold();
    }
    if flags.italic() {
        font.italic = true;
    }

    let cell_w = metrics.cell_width;
    let lh = metrics.line_height;
    let start_x = grid.x + f32::from(run.col) * cell_w;
    let sel_override = sel_fg.zip(row.selection);

    if !flags.invisible() {
        let text = row.run_text(run);
        if run.ascii_narrow {
            let try_ligs = config.ligatures && run.has_ligature_chars;
            if let Some((s_fg, (s0, s1))) = sel_override
                && !text.is_empty()
            {
                let run_start = usize::from(run.col);
                let run_len = text.len();
                let run_end = run_start + run_len;
                let sel_start = usize::from(s0);
                let sel_end_excl = usize::from(s1).saturating_add(1);
                if run_start < sel_end_excl && run_end > sel_start {
                    let lo = sel_start.saturating_sub(run_start).min(run_len);
                    let hi = sel_end_excl.saturating_sub(run_start).min(run_len);
                    if lo > 0 {
                        draw_ascii_run(
                            frame,
                            font,
                            (start_x, baseline),
                            cell_w,
                            &text[..lo],
                            fg,
                            try_ligs,
                            grid,
                            scratch,
                        );
                    }
                    if hi > lo {
                        draw_ascii_run(
                            frame,
                            font,
                            (start_x + lo as f32 * cell_w, baseline),
                            cell_w,
                            &text[lo..hi],
                            s_fg,
                            try_ligs,
                            grid,
                            scratch,
                        );
                    }
                    if hi < run_len {
                        draw_ascii_run(
                            frame,
                            font,
                            (start_x + hi as f32 * cell_w, baseline),
                            cell_w,
                            &text[hi..],
                            fg,
                            try_ligs,
                            grid,
                            scratch,
                        );
                    }
                } else {
                    draw_ascii_run(
                        frame,
                        font,
                        (start_x, baseline),
                        cell_w,
                        text,
                        fg,
                        try_ligs,
                        grid,
                        scratch,
                    );
                }
            } else {
                draw_ascii_run(
                    frame,
                    font,
                    (start_x, baseline),
                    cell_w,
                    text,
                    fg,
                    try_ligs,
                    grid,
                    scratch,
                );
            }
        } else {
            draw_unicode_run(
                frame,
                font,
                metrics,
                (start_x, row_y, baseline),
                run.col,
                text,
                fg,
                shape_fg,
                sel_override,
                grid,
            );
        }
    }

    // Decorations (underline, strikethrough, overline).
    let underline = flags.underline();
    let run_w = f32::from(run.cols) * cell_w;
    if underline != UnderlineKind::None && run.cols > 0 {
        let u_color = attrs.underline_color.map(Rgb::to_color).unwrap_or(fg);
        draw_underline(frame, underline, (start_x, start_x + run_w), baseline + 2.0, u_color, grid);
    }
    if flags.strikethrough() && run.cols > 0 {
        let y = (baseline - metrics.x_height * 0.5).round();
        frame.rect_clipped(Rect::new(start_x, y, run_w, 1.0), 0.0, fg, grid);
    }
    if flags.overline() && run.cols > 0 {
        frame.rect_clipped(Rect::new(start_x, row_y, run_w, 1.0), 0.0, fg, grid);
    }
    let _ = lh;
}

/// Resolves `(text_fg, shape_fg)` for a run, applying `bold_is_bright`, `inverse`, `faint`,
/// `invisible`, and WCAG minimum contrast (leaving `shape_fg` unadjusted for seamless graphics).
fn resolve_run_colors(
    attrs: CellAttrs,
    vp: &ViewportBuffer,
    default_fg: Color,
    default_bg: Color,
    min_contrast: f32,
    bold_is_bright: bool,
) -> (Color, Color) {
    let flags = attrs.flags;
    let mut fg = if bold_is_bright
        && flags.bold()
        && let Some(idx) = attrs.fg_ansi_base
    {
        vp.palette[usize::from(idx) + 8].to_color()
    } else {
        attrs.fg.map(Rgb::to_color).unwrap_or(default_fg)
    };

    let mut bg = attrs.bg.map(Rgb::to_color);
    if flags.inverse() {
        let back = bg.unwrap_or(default_bg);
        bg = Some(fg);
        fg = back;
    }

    let under = bg.unwrap_or(default_bg);
    if flags.faint() {
        fg = fg.mix(under, 0.5);
    }
    if flags.invisible() {
        return (under, under);
    }

    let shape_fg = fg;
    if !flags.faint() && min_contrast > 1.0 {
        fg = ensure_contrast(fg, under, min_contrast);
    }
    (fg, shape_fg)
}

/// Fast-path painter for single-cell printable ASCII runs with optional font ligatures.
#[allow(clippy::too_many_arguments)]
fn draw_ascii_run(
    frame: &mut Frame<'_>,
    font: Font,
    (start_x, baseline): (f32, f32),
    cell_w: f32,
    text: &str,
    fg: Color,
    try_ligatures: bool,
    clip: Rect,
    scratch: &mut PaintScratch,
) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b' ' {
            i += 1;
            continue;
        }
        if try_ligatures && is_ligature_byte(b) {
            let run_start = i;
            while i < len && is_ligature_byte(bytes[i]) {
                i += 1;
            }
            let slice_bytes = &bytes[run_start..i];
            let x = start_x + run_start as f32 * cell_w;
            if !scratch.known_unsupported_ligature(font, slice_bytes) {
                let drawn = frame.cell_ligatures(
                    font,
                    (x, baseline),
                    cell_w,
                    &text[run_start..i],
                    fg,
                    clip,
                );
                scratch.record_ligature_probe(font, slice_bytes, drawn);
                if drawn {
                    continue;
                }
            }
            for (k, &ch_b) in slice_bytes.iter().enumerate() {
                let cx = start_x + (run_start + k) as f32 * cell_w;
                frame.cell_char(font, (cx, baseline), cell_w, 1, ch_b as char, fg, clip);
            }
            continue;
        }

        let x = start_x + i as f32 * cell_w;
        frame.cell_char(font, (x, baseline), cell_w, 1, b as char, fg, clip);
        i += 1;
    }
}

#[inline]
fn is_ligature_byte(b: u8) -> bool {
    matches!(
        b,
        b'!' | b'#'
            | b'$'
            | b'%'
            | b'&'
            | b'*'
            | b'+'
            | b'-'
            | b'.'
            | b'/'
            | b':'
            | b';'
            | b'<'
            | b'='
            | b'>'
            | b'?'
            | b'@'
            | b'\\'
            | b'^'
            | b'|'
            | b'~'
    )
}

/// General Unicode run painter handling CJK wide chars, combining marks, emoji ZWJ/flag sequences,
/// block elements, Powerline separators, and complex scripts with zero heap allocations.
#[allow(clippy::too_many_arguments)]
fn draw_unicode_run(
    frame: &mut Frame<'_>,
    font: Font,
    metrics: CellMetrics,
    (start_x, row_y, baseline): (f32, f32, f32),
    run_col: u16,
    text: &str,
    fg: Color,
    shape_fg: Color,
    sel_override: Option<(Color, (u16, u16))>,
    clip: Rect,
) {
    let cell_w = metrics.cell_width;
    let lh = metrics.line_height;
    let mut col = 0usize;
    let mut byte_idx = 0usize;

    while byte_idx < text.len() {
        let rest = &text[byte_idx..];
        let Some(first) = rest.chars().next() else {
            break;
        };

        // Group multi-codepoint grapheme cluster (ZWJ emoji, VS16, skin tone, flags, combining marks).
        let (cluster_bytes, cluster_cols, is_emoji_seq, has_marks) = next_cell_cluster(rest);
        let cluster = &rest[..cluster_bytes];
        byte_idx += cluster_bytes;

        if cluster_cols == 0 {
            continue;
        }

        let x = start_x + col as f32 * cell_w;
        let cell_rect = Rect::new(x, row_y, cluster_cols as f32 * cell_w, lh);
        let abs_col = run_col.saturating_add(col as u16);
        let cell_fg = match sel_override {
            Some((s_fg, (s0, s1))) if abs_col >= s0 && abs_col <= s1 => s_fg,
            _ => fg,
        };
        let ink = if is_graphic_shape(first) { shape_fg } else { cell_fg };

        if cluster_bytes == first.len_utf8() {
            if first != ' '
                && !draw_box_drawing(frame, first, cell_rect, ink, clip)
                && !draw_block_element(frame, first, cell_rect, ink, clip)
                && !draw_braille(frame, first, cell_rect, ink, clip)
                && !draw_powerline(frame, first, cell_rect, ink, clip)
            {
                frame.cell_char(font, (x, baseline), cell_w, cluster_cols, first, ink, clip);
            }
        } else if is_emoji_seq
            && frame.cell_sequence(
                font.size,
                (x, baseline),
                cell_w,
                cluster_cols,
                cluster,
                ink,
                clip,
            )
        {
            // Drawn as composed color emoji sequence.
        } else if (has_marks || is_complex_script(first))
            || !frame.cell_sequence(
                font.size,
                (x, baseline),
                cell_w,
                cluster_cols,
                cluster,
                ink,
                clip,
            )
        {
            frame.cell_text(font, (x, baseline), cell_w, cluster_cols, cluster, ink, clip);
        }

        col += cluster_cols;
    }
}

/// Scans one visual cell cluster from the start of `s`, returning
/// `(byte_len, cell_columns, is_emoji_sequence, has_combining_marks)`.
fn next_cell_cluster(s: &str) -> (usize, usize, bool, bool) {
    let mut iter = s.char_indices().peekable();
    let Some((_, first)) = iter.next() else {
        return (0, 0, false, false);
    };
    let mut end = first.len_utf8();
    let mut cols = first.width().unwrap_or(1);
    let mut is_emoji = false;
    let mut has_marks = false;

    // Regional indicator flag pair (two consecutive U+1F1E6..=U+1F1FF).
    if is_regional_indicator(first)
        && let Some(&(_, second)) = iter.peek()
        && is_regional_indicator(second)
    {
        let (idx, ch) = iter.next().unwrap();
        end = idx + ch.len_utf8();
        return (end, 2, true, false);
    }

    // Consume variation selectors, skin tone modifiers, keycap combiners, ZWJ chains, and
    // zero-width combining marks attached to `first`.
    while let Some(&(idx, ch)) = iter.peek() {
        if ch == '\u{200d}' {
            // Zero-width joiner: consume ZWJ and the joined codepoint if present.
            is_emoji = true;
            iter.next();
            end = idx + ch.len_utf8();
            if let Some((j_idx, joined)) = iter.next() {
                end = j_idx + joined.len_utf8();
            }
            cols = cols.max(2);
            continue;
        }
        if ch == '\u{fe0f}' || ch == '\u{20e3}' || is_skin_tone(ch) || is_tag_spec(ch) {
            is_emoji = true;
            iter.next();
            end = idx + ch.len_utf8();
            if ch == '\u{fe0f}' || is_skin_tone(ch) {
                cols = cols.max(2);
            }
            continue;
        }
        if ch == '\u{fe0e}' {
            iter.next();
            end = idx + ch.len_utf8();
            continue;
        }
        if ch.width() == Some(0) && !ch.is_control() {
            has_marks = true;
            iter.next();
            end = idx + ch.len_utf8();
            continue;
        }
        break;
    }

    (end, cols.max(1), is_emoji, has_marks)
}

#[inline]
fn is_regional_indicator(c: char) -> bool {
    ('\u{1f1e6}'..='\u{1f1ff}').contains(&c)
}

#[inline]
fn is_skin_tone(c: char) -> bool {
    ('\u{1f3fb}'..='\u{1f3ff}').contains(&c)
}

#[inline]
fn is_tag_spec(c: char) -> bool {
    ('\u{e0020}'..='\u{e007f}').contains(&c)
}

#[inline]
fn is_complex_script(c: char) -> bool {
    matches!(
        c,
        '\u{0590}'..='\u{06ff}'
            | '\u{0900}'..='\u{109f}'
            | '\u{1780}'..='\u{17ff}'
    )
}

/// Box-drawing, block elements, Braille patterns, and Powerline symbols whose foreground must
/// match adjacent fills without WCAG contrast shifting.
#[inline]
fn is_graphic_shape(c: char) -> bool {
    matches!(c, '\u{2500}'..='\u{259f}' | '\u{2800}'..='\u{28ff}' | '\u{e0b0}'..='\u{e0d7}')
}

/// Draws Unicode Box Drawing (`U+2500..=U+257F`) as pixel-snapped vector geometry so TUI borders
/// join across adjacent cells with zero 1px seams and zero heap allocations.
fn draw_box_drawing(frame: &mut Frame<'_>, c: char, at: Rect, color: Color, clip: Rect) -> bool {
    const N: u8 = 0; // None
    const L: u8 = 1; // Light
    const H: u8 = 2; // Heavy
    const D: u8 = 3; // Double

    let code = u32::from(c);
    if !(0x2500..=0x257f).contains(&code) {
        return false;
    }

    let scale = frame.scale().max(1.0);
    let snap = |v: f32| (v * scale).round() / scale;
    let px = 1.0 / scale;
    let light_w = (at.w * 0.11).clamp(px, (2.0 * px).max(1.0));
    let light_w = (light_w * scale).round().max(1.0) / scale;
    let heavy_w = (light_w * 2.0).min(at.w * 0.35);
    let sep = (light_w * 2.0).max(2.0 * px);

    let x0 = snap(at.x);
    let x1 = snap(at.right());
    let y0 = snap(at.y);
    let y1 = snap(at.bottom());
    let cx = snap(at.x + at.w * 0.5);
    let cy = snap(at.y + at.h * 0.5);
    let cell_clip = clip.intersect(at);

    let fill_rect = |frame: &mut Frame<'_>, r: Rect| {
        if r.w > 0.0 && r.h > 0.0 {
            frame.rect_clipped(r, 0.0, color, cell_clip);
        }
    };

    // Special groups: dashed lines, rounded corners, and diagonals.
    match c {
        // Triple / quadruple / double dashed horizontals & verticals.
        '\u{2504}'..='\u{250b}' | '\u{254c}'..='\u{254f}' => {
            let (vertical, heavy, dashes) = match c {
                '\u{2504}' => (false, false, 3usize),
                '\u{2505}' => (false, true, 3),
                '\u{2506}' => (true, false, 3),
                '\u{2507}' => (true, true, 3),
                '\u{2508}' => (false, false, 4),
                '\u{2509}' => (false, true, 4),
                '\u{250a}' => (true, false, 4),
                '\u{250b}' => (true, true, 4),
                '\u{254c}' => (false, false, 2),
                '\u{254d}' => (false, true, 2),
                '\u{254e}' => (true, false, 2),
                '\u{254f}' => (true, true, 2),
                _ => (false, false, 2),
            };
            let t = if heavy { heavy_w } else { light_w };
            if vertical {
                let step = (y1 - y0) / dashes as f32;
                let seg = (step * 0.62).max(px);
                for i in 0..dashes {
                    let sy = snap(y0 + i as f32 * step);
                    fill_rect(frame, Rect::new(snap(cx - t * 0.5), sy, t, seg));
                }
            } else {
                let step = (x1 - x0) / dashes as f32;
                let seg = (step * 0.62).max(px);
                for i in 0..dashes {
                    let sx = snap(x0 + i as f32 * step);
                    fill_rect(frame, Rect::new(sx, snap(cy - t * 0.5), seg, t));
                }
            }
            return true;
        }
        // Rounded corners `╭ ╮ ╯ ╰` using stack-allocated quarter-ellipse strokes.
        '\u{256d}'..='\u{2570}' => {
            const STEPS: usize = 8;
            let rx = (x1 - cx).max(px);
            let ry = (y1 - cy).max(px);
            let (ox, oy, a0, a1) = match c {
                '\u{256d}' => (x1, y1, std::f32::consts::PI, 1.5 * std::f32::consts::PI), // ╭ right+down
                '\u{256e}' => (x0, y1, 1.5 * std::f32::consts::PI, 2.0 * std::f32::consts::PI), // ╮ left+down
                '\u{256f}' => (x0, y0, 0.0, 0.5 * std::f32::consts::PI), // ╯ left+up
                _ => (x1, y0, 0.5 * std::f32::consts::PI, std::f32::consts::PI), // ╰ right+up
            };
            let mut lines = [Stroke::Line(0.0, 0.0, 0.0, 0.0); STEPS];
            let mut px0 = ox + rx * a0.cos();
            let mut py0 = oy + ry * a0.sin();
            for (i, slot) in lines.iter_mut().enumerate() {
                let frac = (i + 1) as f32 / STEPS as f32;
                let ang = a0 + (a1 - a0) * frac;
                let px1 = ox + rx * ang.cos();
                let py1 = oy + ry * ang.sin();
                *slot = Stroke::Line(px0, py0, px1, py1);
                px0 = px1;
                py0 = py1;
            }
            frame.stroke(&lines, light_w, color, cell_clip);
            return true;
        }
        // Diagonals `╱ ╲ ╳`.
        '\u{2571}' => {
            frame.stroke(&[Stroke::Line(x0, y1, x1, y0)], light_w, color, cell_clip);
            return true;
        }
        '\u{2572}' => {
            frame.stroke(&[Stroke::Line(x0, y0, x1, y1)], light_w, color, cell_clip);
            return true;
        }
        '\u{2573}' => {
            frame.stroke(
                &[Stroke::Line(x0, y1, x1, y0), Stroke::Line(x0, y0, x1, y1)],
                light_w,
                color,
                cell_clip,
            );
            return true;
        }
        _ => {}
    }

    // Straight, corner, tee, cross, double, and half-line arms `[left, right, up, down]`.
    let [left, right, up, down]: [u8; 4] = match code {
        0x2500 => [L, L, N, N],
        0x2501 => [H, H, N, N],
        0x2502 => [N, N, L, L],
        0x2503 => [N, N, H, H],
        0x250c => [N, L, N, L],
        0x250d => [N, H, N, L],
        0x250e => [N, L, N, H],
        0x250f => [N, H, N, H],
        0x2510 => [L, N, N, L],
        0x2511 => [H, N, N, L],
        0x2512 => [L, N, N, H],
        0x2513 => [H, N, N, H],
        0x2514 => [N, L, L, N],
        0x2515 => [N, H, L, N],
        0x2516 => [N, L, H, N],
        0x2517 => [N, H, H, N],
        0x2518 => [L, N, L, N],
        0x2519 => [H, N, L, N],
        0x251a => [L, N, H, N],
        0x251b => [H, N, H, N],
        0x251c => [N, L, L, L],
        0x251d => [N, H, L, L],
        0x251e => [N, L, H, L],
        0x251f => [N, L, L, H],
        0x2520 => [N, L, H, H],
        0x2521 => [N, H, H, L],
        0x2522 => [N, H, L, H],
        0x2523 => [N, H, H, H],
        0x2524 => [L, N, L, L],
        0x2525 => [H, N, L, L],
        0x2526 => [L, N, H, L],
        0x2527 => [L, N, L, H],
        0x2528 => [L, N, H, H],
        0x2529 => [H, N, H, L],
        0x252a => [H, N, L, H],
        0x252b => [H, N, H, H],
        0x252c => [L, L, N, L],
        0x252d => [H, L, N, L],
        0x252e => [L, H, N, L],
        0x252f => [H, H, N, L],
        0x2530 => [L, L, N, H],
        0x2531 => [H, L, N, H],
        0x2532 => [L, H, N, H],
        0x2533 => [H, H, N, H],
        0x2534 => [L, L, L, N],
        0x2535 => [H, L, L, N],
        0x2536 => [L, H, L, N],
        0x2537 => [H, H, L, N],
        0x2538 => [L, L, H, N],
        0x2539 => [H, L, H, N],
        0x253a => [L, H, H, N],
        0x253b => [H, H, H, N],
        0x253c => [L, L, L, L],
        0x253d => [H, L, L, L],
        0x253e => [L, H, L, L],
        0x253f => [H, H, L, L],
        0x2540 => [L, L, H, L],
        0x2541 => [L, L, L, H],
        0x2542 => [L, L, H, H],
        0x2543 => [H, L, H, L],
        0x2544 => [L, H, H, L],
        0x2545 => [H, L, L, H],
        0x2546 => [L, H, L, H],
        0x2547 => [H, H, H, L],
        0x2548 => [H, H, L, H],
        0x2549 => [H, L, H, H],
        0x254a => [L, H, H, H],
        0x254b => [H, H, H, H],
        0x2550 => [D, D, N, N],
        0x2551 => [N, N, D, D],
        0x2552 => [N, D, N, L],
        0x2553 => [N, L, N, D],
        0x2554 => [N, D, N, D],
        0x2555 => [D, N, N, L],
        0x2556 => [L, N, N, D],
        0x2557 => [D, N, N, D],
        0x2558 => [N, D, L, N],
        0x2559 => [N, L, D, N],
        0x255a => [N, D, D, N],
        0x255b => [D, N, L, N],
        0x255c => [L, N, D, N],
        0x255d => [D, N, D, N],
        0x255e => [N, D, L, L],
        0x255f => [N, L, D, D],
        0x2560 => [N, D, D, D],
        0x2561 => [D, N, L, L],
        0x2562 => [L, N, D, D],
        0x2563 => [D, N, D, D],
        0x2564 => [D, D, N, L],
        0x2565 => [L, L, N, D],
        0x2566 => [D, D, N, D],
        0x2567 => [D, D, L, N],
        0x2568 => [L, L, D, N],
        0x2569 => [D, D, D, N],
        0x256a => [D, D, L, L],
        0x256b => [L, L, D, D],
        0x256c => [D, D, D, D],
        0x2574 => [L, N, N, N],
        0x2575 => [N, N, L, N],
        0x2576 => [N, L, N, N],
        0x2577 => [N, N, N, L],
        0x2578 => [H, N, N, N],
        0x2579 => [N, N, H, N],
        0x257a => [N, H, N, N],
        0x257b => [N, N, N, H],
        0x257c => [L, H, N, N],
        0x257d => [N, N, L, H],
        0x257e => [H, L, N, N],
        0x257f => [N, N, H, L],
        _ => return false,
    };

    let has_v_double = up == D || down == D;
    let has_h_double = left == D || right == D;
    let max_v = match up.max(down) {
        H => heavy_w,
        L => light_w,
        D => sep + light_w,
        _ => light_w,
    };
    let max_h = match left.max(right) {
        H => heavy_w,
        L => light_w,
        D => sep + light_w,
        _ => light_w,
    };

    let xl = snap(cx - sep * 0.5 - light_w * 0.5);
    let xr = snap(cx + sep * 0.5 - light_w * 0.5);
    let yt = snap(cy - sep * 0.5 - light_w * 0.5);
    let yb = snap(cy + sep * 0.5 - light_w * 0.5);

    // Draw horizontal arms.
    let draw_h = |frame: &mut Frame<'_>, kind: u8, is_left: bool| {
        if kind == N {
            return;
        }
        if kind == D {
            let (top_end, bot_end) = if is_left {
                let outer = if has_v_double { xr + light_w } else { cx + light_w * 0.5 };
                let inner = if has_v_double { xl + light_w } else { cx + light_w * 0.5 };
                let t_end = if up == D { inner } else { outer };
                let b_end = if down == D { inner } else { outer };
                (t_end, b_end)
            } else {
                let outer = if has_v_double { xl } else { cx - light_w * 0.5 };
                let inner = if has_v_double { xr } else { cx - light_w * 0.5 };
                let t_start = if up == D { inner } else { outer };
                let b_start = if down == D { inner } else { outer };
                (t_start, b_start)
            };
            if is_left {
                fill_rect(frame, Rect::new(x0, yt, top_end - x0, light_w));
                fill_rect(frame, Rect::new(x0, yb, bot_end - x0, light_w));
            } else {
                fill_rect(frame, Rect::new(top_end, yt, x1 - top_end, light_w));
                fill_rect(frame, Rect::new(bot_end, yb, x1 - bot_end, light_w));
            }
            return;
        }
        let t = if kind == H { heavy_w } else { light_w };
        let y = snap(cy - t * 0.5);
        if is_left {
            let end = if up != N || down != N { snap(cx + max_v * 0.5) } else { cx };
            fill_rect(frame, Rect::new(x0, y, end - x0, t));
        } else {
            let start = if up != N || down != N { snap(cx - max_v * 0.5) } else { cx };
            fill_rect(frame, Rect::new(start, y, x1 - start, t));
        }
    };

    // Draw vertical arms.
    let draw_v = |frame: &mut Frame<'_>, kind: u8, is_up: bool| {
        if kind == N {
            return;
        }
        if kind == D {
            let (left_end, right_end) = if is_up {
                let outer = if has_h_double { yb + light_w } else { cy + light_w * 0.5 };
                let inner = if has_h_double { yt + light_w } else { cy + light_w * 0.5 };
                let l_end = if left == D { inner } else { outer };
                let r_end = if right == D { inner } else { outer };
                (l_end, r_end)
            } else {
                let outer = if has_h_double { yt } else { cy - light_w * 0.5 };
                let inner = if has_h_double { yb } else { cy - light_w * 0.5 };
                let l_start = if left == D { inner } else { outer };
                let r_start = if right == D { inner } else { outer };
                (l_start, r_start)
            };
            if is_up {
                fill_rect(frame, Rect::new(xl, y0, light_w, left_end - y0));
                fill_rect(frame, Rect::new(xr, y0, light_w, right_end - y0));
            } else {
                fill_rect(frame, Rect::new(xl, left_end, light_w, y1 - left_end));
                fill_rect(frame, Rect::new(xr, right_end, light_w, y1 - right_end));
            }
            return;
        }
        let t = if kind == H { heavy_w } else { light_w };
        let x = snap(cx - t * 0.5);
        if is_up {
            let end = if left != N || right != N { snap(cy + max_h * 0.5) } else { cy };
            fill_rect(frame, Rect::new(x, y0, t, end - y0));
        } else {
            let start = if left != N || right != N { snap(cy - max_h * 0.5) } else { cy };
            fill_rect(frame, Rect::new(x, start, t, y1 - start));
        }
    };

    draw_h(frame, left, true);
    draw_h(frame, right, false);
    draw_v(frame, up, true);
    draw_v(frame, down, false);
    true
}

/// Draws Unicode Braille Patterns (`U+2800..=U+28FF`) as crisp pixel-aligned 2x4 dot matrices
/// with zero heap allocations.
fn draw_braille(frame: &mut Frame<'_>, c: char, at: Rect, color: Color, clip: Rect) -> bool {
    const DOTS: [(u8, u8); 8] = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)];

    let code = u32::from(c);
    if !(0x2800..=0x28ff).contains(&code) {
        return false;
    }
    let mask = (code - 0x2800) as u8;
    if mask == 0 {
        return true;
    }

    let scale = frame.scale().max(1.0);
    let snap = |v: f32| (v * scale).round() / scale;
    let px = 1.0 / scale;

    let slot_w = at.w * 0.5;
    let slot_h = at.h * 0.25;
    let dot_w = ((slot_w * 0.55) * scale).round().max(1.0) / scale;
    let dot_h = ((slot_h * 0.55) * scale).round().max(1.0) / scale;
    let pad_x = ((slot_w - dot_w) * 0.5).max(0.0);
    let pad_y = ((slot_h - dot_h) * 0.5).max(0.0);

    for (bit, &(col, row)) in DOTS.iter().enumerate() {
        if mask & (1 << bit) != 0 {
            let dx = snap(at.x + f32::from(col) * slot_w + pad_x);
            let dy = snap(at.y + f32::from(row) * slot_h + pad_y);
            frame.rect_clipped(Rect::new(dx, dy, dot_w.max(px), dot_h.max(px)), 0.0, color, clip);
        }
    }
    true
}

/// Draws Unicode Block Elements (`U+2580..=U+259F`) as pixel-aligned rectangles so adjacent rows
/// and columns join without gaps.
fn draw_block_element(frame: &mut Frame<'_>, c: char, at: Rect, color: Color, clip: Rect) -> bool {
    const UL: [f32; 4] = [0.0, 0.0, 0.5, 0.5];
    const UR: [f32; 4] = [0.5, 0.0, 1.0, 0.5];
    const LL: [f32; 4] = [0.0, 0.5, 0.5, 1.0];
    const LR: [f32; 4] = [0.5, 0.5, 1.0, 1.0];
    const FULL: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

    let mut draw_part = |[l, t, r, b]: [f32; 4], alpha: f32| {
        let part = Rect::new(at.x + l * at.w, at.y + t * at.h, (r - l) * at.w, (b - t) * at.h);
        frame.rect_clipped(part, 0.0, color.alpha(color.a * alpha), clip);
    };

    let code = u32::from(c);
    let eighths = |n: u32| n as f32 / 8.0;

    let parts: &[[f32; 4]] = match c {
        '\u{2580}' => &[[0.0, 0.0, 1.0, 0.5]],
        '\u{2581}'..='\u{2588}' => {
            draw_part([0.0, 1.0 - eighths(code - 0x2580), 1.0, 1.0], 1.0);
            return true;
        }
        '\u{2589}'..='\u{258f}' => {
            draw_part([0.0, 0.0, eighths(0x2590 - code), 1.0], 1.0);
            return true;
        }
        '\u{2590}' => &[[0.5, 0.0, 1.0, 1.0]],
        '\u{2591}'..='\u{2593}' => {
            draw_part(FULL, (code - 0x2590) as f32 * 0.25);
            return true;
        }
        '\u{2594}' => &[[0.0, 0.0, 1.0, 0.125]],
        '\u{2595}' => &[[0.875, 0.0, 1.0, 1.0]],
        '\u{2596}' => &[LL],
        '\u{2597}' => &[LR],
        '\u{2598}' => &[UL],
        '\u{2599}' => &[UL, LL, LR],
        '\u{259a}' => &[UL, LR],
        '\u{259b}' => &[UL, UR, LL],
        '\u{259c}' => &[UL, UR, LR],
        '\u{259d}' => &[UR],
        '\u{259e}' => &[UR, LL],
        '\u{259f}' => &[UR, LL, LR],
        _ => return false,
    };

    for &quad in parts {
        draw_part(quad, 1.0);
    }
    true
}

/// Draws Powerline separators (`U+E0B0..=U+E0BF`) seamlessly to cell edges with zero heap
/// allocations (stack-buffered outline strokes and 4x vertically supersampled filled scanlines).
fn draw_powerline(frame: &mut Frame<'_>, c: char, at: Rect, color: Color, clip: Rect) -> bool {
    const ARC_STEPS: usize = 16;
    const SAMPLES: usize = 4;

    #[inline]
    fn round_x(t: f32) -> f32 {
        (1.0 - (2.0 * t - 1.0).powi(2)).max(0.0).sqrt()
    }

    #[inline]
    fn filled_span(c: char, t: f32) -> Option<(f32, f32)> {
        let wedge = 1.0 - (2.0 * t - 1.0).abs();
        Some(match c {
            '\u{e0b0}' => (0.0, wedge),
            '\u{e0b2}' => (1.0 - wedge, 1.0),
            '\u{e0b4}' => (0.0, round_x(t)),
            '\u{e0b6}' => (1.0 - round_x(t), 1.0),
            '\u{e0b8}' => (0.0, t),
            '\u{e0ba}' => (1.0 - t, 1.0),
            '\u{e0bc}' => (0.0, 1.0 - t),
            '\u{e0be}' => (t, 1.0),
            _ => return None,
        })
    }

    // Thin outline separators using stack-allocated `[Stroke; ARC_STEPS]`.
    let cell_clip = clip.intersect(at);
    let pt = |x: f32, y: f32| (at.x + x * at.w, at.y + y * at.h);
    match c {
        '\u{e0b1}' => {
            let (a, b, d) = (pt(0.0, 0.0), pt(1.0, 0.5), pt(0.0, 1.0));
            let lines = [Stroke::Line(a.0, a.1, b.0, b.1), Stroke::Line(b.0, b.1, d.0, d.1)];
            frame.stroke(&lines, 1.0, color, cell_clip);
            return true;
        }
        '\u{e0b3}' => {
            let (a, b, d) = (pt(1.0, 0.0), pt(0.0, 0.5), pt(1.0, 1.0));
            let lines = [Stroke::Line(a.0, a.1, b.0, b.1), Stroke::Line(b.0, b.1, d.0, d.1)];
            frame.stroke(&lines, 1.0, color, cell_clip);
            return true;
        }
        '\u{e0b5}' | '\u{e0b7}' => {
            let mirror = c == '\u{e0b7}';
            let mut lines = [Stroke::Line(0.0, 0.0, 0.0, 0.0); ARC_STEPS];
            let mut prev = pt(if mirror { 1.0 } else { 0.0 }, 0.0);
            for (i, slot) in lines.iter_mut().enumerate() {
                let t = (i + 1) as f32 / ARC_STEPS as f32;
                let rx = round_x(t);
                let next = pt(if mirror { 1.0 - rx } else { rx }, t);
                *slot = Stroke::Line(prev.0, prev.1, next.0, next.1);
                prev = next;
            }
            frame.stroke(&lines, 1.0, color, cell_clip);
            return true;
        }
        '\u{e0b9}' | '\u{e0bf}' => {
            let (a, b) = (pt(0.0, 0.0), pt(1.0, 1.0));
            frame.stroke(&[Stroke::Line(a.0, a.1, b.0, b.1)], 1.0, color, cell_clip);
            return true;
        }
        '\u{e0bb}' | '\u{e0bd}' => {
            let (a, b) = (pt(1.0, 0.0), pt(0.0, 1.0));
            frame.stroke(&[Stroke::Line(a.0, a.1, b.0, b.1)], 1.0, color, cell_clip);
            return true;
        }
        _ => {}
    }

    if filled_span(c, 0.5).is_none() {
        return false;
    }

    // Scanline supersampled fill aligned to physical pixel edges.
    let scale = frame.scale().max(1.0);
    let edge = |v: f32| (v * scale).round();
    let (x0, y0) = (edge(at.x), edge(at.y));
    let (width, rows) = (edge(at.right()) - x0, (edge(at.bottom()) - y0).max(0.0) as usize);
    if rows == 0 || width <= 0.0 {
        return true;
    }

    for row in 0..rows {
        let (mut left, mut right) = (0.0f32, 0.0f32);
        for sample in 0..SAMPLES {
            let t = (row as f32 + (sample as f32 + 0.5) / SAMPLES as f32) / rows as f32;
            let (l, r) = filled_span(c, t).unwrap_or((0.0, 0.0));
            left += l;
            right += r;
        }
        let left = left * width / SAMPLES as f32;
        let right = right * width / SAMPLES as f32;
        let y = (y0 + row as f32) / scale;
        let mut fill = |from: f32, to: f32, opacity: f32| {
            if to > from && opacity > 0.0 {
                let r = Rect::new((x0 + from) / scale, y, (to - from) / scale, 1.0 / scale);
                frame.rect_clipped(r, 0.0, color.alpha(color.a * opacity), clip);
            }
        };
        let (inner_l, inner_r) = (left.ceil(), right.floor());
        if inner_l > inner_r {
            fill(left.floor(), left.floor() + 1.0, right - left);
        } else {
            fill(left.floor(), inner_l, inner_l - left);
            fill(inner_l, inner_r, 1.0);
            fill(inner_r, inner_r + 1.0, right - inner_r);
        }
    }
    true
}

/// Draws single, double, dotted, dashed, or curly underlines without heap allocations.
fn draw_underline(
    frame: &mut Frame<'_>,
    kind: UnderlineKind,
    (x0, x1): (f32, f32),
    y: f32,
    color: Color,
    clip: Rect,
) {
    let start = x0.max(clip.x);
    let end = x1.min(clip.right());
    if end <= start {
        return;
    }
    let hline = |frame: &mut Frame<'_>, a: f32, b: f32, yy: f32| {
        let w = b.min(x1) - a;
        if w > 0.0 {
            frame.rect_clipped(Rect::new(a, yy, w, 1.0), 0.0, color, clip);
        }
    };
    match kind {
        UnderlineKind::None => {}
        UnderlineKind::Single => hline(frame, start, end, y),
        UnderlineKind::Double => {
            hline(frame, start, end, y);
            hline(frame, start, end, y + 2.0);
        }
        UnderlineKind::Dotted => {
            let mut x = x0 + ((start - x0) / 2.0).floor() * 2.0;
            while x < end {
                hline(frame, x, x + 1.0, y);
                x += 2.0;
            }
        }
        UnderlineKind::Dashed => {
            let mut x = x0 + ((start - x0) / 5.0).floor() * 5.0;
            while x < end {
                hline(frame, x, x + 3.0, y);
                x += 5.0;
            }
        }
        UnderlineKind::Curly => {
            // Stack-chunked triangular wave: zero heap allocations regardless of width.
            let mut buf = [Stroke::Line(0.0, 0.0, 0.0, 0.0); 32];
            let mut n = 0usize;
            let mut x = x0 + ((start - x0) / CURLY_STEP).floor() * CURLY_STEP;
            while x < end {
                let up = ((x - x0) / CURLY_STEP).round() as i64 % 2 == 0;
                let (ya, yb) = if up { (y + 1.5, y - 0.5) } else { (y - 0.5, y + 1.5) };
                buf[n] = Stroke::Line(x, ya, (x + CURLY_STEP).min(x1), yb);
                n += 1;
                if n == buf.len() {
                    frame.stroke(&buf, 1.0, color, clip);
                    n = 0;
                }
                x += CURLY_STEP;
            }
            if n > 0 {
                frame.stroke(&buf[..n], 1.0, color, clip);
            }
        }
    }
}

/// Determines how many grid cells (1 or 2) the character under `(col, row)` spans.
fn cursor_cell_span(vp: &ViewportBuffer, row_idx: u16, col: u16) -> u16 {
    let Some(row) = vp.row(usize::from(row_idx)) else {
        return 1;
    };
    let Some(run) = row.runs.iter().find(|r| col >= r.col && col < r.col.saturating_add(r.cols))
    else {
        return 1;
    };
    if run.ascii_narrow {
        return 1;
    }
    let text = row.run_text(run);
    let mut at = run.col;
    let mut byte_idx = 0usize;
    while byte_idx < text.len() {
        let (bytes, cols, _, _) = next_cell_cluster(&text[byte_idx..]);
        if at == col {
            return (cols as u16).max(1);
        }
        at = at.saturating_add(cols as u16);
        byte_idx += bytes;
        if at > col {
            break;
        }
    }
    1
}

#[allow(clippy::too_many_arguments)]
fn draw_cursor(
    frame: &mut Frame<'_>,
    config: &TerminalConfig,
    vp: &ViewportBuffer,
    base_font: Font,
    metrics: CellMetrics,
    at: Rect,
    cursor_col: u16,
    cursor_row: u16,
    style: CursorStyle,
    focused: bool,
    blink_visible: bool,
    caret_color: Color,
    block_ink: Color,
    clip: Rect,
) {
    let baseline = metrics.baseline(at.y);
    let top = (baseline - metrics.ascent).round().clamp(at.y, at.bottom());
    let bottom = (baseline + metrics.descent).round().clamp(top, at.bottom());
    let body = Rect::new(at.x, top, at.w, bottom - top);
    if body.h <= 0.0 || body.w <= 0.0 {
        return;
    }

    if !focused || style == CursorStyle::Hollow {
        let t = body.h.min(1.0);
        frame.rect_clipped(Rect::new(body.x, body.y, body.w, t), 0.0, caret_color, clip);
        frame.rect_clipped(Rect::new(body.x, bottom - t, body.w, t), 0.0, caret_color, clip);
        frame.rect_clipped(Rect::new(body.x, body.y, 1.0, body.h), 0.0, caret_color, clip);
        frame.rect_clipped(
            Rect::new(body.right() - 1.0, body.y, 1.0, body.h),
            0.0,
            caret_color,
            clip,
        );
        return;
    }

    if !blink_visible {
        return;
    }

    match style {
        CursorStyle::Bar => {
            frame.rect_clipped(Rect::new(body.x, body.y, 2.0, body.h), 0.0, caret_color, clip);
        }
        CursorStyle::Underline => {
            let t = body.h.min(2.0);
            frame.rect_clipped(Rect::new(body.x, bottom - t, body.w, t), 0.0, caret_color, clip);
        }
        CursorStyle::Hollow => {}
        CursorStyle::Block => {
            frame.rect_clipped(body, 0.0, caret_color, clip);
            // Redraw the glyph underneath in inverted ink so it stays legible inside the block.
            draw_block_cursor_glyph(
                frame, config, vp, base_font, metrics, at, body, cursor_col, cursor_row, block_ink,
                clip,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_block_cursor_glyph(
    frame: &mut Frame<'_>,
    _config: &TerminalConfig,
    vp: &ViewportBuffer,
    base_font: Font,
    metrics: CellMetrics,
    at: Rect,
    body: Rect,
    cursor_col: u16,
    cursor_row: u16,
    ink: Color,
    clip: Rect,
) {
    let Some(row) = vp.row(usize::from(cursor_row)) else {
        return;
    };
    let Some(run) =
        row.runs.iter().find(|r| cursor_col >= r.col && cursor_col < r.col.saturating_add(r.cols))
    else {
        return;
    };
    if run.attrs.flags.invisible() {
        return;
    }
    let mut font = base_font;
    if run.attrs.flags.bold() {
        font = font.bold();
    }
    if run.attrs.flags.italic() {
        font.italic = true;
    }
    let ink_clip = clip.intersect(body);
    let baseline = metrics.baseline(at.y);
    let text = row.run_text(run);
    if run.ascii_narrow {
        let idx = usize::from(cursor_col.saturating_sub(run.col));
        if let Some(&b) = text.as_bytes().get(idx)
            && b != b' '
        {
            frame.cell_char(
                font,
                (at.x, baseline),
                metrics.cell_width,
                1,
                b as char,
                ink,
                ink_clip,
            );
        }
        return;
    }

    let mut col = run.col;
    let mut byte_idx = 0usize;
    while byte_idx < text.len() {
        let rest = &text[byte_idx..];
        let (bytes, cols, is_emoji, has_marks) = next_cell_cluster(rest);
        if col == cursor_col {
            let cluster = &rest[..bytes];
            let first = cluster.chars().next().unwrap_or(' ');
            if first != ' '
                && !draw_box_drawing(frame, first, at, ink, ink_clip)
                && !draw_block_element(frame, first, at, ink, ink_clip)
                && !draw_braille(frame, first, at, ink, ink_clip)
                && !draw_powerline(frame, first, at, ink, ink_clip)
            {
                if bytes == first.len_utf8() {
                    frame.cell_char(
                        font,
                        (at.x, baseline),
                        metrics.cell_width,
                        cols,
                        first,
                        ink,
                        ink_clip,
                    );
                } else if is_emoji
                    && frame.cell_sequence(
                        font.size,
                        (at.x, baseline),
                        metrics.cell_width,
                        cols,
                        cluster,
                        ink,
                        ink_clip,
                    )
                {
                } else if has_marks || is_complex_script(first) {
                    frame.cell_text(
                        font,
                        (at.x, baseline),
                        metrics.cell_width,
                        cols,
                        cluster,
                        ink,
                        ink_clip,
                    );
                } else {
                    frame.cell_char(
                        font,
                        (at.x, baseline),
                        metrics.cell_width,
                        cols,
                        first,
                        ink,
                        ink_clip,
                    );
                }
            }
            return;
        }
        col = col.saturating_add(cols as u16);
        byte_idx += bytes;
        if col > cursor_col {
            return;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_ime_preedit(
    frame: &mut Frame<'_>,
    font: Font,
    metrics: CellMetrics,
    (cursor_x, row_y, baseline): (f32, f32, f32),
    grid: Rect,
    preedit: &str,
    preedit_cursor: Option<(usize, usize)>,
    fg: Color,
    bg: Color,
    accent: Color,
) {
    let cell_w = metrics.cell_width;
    let total_cells: usize = preedit.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>().max(1);
    let total_w = total_cells as f32 * cell_w;
    let start_x = cursor_x.min(grid.right() - total_w).max(grid.x);

    // Cover underlying terminal cells cleanly.
    frame.rect_clipped(Rect::new(start_x, row_y, total_w, metrics.line_height), 0.0, bg, grid);

    // Draw preedit characters aligned to cells.
    let mut col = 0usize;
    let mut byte_idx = 0usize;
    while byte_idx < preedit.len() {
        let rest = &preedit[byte_idx..];
        let (bytes, cols, is_emoji, _has_marks) = next_cell_cluster(rest);
        let cluster = &rest[..bytes];
        let x = start_x + col as f32 * cell_w;
        if let Some(first) = cluster.chars().next() {
            if bytes == first.len_utf8() {
                frame.cell_char(font, (x, baseline), cell_w, cols, first, fg, grid);
            } else if !(is_emoji
                && frame.cell_sequence(font.size, (x, baseline), cell_w, cols, cluster, fg, grid))
            {
                frame.cell_text(font, (x, baseline), cell_w, cols, cluster, fg, grid);
            }
        }
        col += cols;
        byte_idx += bytes;
    }

    // Thin underline across the whole preedit string.
    frame.rect_clipped(Rect::new(start_x, baseline + 2.0, total_w, 1.0), 0.0, accent, grid);

    // Active conversion segment highlight and caret.
    let caret_byte = if let Some((s, e)) = preedit_cursor
        && s <= e
        && e <= preedit.len()
        && preedit.is_char_boundary(s)
        && preedit.is_char_boundary(e)
    {
        if s < e {
            let lead_cells: usize = preedit[..s].chars().map(|c| c.width().unwrap_or(0)).sum();
            let seg_cells: usize = preedit[s..e].chars().map(|c| c.width().unwrap_or(0)).sum();
            frame.rect_clipped(
                Rect::new(
                    start_x + lead_cells as f32 * cell_w,
                    baseline + 2.0,
                    seg_cells.max(1) as f32 * cell_w,
                    2.0,
                ),
                0.0,
                fg,
                grid,
            );
        }
        e
    } else {
        preedit.len()
    };

    let caret_cells: usize = preedit[..caret_byte].chars().map(|c| c.width().unwrap_or(0)).sum();
    let caret_x = (start_x + caret_cells as f32 * cell_w).round();
    frame.rect_clipped(
        Rect::new(caret_x, row_y + 1.0, 2.0, (metrics.line_height - 2.0).max(1.0)),
        1.0,
        accent,
        grid,
    );
}

#[cfg(feature = "kitty-graphics")]
fn draw_kitty_layer(
    engine: &GhosttyEngine,
    vp: &ViewportBuffer,
    layer: ImageLayerKind,
    frame: &mut Frame<'_>,
    grid: Rect,
    metrics: CellMetrics,
    scratch: &mut PaintScratch,
) {
    if vp.images.is_empty() {
        return;
    }
    let scale = metrics.scale.max(1.0);
    for p in &vp.images {
        if p.layer != layer {
            continue;
        }
        let Some(tex) = engine.image_texture(p.image_id, p.image_generation) else {
            continue;
        };
        let x =
            grid.x + p.viewport_col as f32 * metrics.cell_width + p.cell_offset_x as f32 / scale;
        let y =
            grid.y + p.viewport_row as f32 * metrics.line_height + p.cell_offset_y as f32 / scale;
        let w = if p.pixel_width > 0 {
            p.pixel_width as f32 / scale
        } else {
            p.grid_cols.max(1) as f32 * metrics.cell_width
        };
        let h = if p.pixel_height > 0 {
            p.pixel_height as f32 / scale
        } else {
            p.grid_rows.max(1) as f32 * metrics.line_height
        };
        let dst = Rect::new(x, y, w, h);
        if dst.intersect(grid).w <= 0.0 || dst.intersect(grid).h <= 0.0 {
            continue;
        }

        let sx = p.source_x.min(tex.width);
        let sy = p.source_y.min(tex.height);
        let sw = if p.source_width == 0 {
            tex.width.saturating_sub(sx)
        } else {
            p.source_width.min(tex.width.saturating_sub(sx))
        };
        let sh = if p.source_height == 0 {
            tex.height.saturating_sub(sy)
        } else {
            p.source_height.min(tex.height.saturating_sub(sy))
        };
        if sw == 0 || sh == 0 {
            continue;
        }

        if sx == 0 && sy == 0 && sw == tex.width && sh == tex.height {
            frame.pixels_scaled(dst, tex.width, tex.height, &tex.rgba, grid);
        } else {
            let needed = (sw as usize) * (sh as usize) * 4;
            scratch.crop_rgba.clear();
            scratch.crop_rgba.reserve(needed);
            let src_stride = tex.width as usize * 4;
            let row_bytes = sw as usize * 4;
            for row in sy..sy + sh {
                let off = row as usize * src_stride + sx as usize * 4;
                scratch.crop_rgba.extend_from_slice(&tex.rgba[off..off + row_bytes]);
            }
            frame.pixels_scaled(dst, sw, sh, &scratch.crop_rgba, grid);
        }
    }
}

/// Computes the IME caret rectangle in widget-local coordinates for [`cpui::Ui::set_ime_caret`].
pub fn ime_caret_rect(
    vp: &ViewportBuffer,
    padding: f32,
    metrics: CellMetrics,
    preedit: &str,
    preedit_cursor: Option<Range<usize>>,
) -> Option<Rect> {
    ime_caret_rect_xy(vp, padding, padding, metrics, preedit, preedit_cursor)
}

/// Computes the IME caret rectangle in widget-local coordinates using independent `(pad_x, pad_y)`.
pub fn ime_caret_rect_xy(
    vp: &ViewportBuffer,
    pad_x: f32,
    pad_y: f32,
    metrics: CellMetrics,
    preedit: &str,
    preedit_cursor: Option<Range<usize>>,
) -> Option<Rect> {
    let c = vp.cursor;
    if !c.in_viewport {
        return None;
    }
    let col = if c.at_wide_tail { c.col.saturating_sub(1) } else { c.col };
    let mut x = pad_x + f32::from(col) * metrics.cell_width;
    let y = pad_y + f32::from(c.row) * metrics.line_height;
    if !preedit.is_empty() {
        let end = preedit_cursor.map(|r| r.end).unwrap_or(preedit.len()).min(preedit.len());
        if preedit.is_char_boundary(end) {
            let cells: usize = preedit[..end].chars().map(|ch| ch.width().unwrap_or(0)).sum();
            x += cells as f32 * metrics.cell_width;
        }
    }
    Some(Rect::new(x, y, metrics.cell_width, metrics.line_height))
}
