//! Performance, 120 Hz CPU frame-pacing, cache-hit, and memory-footprint benchmark suite.
//!
//! Run with:
//! ```text
//! cargo test --release --test perf -- --nocapture
//! ```

use std::time::Instant;

use cpui::{App, Context, Frame, Offscreen, Rect, Theme, Ui};
use cpui_ghostty::prelude::*;

struct PerfApp {
    terminal: Terminal,
}

impl App for PerfApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let _ = self.terminal.show(ui);
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        self.terminal.paint_if(tag, frame, rect);
    }
}

fn build_2mib_ansi_payload() -> Vec<u8> {
    let target = 2 * 1024 * 1024;
    let mut out = Vec::with_capacity(target + 256);
    let mut idx = 0usize;
    while out.len() < target {
        let r = ((idx * 37) % 256) as u8;
        let g = ((idx * 73) % 256) as u8;
        let b = ((idx * 109) % 256) as u8;
        let line = format!(
            "\x1b[1;32m   Compiling\x1b[0m \x1b[38;2;{r};{g};{b}mcpui-ghostty-crate-{idx:05}\x1b[0m v0.1.0 (/southorange/cpui-ghostty) [42/128]\r\n"
        );
        out.extend_from_slice(line.as_bytes());
        idx += 1;
    }
    out
}

fn percentile_us(samples: &mut [u128], pct: usize) -> u128 {
    samples.sort_unstable();
    let idx = ((samples.len().saturating_sub(1)) * pct) / 100;
    samples[idx]
}

#[test]
fn perf_vt_2mib_throughput() {
    let payload = build_2mib_ansi_payload();
    let total_bytes = payload.len();
    let config = TerminalConfig::new().initial_size(120, 40).scrollback_lines(10_000);
    let mut eng = GhosttyEngine::new(&config, TerminalTheme::default());
    let mut events = Vec::new();

    let start = Instant::now();
    for chunk in payload.chunks(16 * 1024) {
        eng.feed(chunk, &mut events);
        events.clear();
    }
    let _ = eng.sync_viewport();
    let elapsed = start.elapsed();

    let mb = total_bytes as f64 / (1024.0 * 1024.0);
    let mb_per_sec = mb / elapsed.as_secs_f64();
    let mem = eng.memory_usage();
    println!(
        "[perf] VT 2 MiB ANSI stream: {mb:.2} MiB in {:.2} ms => {:.1} MB/s | viewport={:.1} KiB | total_rows={}",
        elapsed.as_secs_f64() * 1000.0,
        mb_per_sec,
        mem.viewport_bytes as f64 / 1024.0,
        mem.total_rows,
    );
    assert!(mb_per_sec >= 20.0, "VT throughput dropped below 20 MB/s: {mb_per_sec:.1} MB/s");
    assert!(
        mem.viewport_bytes < 64 * 1024,
        "120x40 viewport memory should stay below 64 KiB, got {} B",
        mem.viewport_bytes
    );
}

#[test]
fn perf_120x40_incremental_slot_cache_and_cpui_frame_pacing() {
    let mut target = Offscreen::new(1024.0, 760.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let config = TerminalConfig::new()
        .theme_preset(TerminalThemeName::TokyoNight)
        .font_size(13.0)
        .cursor_blink(false);
    let mut app = PerfApp { terminal: Terminal::new(config) };

    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }

    let cols = app.terminal.engine().cols();
    let rows = app.terminal.engine().rows();
    let filler = "A".repeat(usize::from(cols));
    for _ in 0..rows {
        app.terminal.feed(format!("{filler}\r\n").as_bytes());
    }
    ctx.frame(&mut target, &mut app);

    // Measure 60 incremental 1-row partial updates + full CPUI Offscreen compositing.
    let mut partial_samples = Vec::with_capacity(60);
    let mut total_reused = 0usize;
    let mut total_rows = 0usize;

    for i in 0..60u32 {
        let t0 = Instant::now();
        app.terminal.feed(format!("\x1b[1;1H\x1b[32mstatus tick {i:04}\x1b[0m").as_bytes());
        let mem = app.terminal.memory_usage();
        total_reused += mem.last_sync_reused_rows;
        total_rows += mem.last_sync_reused_rows + mem.last_sync_extracted_rows;
        let out = ctx.frame(&mut target, &mut app);
        assert!(out.drawn);
        partial_samples.push(t0.elapsed().as_micros());
    }

    let partial_hit = (total_reused as f64 / total_rows.max(1) as f64) * 100.0;
    let partial_avg = partial_samples.iter().sum::<u128>() / partial_samples.len() as u128;
    let partial_p95 = percentile_us(&mut partial_samples, 95);

    // Move cursor back to the bottom row so all 60 frames genuinely scroll the viewport.
    app.terminal.feed(format!("\x1b[{rows};1H").as_bytes());
    ctx.frame(&mut target, &mut app);

    // Measure 60 scrolling 1-line append frames (slot pool reuses N-2 rows via RowId!).
    let mut scroll_samples = Vec::with_capacity(60);
    let mut scroll_reused = 0usize;
    let mut scroll_total = 0usize;
    for i in 0..60u32 {
        let t0 = Instant::now();
        app.terminal.feed(
            format!("\x1b[36m[{i:03}]\x1b[0m streaming build output -> result\r\n").as_bytes(),
        );
        let mem = app.terminal.memory_usage();
        scroll_reused += mem.last_sync_reused_rows;
        scroll_total += mem.last_sync_reused_rows + mem.last_sync_extracted_rows;
        let out = ctx.frame(&mut target, &mut app);
        assert!(out.drawn);
        scroll_samples.push(t0.elapsed().as_micros());
    }

    let scroll_hit = (scroll_reused as f64 / scroll_total.max(1) as f64) * 100.0;
    let scroll_avg = scroll_samples.iter().sum::<u128>() / scroll_samples.len() as u128;
    let scroll_p95 = percentile_us(&mut scroll_samples, 95);
    let mem = app.terminal.memory_usage();

    println!(
        "[perf] {cols}x{rows} CPUI Offscreen | 1-row partial avg={partial_avg} us p95={partial_p95} us (hit={partial_hit:.1}%) | 1-line scroll avg={scroll_avg} us p95={scroll_p95} us (hit={scroll_hit:.1}%) | viewport={:.1} KiB",
        mem.viewport_bytes as f64 / 1024.0
    );

    assert!(
        partial_hit >= 95.0,
        "expected >= 95% row cache hit rate on 1-row partial update, got {partial_hit:.1}%"
    );
    assert!(
        scroll_hit >= 90.0,
        "expected >= 90% slot-pool row reuse while scrolling, got {scroll_hit:.1}%"
    );
    assert!(
        partial_p95 < 16_667,
        "1-row partial CPUI frame p95 exceeded 60Hz budget: {partial_p95} us"
    );
    assert!(
        mem.viewport_bytes < 64 * 1024,
        "viewport buffer exceeded 64 KiB: {} B",
        mem.viewport_bytes
    );
}

#[test]
fn perf_10k_scrollback_search_snapshot_and_memory_shrink() {
    let config = TerminalConfig::new().initial_size(100, 30).scrollback_lines(10_000);
    let mut eng = GhosttyEngine::new(&config, TerminalTheme::default());
    let mut events = Vec::new();

    let mut batch = String::with_capacity(131_072);
    for i in 0..10_000 {
        if i % 500 == 0 {
            batch.push_str(&format!("line-{i:05} CPUI_GHOSTTY_NEEDLE payload\r\n"));
        } else {
            batch.push_str(&format!("line-{i:05} ordinary terminal log entry\r\n"));
        }
        if batch.len() >= 131_072 {
            eng.feed(batch.as_bytes(), &mut events);
            batch.clear();
        }
    }
    if !batch.is_empty() {
        eng.feed(batch.as_bytes(), &mut events);
    }

    let t_search = Instant::now();
    let (matches, _) = eng.search("CPUI_GHOSTTY_NEEDLE");
    let search_us = t_search.elapsed().as_micros();
    assert_eq!(matches, 20);

    let t_snap = Instant::now();
    let snap = eng.snapshot();
    let snap_encode_us = t_snap.elapsed().as_micros();

    let mut restored = GhosttyEngine::new(&config, TerminalTheme::default());
    let t_rest = Instant::now();
    assert!(restored.restore_snapshot(&snap));
    let snap_restore_us = t_rest.elapsed().as_micros();

    let _ = eng.sync_viewport();
    let before_shrink = eng.memory_usage();
    eng.clear_search();
    eng.shrink_to_fit();
    let after_shrink = eng.memory_usage();

    println!(
        "[perf] 10k scrollback: search={search_us} us ({matches} matches) | snapshot encode={snap_encode_us} us ({} KiB), restore={snap_restore_us} us | viewport={} B -> {} B",
        snap.len() / 1024,
        before_shrink.viewport_bytes,
        after_shrink.viewport_bytes,
    );

    assert!(search_us < 100_000, "10k search too slow: {search_us} us");
    assert!(snap_encode_us < 250_000, "snapshot encode too slow: {snap_encode_us} us");
    assert!(snap_restore_us < 250_000, "snapshot restore too slow: {snap_restore_us} us");
    assert!(after_shrink.viewport_bytes <= before_shrink.viewport_bytes);
}
