//! Steady-state zero-allocation verification for `cpui-ghostty` inside CPUI.
//!
//! Proves that:
//! 1. Idle CPUI frames hosting a [`Terminal`] allocate **zero** heap memory.
//! 2. Steady-state incremental 1-row VT updates + `sync_viewport()` + full CPUI [`Offscreen`]
//!    painting allocate **zero** heap memory (validating the in-place `ViewportBuffer` slot pool,
//!    flat row text arena, and stack-buffered renderer).

#![allow(unsafe_code)] // Counting global allocator for zero-allocation assertions.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use cpui::{App, Context, Frame, Offscreen, Rect, Theme, Ui};
use cpui_ghostty::prelude::*;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

struct CountingAllocator;

// SAFETY: delegates directly to `System`, only incrementing a thread-local counter when enabled.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record_alloc();
        // SAFETY: upholds GlobalAlloc contract via System.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: pointer was allocated by System with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record_alloc();
        // SAFETY: upholds GlobalAlloc contract via System.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

fn record_alloc() {
    let _ = COUNTING.try_with(|on| {
        if on.get() {
            ALLOCATIONS.with(|n| n.set(n.get() + 1));
        }
    });
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

struct TerminalHost {
    terminal: Terminal,
}

impl App for TerminalHost {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let _ = self.terminal.show(ui);
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        self.terminal.paint_if(tag, frame, rect);
    }
}

#[test]
fn settled_idle_and_incremental_frames_allocate_zero_bytes() {
    let mut target = Offscreen::new(960.0, 640.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let config = TerminalConfig::new()
        .theme_preset(TerminalThemeName::TokyoNight)
        .font_size(14.0)
        .cursor_blink(false)
        .ligatures(true);
    let mut app = TerminalHost { terminal: Terminal::new(config) };

    // Settle layout & font metrics.
    for _ in 0..4 {
        ctx.frame(&mut target, &mut app);
    }

    // Warm up viewport slot pool, glyph cache, and row buffers with realistic styled lines.
    for i in 0..60 {
        app.terminal.feed(
            format!(
                "\x1b[1;32m  Compiling\x1b[0m \x1b[38;2;122;162;247mcpui-ghostty\x1b[0m line {i:03} -> => != \x1b[4:3mwave\x1b[0m \u{2588}\u{e0b0}\r\n"
            )
            .as_bytes(),
        );
    }
    // Warm up all digits 0-9 in the glyph cache on row 1.
    for tick in 0..10u8 {
        let mut msg = [0u8; 32];
        let payload = format_tick_row(&mut msg, tick);
        app.terminal.feed(payload);
        ctx.frame(&mut target, &mut app);
    }

    // Sanity check that the counting allocator works.
    ALLOCATIONS.with(|n| n.set(0));
    COUNTING.with(|on| on.set(true));
    std::hint::black_box(Box::new(42u64));
    COUNTING.with(|on| on.set(false));
    assert_eq!(ALLOCATIONS.with(Cell::get), 1);

    // 1. Idle frames: ZERO allocations and ZERO damage.
    ALLOCATIONS.with(|n| n.set(0));
    COUNTING.with(|on| on.set(true));
    for _ in 0..16 {
        let out = ctx.frame(&mut target, &mut app);
        assert!(out.drawn);
        assert_eq!(out.damaged, 0.0);
    }
    COUNTING.with(|on| on.set(false));
    let idle_allocs = ALLOCATIONS.with(Cell::get);
    assert_eq!(
        idle_allocs, 0,
        "expected 0 heap allocations across 16 idle terminal frames, got {idle_allocs}"
    );

    // 2. Incremental 1-row update + sync_viewport + full CPUI Offscreen redraw: ZERO allocations!
    let mut stack_msg = [0u8; 32];
    ALLOCATIONS.with(|n| n.set(0));
    COUNTING.with(|on| on.set(true));
    for tick in 0..16u8 {
        let payload = format_tick_row(&mut stack_msg, tick % 10);
        app.terminal.feed(payload);
        let out = ctx.frame(&mut target, &mut app);
        assert!(out.drawn);
    }
    COUNTING.with(|on| on.set(false));
    let update_allocs = ALLOCATIONS.with(Cell::get);
    assert_eq!(
        update_allocs, 0,
        "expected 0 heap allocations across 16 incremental redraw frames, got {update_allocs}"
    );
}

/// Formats `\x1b[1;1Htick 0` into a stack buffer with zero heap allocation.
fn format_tick_row(buf: &mut [u8; 32], digit: u8) -> &[u8] {
    let prefix = b"\x1b[1;1Htick ";
    buf[..prefix.len()].copy_from_slice(prefix);
    buf[prefix.len()] = b'0' + (digit % 10);
    &buf[..prefix.len() + 1]
}
