# cpui-ghostty

High-performance, low-memory Ghostty (`libghostty-vt`) terminal widget and VT engine for [CPUI](https://github.com/DEEIX-AI/cpui).

Combines **Ghostty's native `libghostty-vt` parser/state engine** (as used in `nsh-ghostty`) with **Winc-grade pure-CPU cell rendering & typography polish** directly over CPUI's `Frame` and `GlyphCache` — with zero GPU context overhead and verified **zero heap allocations** in steady-state idle and incremental frames.

## Highlights

- **Pure-CPU, zero-GPU footprint**: Paints directly onto `cpui::Frame` (`cell_char`, `cell_text`, `cell_sequence`, `cell_ligatures`, `rect_clipped`, `stroke`, `pixels_scaled`), sharing CPUI's glyph cache and horizontal-band parallel compositor without initializing a GPU device.
- **Zero-allocation steady state**:
  - In-place 2-pass `ViewportBuffer` row slot pool (`RowId` + pre-update terminal row dirty tracking) reuses untouched rows across both partial updates (`97.3%` hit rate) and scrolling (`94.6%` hit rate) with zero `Arc` / `HashMap` churn.
  - Inline 64-entry direct-mapped ligature probe cache eliminates repeated `cpui-render` ligature cache allocations on non-ligated operators and fonts.
  - `Ui::custom_area(...).opaque().revision(rev)` skips background fill and reports **0.0 damaged pixels** on idle frames.
- **Bounded memory**:
  - Lazy paged `libghostty-vt` scrollback governed by `scrollback_lines` + adaptive byte ceiling (`scrollback_max_bytes`), plus native `libghostty-vt` cold-page memory compression (`Terminal::compress`, incremental when idle and full on `shrink_to_fit()`).
  - Bounded LRU RGBA texture cache AND native Zig-side storage/APC/security caps (`kitty_storage_limit_bytes`, file/shm transfer policies) for Kitty Graphics Protocol (`kitty-graphics` feature).
  - Backpressured `256 KiB` PTY queue (`pty` feature) with lock-free idle fast path, zero-alloc buffer swap, and coalesced `cpui::Waker` wakeups.
  - `Terminal::shrink_to_fit()` compresses cold scrollback pages and reclaims scratch buffers, inactive image caches, and idle DEC 2026 capture state when backgrounded.
- **Complete `libghostty-vt 1.0.1` protocol & UX alignment**:
  - Full `libghostty-vt` emulation: TrueColor, 256-color palette, SGR bold/italic/faint/inverse/invisible/strikethrough/overline, all 5 underline styles (single, double, curly, dotted, dashed), DEC 2026 synchronized output hold with automatic 1s timeout protection, DEC 2031 active dark/light color-scheme change reporting, DEC 2048 in-band resize reporting, DEC 2027 grapheme-cluster mode, alternate screen, bracketed paste, focus reporting (DEC 1004), Kitty keyboard protocol + xterm fallback, SGR/X10/UTF-8/URXVT/SGR-Pixels mouse encoding (including horizontal wheel `WheelLeft`/`WheelRight`), custom DA1/DA2/DA3 & `XTVERSION` & `terminfo_name` & `glyph_protocol` & `RenderState` overscan & scrollback-stable `GridAnchor`s & `feed_until_ground`, and Kitty Graphics static + animated (`tick_kitty_animations`) images.
  - Zero-alloc pixel-exact geometric rendering for Unicode Box Drawing (`U+2500..=257F`, all 128 codepoints including light/heavy/double/dashed/rounded/diagonal), Block Elements (`U+2580..=259F`), Braille Patterns (`U+2800..=28FF`), and Powerline separators (`U+E0B0..=E0BF`), plus WCAG 2.1 minimum contrast enforcement that leaves graphic shapes unadjusted, optional visual bell flash, `background_opacity`, `cursor_opacity`, `unfocused_opacity`, independent `padding_x`/`padding_y`, and `file_hover` drop highlight.
  - Native CPUI focus, Tab capture, OS IME composition with inline preedit & automatic password-input IME suppression (`cursor.password_input`), AccessKit `Role::Terminal`, `libghostty-vt` native selection `Gesture` with drag-edge autoscroll, `Shift+Click` selection extension, `copy-on-select`, `cursor-click-to-move`, custom `selection-word-chars`, OSC 133 prompt-bounded line selection & command-output selection (`select_output`), rectangular block selection, Plain/VT/HTML formatting, built-in zero-idle-cost floating Search Bar (`Cmd+F` / `Ctrl+Shift+F`) and Right-Click Context Menu, font zoom (`Cmd/Ctrl +/-/0`), prompt jump shortcuts, Ghostty `keybind` custom bindings, automatic shell integration injection (`zsh`/`bash`/`fish`/`elvish`/`nushell`), OSC 52 clipboard write + `reply_clipboard_read`, OSC 8 + auto URL/`path:line[:col]` links, progressive CRC binary snapshot/restore, and drag-and-drop shell-quoted file paths.
  - 14 built-in theme presets (`Auto`, `GhosttyDark`, `GhosttyLight`, `TokyoNight`, `TokyoNightDay`, `CatppuccinMocha`, `CatppuccinLatte`, `OneDark`, `Dracula`, `Nord`, `SolarizedDark`, `SolarizedLight`, `GruvboxDark`, `GruvboxLight`), `ThemeSource::FollowCpui`, `ThemeSource::Adaptive { light, dark }`, custom themes with `selection_fg` & `cursor_text` rendering, and native Ghostty `key = value` theme/config file loading (`TerminalConfig::load_ghostty_default()`, `from_ghostty_str()`, `from_ghostty_file()`, `TerminalTheme::from_ghostty_str()`, `Terminal::apply_ghostty_config_str()`).

## Quick Start

Add `cpui-ghostty` and `cpui` to `Cargo.toml`:

```toml
[dependencies]
cpui = "0.2"
cpui-ghostty = "0.2.0"
```

```rust
use cpui::{App, Frame, Options, Rect, Ui};
use cpui_ghostty::prelude::*;

struct ShellApp {
    terminal: Terminal,
}

impl App for ShellApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let resp = self.terminal.show(ui);
        if let Some(title) = resp.title_changed {
            ui.set_title(title);
        }
        if !resp.alive {
            ui.quit();
        }
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        self.terminal.paint_if(tag, frame, rect);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = TerminalConfig::new()
        .theme_preset(TerminalThemeName::TokyoNight)
        .font_size(14.0)
        .minimum_contrast(4.5);
    let terminal = Terminal::spawn_shell(config)?;
    cpui::run(Options::new("CPUI Ghostty").size(960, 620), ShellApp { terminal })?;
    Ok(())
}
```

### Loading Native Ghostty Config & Themes

Load `~/.config/ghostty/config` (and macOS `~/Library/Application Support/com.mitchellh.ghostty/config`), Ghostty `themes/*` files, `config-file` includes, and `theme = dark:...,light:...` adaptive dark/light schemes directly:

```rust
// Automatically discover and load the user's Ghostty config (falls back to defaults):
let config = TerminalConfig::load_ghostty_default();

// Or parse an inline Ghostty config string / hot-reload an active terminal:
let config = TerminalConfig::from_ghostty_str(
    "theme = dark:Tokyo Night,light:Tokyo Night Day\nfont-size = 14\ncursor-style = bar\n",
);
```

### Multi-Pane / Split Terminals

Give each `Terminal` a distinct `with_tag(u32)` and dispatch in `App::paint` with `paint_if`:

```rust
fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
    let _ = self.left.paint_if(tag, frame, rect)
        || self.right.paint_if(tag, frame, rect);
}
```

Run the included examples:

```bash
cargo run --example terminal
cargo run --example split_terminals
```

## Feature Flags

| Feature | Default | Description |
| --- | --- | --- |
| `pty` | Yes | Local pseudo-terminal spawning via `portable-pty` with bounded backpressure queue and coalesced `cpui::Waker`. |
| `kitty-graphics` | Yes | Inline Kitty Graphics Protocol (`APC G`) with PNG/RGB/RGBA decoding and bounded LRU texture cache across all 3 z-layers. |
| `serde` | No | Optional `serde::Serialize` / `serde::Deserialize` derives on `TerminalConfig`, `TerminalTheme`, `ThemeSource`, `TerminalThemeName`, `Rgb`, `CursorStyle`, and `OptionAsAlt`. |

Build headless / remote-only (SSH, WebSocket, embedded log viewer) with minimal dependencies:

```toml
cpui-ghostty = { version = "0.2.0", default-features = false }
```

## Measured Performance & Memory

Measured on Apple Silicon (`cargo test --release --test perf -- --nocapture` and `cargo test --test zero_alloc`):

| Metric | Measured Result |
| --- | --- |
| VT 2 MiB TrueColor ANSI stream throughput | **340 MB/s** (`5.9 ms` for 2 MiB, 10,030 rows) |
| 125×37 CPUI Offscreen 1-row partial frame | **570 µs avg / 646 µs p95** (`97.3%` row cache hit) |
| 125×37 CPUI Offscreen 1-line scrolling frame | **290 µs avg / 466 µs p95** (`94.6%` row cache hit) |
| 125×37 retained `ViewportBuffer` heap memory | **15.8 KiB** |
| 10k scrollback full-text search | **7.6 ms** (20/20 matches) |
| 10k scrollback CRC binary snapshot encode / restore | **591 µs** (402 KiB) / **1.36 ms** |
| Steady-state idle frames (16 frames, `CountingAllocator`) | **0 heap allocations**, **0.0 damaged pixels** |
| Steady-state incremental redraw frames (16 frames, `CountingAllocator`) | **0 heap allocations** |

## Architecture

- [`src/engine.rs`](src/engine.rs): `GhosttyEngine` wrapping `ghostty-vt` with 2-pass reusable `ViewportBuffer` slot pool, DEC 2026 synchronized hold capture, bounded LRU Kitty Graphics cache, OSC 8/52/133, search, selection, link detection, and CRC binary snapshots.
- [`src/render.rs`](src/render.rs): Direct zero-alloc `cpui::Frame` renderer with inline ligature probe cache, pixel-exact Block Elements & Powerline vector geometry, 5 underline styles, WCAG 2.1 contrast adjustment, inverted-ink cursor, inline IME preedit, scrollbar, and 3-layer Kitty image compositing.
- [`src/widget.rs`](src/widget.rs): `Terminal` CPUI widget built on a single `Ui::custom_area(...).opaque().revision(rev)` node with native focus/Tab capture/IME (`Ui::set_ime_caret`)/AccessKit, live `Ui::font_system()` metrics, and native `Ui::request_repaint_after` scheduling (0% CPU and zero extra timer threads when idle).
- [`src/input.rs`](src/input.rs): `cpui::Input` → `ghostty-vt` key/paste/file-drop translator with `Ctrl+Space` synthetic-space deduplication and platform copy/paste shortcuts.
- [`src/pty.rs`](src/pty.rs): Bounded `256 KiB` backpressured `PtySession` with 128 KiB stack worker threads, `xterm-ghostty` terminfo setup, and coalesced `cpui::Waker`.
- [`src/theme.rs`](src/theme.rs) & [`src/config.rs`](src/config.rs): Theme presets, `cpui::Theme` adapter, WCAG 2.1 contrast helpers, and low-memory `TerminalConfig`.
