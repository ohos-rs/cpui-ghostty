//! End-to-end integration tests for `cpui-ghostty` driven through CPUI's `Context` & `Offscreen`.

use std::path::PathBuf;

use cpui::{App, Context, Frame, Key, Offscreen, Rect, Shortcut, Theme, Ui};
use cpui_ghostty::prelude::*;

struct SingleTerminalApp {
    terminal: Terminal,
    last_title: Option<String>,
    last_pwd: Option<String>,
    last_bell: bool,
    last_clipboard_write: Option<String>,
    last_clipboard_read: Option<String>,
    last_notification: Option<(String, String)>,
    last_progress: Option<(ProgressState, Option<u8>)>,
    last_link_clicked: Option<DetectedLink>,
    last_outbound: Vec<u8>,
    last_rect: Rect,
    last_focused: bool,
    with_sibling_button: bool,
}

impl SingleTerminalApp {
    fn new(config: TerminalConfig) -> Self {
        Self {
            terminal: Terminal::new(config).with_tag(7),
            last_title: None,
            last_pwd: None,
            last_bell: false,
            last_clipboard_write: None,
            last_clipboard_read: None,
            last_notification: None,
            last_progress: None,
            last_link_clicked: None,
            last_outbound: Vec::new(),
            last_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            last_focused: false,
            with_sibling_button: false,
        }
    }
}

impl App for SingleTerminalApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        ui.column().fill().children(|ui| {
            if self.with_sibling_button {
                let _ = ui.button("Sibling");
            }
            let resp = self.terminal.show(ui);
            self.last_rect = resp.rect();
            self.last_focused = resp.focused;
            if let Some(t) = resp.title_changed {
                self.last_title = Some(t.to_owned());
            }
            if let Some(p) = resp.pwd_changed {
                self.last_pwd = Some(p.to_owned());
            }
            self.last_bell |= resp.bell;
            if let Some(c) = resp.clipboard_write {
                self.last_clipboard_write = Some(c.to_owned());
            }
            if let Some(loc) = resp.clipboard_read {
                self.last_clipboard_read = Some(loc.to_owned());
            }
            if let Some((t, b)) = resp.notification {
                self.last_notification = Some((t.to_owned(), b.to_owned()));
            }
            if let Some(prog) = resp.progress {
                self.last_progress = Some(prog);
            }
            if let Some(link) = resp.link_clicked {
                self.last_link_clicked = Some(link);
            }
            if !resp.outbound.is_empty() {
                self.last_outbound.extend_from_slice(resp.outbound);
            }
        });
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        self.terminal.paint_if(tag, frame, rect);
    }
}

fn focus_terminal(ctx: &mut Context, target: &mut Offscreen, app: &mut SingleTerminalApp) {
    let r = app.last_rect;
    ctx.input.pointer = Some((r.x + 24.0, r.y + 24.0));
    ctx.input.pressed = true;
    ctx.frame(target, app);
    ctx.input.released = true;
    ctx.frame(target, app);
}

#[test]
fn offscreen_renders_truecolor_blocks_powerline_underlines_and_skips_idle_damage() {
    let mut target = Offscreen::new(720.0, 420.0, 2.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let config = TerminalConfig::new()
        .theme_preset(TerminalThemeName::TokyoNight)
        .font_size(14.0)
        .cursor_blink(false)
        .minimum_contrast(4.5);
    let mut app = SingleTerminalApp::new(config);

    // Settle initial layout & font metrics.
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    assert!(app.terminal.engine().cols() >= 40);
    assert!(app.terminal.engine().rows() >= 10);

    // Feed rich terminal content: TrueColor, bold/italic/strikethrough/overline, curly/double/dotted/dashed
    // underlines, CJK wide text, emoji, Block Elements, Powerline separators, and ligature operators.
    app.terminal.feed(concat!(
        "\x1b[1;38;2;122;162;247mHello CPUI Ghostty\x1b[0m -> => != ===\r\n",
        "\x1b[3;4:3;58:2::247:118:142mCurly Error\x1b[0m ",
        "\x1b[4:2mDouble\x1b[0m \x1b[4:4mDotted\x1b[0m \x1b[4:5mDashed\x1b[0m ",
        "\x1b[9mStrike\x1b[0m \x1b[53mOver\x1b[0m\r\n",
        "中文宽字符 🎨🚀 \u{2588}\u{2584}\u{2591}\u{2592}\u{2593} \u{e0b0}\u{e0b1}\u{e0b4}\u{e0b6}\r\n",
    ).as_bytes());

    let out = ctx.frame(&mut target, &mut app);
    assert!(out.drawn);
    assert!(out.damaged > 0.0, "dirty terminal frame should damage screen");

    // Verify rendered pixels actually contain distinct foreground & background colors.
    let snap = target.snapshot();
    let first_pixel = snap.pixels[0];
    let non_bg_pixels = snap.pixels.iter().filter(|&&px| px != first_pixel).count();
    assert!(
        non_bg_pixels > 200,
        "expected visible rendered terminal glyphs, got only {non_bg_pixels} non-bg pixels"
    );

    // Idle frame: ZERO damage and ZERO redraw!
    let idle1 = ctx.frame(&mut target, &mut app);
    let idle2 = ctx.frame(&mut target, &mut app);
    assert_eq!(idle1.damaged, 0.0, "idle frame must declare zero damage");
    assert_eq!(idle2.damaged, 0.0, "repeated idle frame must declare zero damage");
}

#[test]
fn tab_capture_keeps_focus_and_encodes_keys_paste_ime_and_drops() {
    let mut target = Offscreen::new(640.0, 360.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut app = SingleTerminalApp::new(TerminalConfig::new().cursor_blink(false));
    app.with_sibling_button = true;

    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    focus_terminal(&mut ctx, &mut target, &mut app);
    assert!(app.last_focused, "terminal should gain focus on click");

    // Pressing Tab sends `\t` to terminal AND keeps focus on terminal (not sibling button).
    app.last_outbound.clear();
    ctx.input.shortcuts.push(Shortcut::new(Key::Tab));
    ctx.input.keys.push(Key::Tab);
    let out = ctx.frame(&mut target, &mut app);
    assert!(out.ime, "IME must stay active while terminal is focused");
    let ime_area = out.ime_area.expect("custom_area + set_ime_caret must report cursor IME area");
    assert!(
        ime_area.w > 0.0 && ime_area.w < app.last_rect.w * 0.25 && ime_area.h > 0.0,
        "IME caret area must track a single cell, got {ime_area:?} inside {:?}",
        app.last_rect
    );
    assert!(app.last_focused, "Tab capture must keep focus on terminal");
    assert_eq!(app.last_outbound, b"\t");

    // Ctrl+C sends 0x03.
    app.last_outbound.clear();
    ctx.input.shortcuts.push(Shortcut::new('c').ctrl());
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.last_outbound, b"\x03");

    // IME preedit renders cleanly without committing; commit emits UTF-8.
    app.last_outbound.clear();
    ctx.input.preedit.push_str("nihao");
    ctx.input.preedit_cursor = Some((0, 5));
    let pre = ctx.frame(&mut target, &mut app);
    assert!(pre.damaged > 0.0);
    assert!(app.last_outbound.is_empty());

    ctx.input.preedit.clear();
    ctx.input.preedit_cursor = None;
    ctx.input.text.push_str("你好");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.last_outbound, "你好".as_bytes());

    // Bracketed paste wraps pasted clipboard text.
    app.terminal.feed(b"\x1b[?2004h");
    app.last_outbound.clear();
    ctx.input.shortcuts.push(Shortcut::command('v'));
    ctx.input.text.push_str("git status");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.last_outbound, b"\x1b[200~git status\x1b[201~");

    // File drop emits shell-quoted path.
    app.last_outbound.clear();
    ctx.input.dropped.push(PathBuf::from("/tmp/my file.txt"));
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.last_outbound, b"'/tmp/my file.txt'");
}

#[test]
fn cursor_blink_uses_native_cpui_timed_wakeup_only_while_focused() {
    use std::time::{Duration, Instant};

    let mut target = Offscreen::new(640.0, 320.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut config = TerminalConfig::new().cursor_blink(true);
    config.cursor_blink_interval_ms = 500;
    let mut app = SingleTerminalApp::new(config);
    let t0 = Instant::now();

    // Unfocused terminal must not schedule any wake timer.
    ctx.input.time = Some(t0);
    let unfocused = ctx.frame(&mut target, &mut app);
    assert!(!app.last_focused);
    assert!(unfocused.wake.is_none(), "unfocused terminal must not schedule wakeups");

    // Clicking focuses the terminal and schedules a native CPUI timed wakeup for the next blink.
    let r = app.last_rect;
    ctx.input.pointer = Some((r.x + 24.0, r.y + 24.0));
    ctx.input.pressed = true;
    ctx.input.time = Some(t0 + Duration::from_millis(16));
    let _ = ctx.frame(&mut target, &mut app);
    ctx.input.released = true;
    ctx.input.time = Some(t0 + Duration::from_millis(32));
    let focused = ctx.frame(&mut target, &mut app);
    assert!(app.last_focused);
    let wake = focused.wake.expect("focused blinking terminal must schedule a CPUI timed wakeup");
    assert!(
        wake > t0 + Duration::from_millis(32) && wake <= t0 + Duration::from_millis(550),
        "blink wakeup should target the next 500ms phase flip, got {:?}",
        wake.saturating_duration_since(t0)
    );
}

#[test]
fn osc_events_links_selection_copy_search_and_prompts() {
    let mut target = Offscreen::new(720.0, 320.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let config = TerminalConfig::new()
        .cursor_blink(false)
        .clipboard_write_allowed(true)
        .clipboard_read_allowed(true);
    let mut app = SingleTerminalApp::new(config);
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }

    // Feed OSC 2 title, OSC 7 pwd, Bell, OSC 52 write + read, OSC 9;4 progress, OSC 133 prompts,
    // and URL + file path.
    app.terminal.feed(
        concat!(
            "\x1b]2;Build Shell\x07",
            "\x1b]7;file://localhost/tmp/project\x07",
            "\x07",
            "\x1b]52;c;aGVsbG8=\x07",
            "\x1b]52;c;?\x07",
            "\x1b]9;4;1;75\x07",
            "\x1b]133;A\x07$ \x1b]133;B\x07echo first\r\n",
            "\x1b]133;C\x07first-output\r\n\x1b]133;D;0\x07",
        )
        .as_bytes(),
    );

    // Push enough lines to create scrollback.
    for i in 0..30 {
        app.terminal.feed(format!("log line {i:02} with NEEDLE token\r\n").as_bytes());
    }
    app.terminal.feed(
        concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07see https://cpui.io/docs and src/engine.rs:42:5\r\n",
            "\x1b]133;C\x07second-output\r\n\x1b]133;D;0\x07",
        )
        .as_bytes(),
    );

    let out = ctx.frame(&mut target, &mut app);
    assert_eq!(app.last_title.as_deref(), Some("Build Shell"));
    assert!(app.last_pwd.as_deref().unwrap_or("").contains("/tmp/project"));
    assert!(app.last_bell);
    assert_eq!(app.last_clipboard_write.as_deref(), Some("hello"));
    assert_eq!(out.clipboard.as_deref(), Some("hello"));
    assert_eq!(app.last_clipboard_read.as_deref(), Some("c"));
    assert_eq!(app.last_progress, Some((ProgressState::Set, Some(75))));

    // Auto URL and file path detection.
    let screen = app.terminal.engine().screen_text();
    let link_row =
        screen.lines().position(|l| l.contains("https://cpui.io/docs")).expect("link row visible")
            as u16;
    let line_str = screen.lines().nth(usize::from(link_row)).unwrap();
    let url_col = line_str.find("https://").unwrap() as u16;
    let file_col = line_str.find("src/engine.rs").unwrap() as u16;

    let url_link = app.terminal.engine().detect_link_at(url_col + 3, link_row);
    assert_eq!(url_link.as_ref().map(|l| l.url.as_str()), Some("https://cpui.io/docs"));
    assert_eq!(url_link.as_ref().map(|l| l.kind), Some(DetectedLinkKind::Url));

    let file_link = app.terminal.engine().detect_link_at(file_col + 2, link_row);
    assert_eq!(file_link.as_ref().map(|l| l.url.as_str()), Some("src/engine.rs:42:5"));
    assert_eq!(file_link.as_ref().map(|l| l.kind), Some(DetectedLinkKind::FilePath));

    // Search across scrollback.
    let (matches, active) = app.terminal.search("NEEDLE");
    assert_eq!(matches, 30);
    assert!(active.is_some());
    assert!(app.terminal.find_next().is_some());
    assert!(app.terminal.find_prev().is_some());
    app.terminal.clear_search();

    // Prompt jump into scrollback and back.
    assert!(app.terminal.jump_to_prev_prompt());
    assert!(!app.terminal.scrollbar().at_bottom());
    let _ = app.terminal.jump_to_next_prompt();
    app.terminal.scroll_to_bottom();
    assert!(app.terminal.scrollbar().at_bottom());

    // Selection + Copy via shortcut.
    focus_terminal(&mut ctx, &mut target, &mut app);
    app.terminal.select_all();
    assert!(app.terminal.selection_text().unwrap().contains("second-output"));

    let copy_shortcut = if cfg!(target_vendor = "apple") {
        Shortcut::command('c')
    } else {
        Shortcut::new('c').ctrl().shift()
    };
    ctx.input.shortcuts.push(copy_shortcut);
    let copy_out = ctx.frame(&mut target, &mut app);
    assert!(copy_out.clipboard.as_deref().is_some_and(|s| s.contains("second-output")));
}

#[test]
fn dec_2026_sync_output_and_snapshot_roundtrip() {
    let mut eng = GhosttyEngine::new(&TerminalConfig::new(), TerminalTheme::default());
    let _ = eng.feed_vec(b"committed-frame\r\n");
    assert!(eng.sync_viewport());
    let rev_before = eng.viewport().revision;

    // Enter DEC 2026 synchronized output hold and write partial update.
    let events = eng.feed_vec(b"\x1b[?2026h\x1b[2J\x1b[Hpartial-tearing");
    assert!(events.contains(&TerminalEvent::RenderHold(true)));
    assert!(eng.is_render_held());

    // Viewport must stay frozen while held (no mid-frame tear).
    let changed = eng.sync_viewport();
    assert!(!changed || eng.viewport().revision == rev_before);

    // Exit DEC 2026 hold -> new frame commits cleanly.
    let events = eng.feed_vec(b"\x1b[?2026l");
    assert!(events.contains(&TerminalEvent::RenderHold(false)));
    assert!(!eng.is_render_held());
    assert!(eng.sync_viewport());
    assert!(eng.screen_text().contains("partial-tearing"));

    // Snapshot encode & restore roundtrip.
    let snap = eng.snapshot();
    assert!(!snap.is_empty());
    eng.reset();
    assert!(!eng.screen_text().contains("partial-tearing"));
    assert!(eng.restore_snapshot(&snap));
    assert!(eng.screen_text().contains("partial-tearing"));
}

#[cfg(feature = "kitty-graphics")]
#[test]
fn kitty_inline_image_renders_into_cpui_framebuffer() {
    let mut target = Offscreen::new(400.0, 240.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut app = SingleTerminalApp::new(TerminalConfig::new().cursor_blink(false));
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }

    // Inject a solid bright magenta 8x8 RGBA image on top of the terminal.
    let rgba = [255u8, 0, 255, 255].repeat(8 * 8);
    let id = app.terminal.engine_mut().inject_inline_image_rgba(
        2,
        1,
        8,
        4,
        8,
        8,
        rgba,
        ImageLayerKind::AboveText,
        1,
    );
    assert!(id > 0);
    assert_eq!(app.terminal.engine().kitty_image_count(), 1);

    let out = ctx.frame(&mut target, &mut app);
    assert!(out.drawn);
    let snap = target.snapshot();
    let magenta_pixels = snap
        .pixels
        .iter()
        .filter(|&&px| {
            let r = (px >> 16) & 0xff;
            let g = (px >> 8) & 0xff;
            let b = px & 0xff;
            r > 240 && g < 15 && b > 240
        })
        .count();
    assert!(
        magenta_pixels > 100,
        "expected injected Kitty RGBA image pixels in CPUI framebuffer, got {magenta_pixels}"
    );
}

#[cfg(all(feature = "pty", unix))]
#[test]
fn pty_roundtrip_with_coalesced_waker() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let wake_count = Arc::new(AtomicUsize::new(0));
    let wake_counter = Arc::clone(&wake_count);
    let waker = cpui::Waker::new(move || {
        wake_counter.fetch_add(1, Ordering::Relaxed);
    });

    let pty = PtySession::spawn(
        &PtyConfig::command("/bin/sh")
            .args(["-c", "printf 'READY\\n'; read line; printf 'ECHO:%s\\n' \"$line\""])
            .size(80, 24),
    )
    .expect("spawn /bin/sh PTY");
    pty.set_waker(waker);

    let mut eng = GhosttyEngine::new(&TerminalConfig::new(), TerminalTheme::default());
    let mut rx_buf = Vec::new();
    let mut events = Vec::new();
    let mut sent = false;
    let deadline = Instant::now() + Duration::from_secs(5);

    while Instant::now() < deadline {
        if pty.drain_into(&mut rx_buf) {
            eng.feed(&rx_buf, &mut events);
            let text = eng.screen_text();
            if !sent && text.contains("READY") {
                sent = true;
                pty.write(b"cpui-ghostty\n");
            }
            if text.contains("ECHO:cpui-ghostty") {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let final_text = eng.screen_text();
    assert!(
        final_text.contains("READY") && final_text.contains("ECHO:cpui-ghostty"),
        "unexpected PTY output: {final_text:?}"
    );
    assert!(wake_count.load(Ordering::Relaxed) >= 1, "PTY reader should wake CPUI via Waker");
}

#[test]
fn dec_2026_timeout_dec_2031_theme_report_and_dec_2048_in_band_resize() {
    use std::time::{Duration, Instant};

    let mut target = Offscreen::new(640.0, 360.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let config = TerminalConfig::new()
        .theme_preset(TerminalThemeName::Auto)
        .cursor_blink(false)
        .sync_output_timeout_ms(1_000);
    let mut app = SingleTerminalApp::new(config);
    let t0 = Instant::now();
    ctx.input.time = Some(t0);
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }

    // 1. DEC 2026 stalled hold automatically releases once sync_output_timeout_ms elapses.
    app.terminal.feed(b"before-hold\r\n");
    ctx.input.time = Some(t0 + Duration::from_millis(10));
    ctx.frame(&mut target, &mut app);

    app.terminal.feed(b"\x1b[?2026h\x1b[2J\x1b[Hstalled-frame");
    assert!(app.terminal.engine().is_render_held());

    // At +500 ms: still held (viewport remains frozen).
    ctx.input.time = Some(t0 + Duration::from_millis(500));
    ctx.frame(&mut target, &mut app);
    assert!(app.terminal.engine().is_render_held());

    // At +1600 ms (> 1000 ms after hold start at +500 ms): hold automatically releases!
    ctx.input.time = Some(t0 + Duration::from_millis(1_600));
    ctx.frame(&mut target, &mut app);
    assert!(!app.terminal.engine().is_render_held());
    assert!(app.terminal.engine().screen_text().contains("stalled-frame"));

    // 2. DEC 2031 unsolicited dark/light color scheme report on theme polarity flip.
    app.terminal.feed(b"\x1b[?2031h");
    assert!(app.terminal.engine().is_color_scheme_reporting());
    app.last_outbound.clear();
    ctx.set_theme(Theme::light());
    // Step through CPUI's smooth theme cross-fade until light polarity takes effect.
    for step in 1..=15u64 {
        ctx.input.time = Some(t0 + Duration::from_millis(1_600 + step * 25));
        ctx.frame(&mut target, &mut app);
    }
    assert_eq!(
        app.last_outbound, b"\x1b[?997;2n",
        "switching dark->light with DEC 2031 enabled must emit light scheme report"
    );

    app.last_outbound.clear();
    app.terminal.set_theme_preset(TerminalThemeName::TokyoNight, true);
    ctx.input.time = Some(t0 + Duration::from_millis(2_100));
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.last_outbound, b"\x1b[?997;1n",
        "switching light->dark with DEC 2031 enabled must emit dark scheme report"
    );

    // 3. DEC 2048 in-band resize report emitted immediately when terminal bounds change.
    app.terminal.feed(b"\x1b[?2048h");
    assert!(app.terminal.engine().is_in_band_resize());
    app.last_outbound.clear();
    let mut larger = Offscreen::new(920.0, 520.0, 1.0).unwrap();
    ctx.input.time = Some(t0 + Duration::from_millis(2_200));
    ctx.frame(&mut larger, &mut app);
    let report = String::from_utf8_lossy(&app.last_outbound);
    assert!(
        report.contains("\x1b[48;"),
        "expected DEC 2048 in-band resize sequence (CSI 48;...t), got {report:?}"
    );
}

#[test]
fn selection_output_formatting_continuation_compression_and_progressive_snapshot() {
    let config = TerminalConfig::new()
        .initial_size(80, 20)
        .scrollback_lines(2_000)
        .semantic_prompt_line_selection(true);
    let mut eng = GhosttyEngine::new(&config, TerminalTheme::default());
    let mut events = Vec::new();

    // Feed styled OSC 133 prompt + command + multi-line output.
    eng.feed(
        concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07cargo test --all\r\n",
            "\x1b]133;C\x07\x1b[32mPASS\x1b[0m unit::alpha\r\n",
            "\x1b[32mPASS\x1b[0m unit::beta\r\n",
            "\x1b]133;D;0\x07",
            "\x1b]133;A\x07$ ",
        )
        .as_bytes(),
        &mut events,
    );
    assert!(eng.sync_viewport());
    assert!(eng.is_cursor_at_prompt(), "cursor inside OSC 133;A prompt should be detected");

    // 1. Semantic-prompt-bounded line selection skips `$ ` when clicking on the command text.
    eng.select_line_at(4, 0);
    let line_sel = eng.selection_text().expect("line selection");
    assert_eq!(line_sel.trim(), "cargo test --all");

    // 2. Command output selection selects the entire OSC 133;C..D output block.
    assert!(eng.select_output(2, 1));
    let output_sel = eng.selection_text().expect("output selection");
    assert!(output_sel.contains("unit::alpha") && output_sel.contains("unit::beta"));
    assert!(!output_sel.contains("cargo test"));

    // 3. Word drag selection across two words & rectangular selection.
    eng.select_word_drag(0, 1, 13, 1);
    let word_drag = eng.selection_text().expect("word drag selection");
    assert!(word_drag.contains("PASS") && word_drag.contains("unit::alpha"));

    eng.select_range(0, 1, 3, 2, true);
    let rect_sel = eng.selection_text().expect("rectangular selection");
    assert_eq!(rect_sel, "PASS\nPASS");

    // 4. Formatter outputs Plain, VT (with SGR escapes), and HTML.
    let vt_sel = eng.format_selection(FormatKind::Vt, true).expect("VT formatted selection");
    assert!(vt_sel.contains("\x1b["), "VT format should preserve ANSI escapes: {vt_sel:?}");
    let html_screen = eng.format_screen(FormatKind::Html, false);
    assert!(
        html_screen.contains('<') && html_screen.contains("unit::alpha"),
        "HTML format should emit markup: {html_screen:?}"
    );
    let vt_screen = eng.format_screen(FormatKind::Vt, false);
    assert!(vt_screen.contains("\x1b[") && vt_screen.contains("unit::beta"));

    // 5. Mid-sequence continuation state tracking.
    assert!(eng.is_vt_ground());
    eng.feed(b"\x1b[38;2;12", &mut events);
    assert!(!eng.is_vt_ground(), "incomplete CSI sequence should leave ground state");
    assert!(!eng.continuation().is_empty(), "continuation bytes must capture unfinished sequence");
    eng.feed(b";34;56m", &mut events);
    assert!(eng.is_vt_ground(), "completed CSI sequence should return to ground");

    // 6. Arbitrary DEC mode get/set + build info.
    assert!(!eng.dec_mode(1004));
    assert!(eng.set_dec_mode(1004, true));
    assert!(eng.is_focus_reporting());
    assert!(eng.set_dec_mode(2027, false));
    assert!(!eng.is_grapheme_cluster_mode());
    assert!(eng.set_dec_mode(2027, true));
    assert!(eng.is_grapheme_cluster_mode());
    let info = cpui_ghostty::vt_build_info();
    assert!(!info.version.is_empty());

    // 7. Native scrollback compression + progressive multi-page snapshot restore.
    for i in 0..1_500 {
        eng.feed(
            format!("scrollback history line {i:04} with extra padding text\r\n").as_bytes(),
            &mut events,
        );
    }
    let comp_inc = eng.compress(CompressionMode::Incremental);
    let comp_full = eng.compress(CompressionMode::Full);
    assert!(matches!(
        comp_inc,
        CompressionResult::Complete | CompressionResult::Pending | CompressionResult::Unsupported
    ));
    assert!(matches!(comp_full, CompressionResult::Complete | CompressionResult::Unsupported));

    let snap = eng.snapshot();
    let mut restored = GhosttyEngine::new(&config, TerminalTheme::default());
    let mut progress_calls = 0usize;
    assert!(restored.restore_snapshot_with_progress(&snap, |_rows, _total| {
        progress_calls += 1;
    }));
    assert!(progress_calls >= 1, "progressive snapshot restore should emit page progress");
    assert!(restored.screen_text().contains("scrollback history line 1499"));
}

#[cfg(feature = "kitty-graphics")]
#[test]
fn kitty_graphics_storage_policy_and_animation_tick() {
    let config = TerminalConfig::new()
        .kitty_storage_limit_bytes(4 * 1024 * 1024)
        .kitty_local_transfers(false, false);
    let mut eng = GhosttyEngine::new(&config, TerminalTheme::default());
    assert_eq!(eng.kitty_storage_limit(), 4 * 1024 * 1024);
    assert!(!eng.has_native_kitty_graphics());
    assert_eq!(eng.tick_kitty_animations(100), None);

    // Upload a tiny 1x1 RGBA image via native Kitty Graphics APC sequence (`a=T,f=32,s=1,v=1`).
    // Base64 of [255, 0, 0, 255] = "/wAA/w==".
    let mut events = Vec::new();
    eng.feed(b"\x1b_Ga=T,f=32,s=1,v=1,i=42;/wAA/w==\x1b\\", &mut events);
    assert!(eng.has_native_kitty_graphics());
    assert!(eng.sync_viewport());
    assert_eq!(eng.viewport().images.len(), 1);
    assert_eq!(eng.tick_kitty_animations(200), None);

    // Setting storage limit to 0 disables Kitty Graphics storage and evicts stored images.
    eng.set_kitty_storage_limit(0);
    assert_eq!(eng.kitty_storage_limit(), 0);
    assert!(eng.sync_viewport());
    assert!(eng.viewport().images.is_empty());
}

#[test]
fn ghostty_config_parsing_file_includes_adaptive_theme_and_hot_reload() {
    use std::time::{Duration, Instant};

    // 1. Parse full Ghostty config syntax including adaptive dark/light theme + inline overrides.
    let cfg = TerminalConfig::from_ghostty_str(
        r#"
        # Adaptive dark/light Ghostty theme with inline overrides
        theme = dark:Tokyo Night,light:Tokyo Night Day
        cursor-text = #00ffff
        selection-foreground = #00ff00
        palette = 2=#112233
        font-size = 15.5
        adjust-cell-height = 15%
        window-padding-x = 12, 8
        cursor-style = bar
        cursor-style-blink = false
        minimum-contrast = 4.5
        bold-is-bright = false
        font-feature = -liga
        macos-option-as-alt = left
        scrollback-limit = 1536000
        clipboard-write = deny
        clipboard-read = allow
        title-report = true
        enquiry-response = ghostty-cpui
        image-storage-limit = 8388608
        scroll-to-bottom = no-keystroke
        mouse-scroll-multiplier = 2.0
        "#,
    );

    assert!((cfg.font_size - 15.5).abs() < 1e-4);
    assert!((cfg.line_height - 1.15).abs() < 1e-4);
    assert!((cfg.padding - 12.0).abs() < 1e-4);
    assert_eq!(cfg.cursor_style, CursorStyle::Bar);
    assert!(!cfg.cursor_blink);
    assert!((cfg.minimum_contrast - 4.5).abs() < 1e-4);
    assert!(!cfg.bold_is_bright);
    assert!(!cfg.ligatures);
    assert_eq!(cfg.option_as_alt, OptionAsAlt::Left);
    assert_eq!(cfg.scrollback_max_bytes, Some(1_536_000));
    assert_eq!(cfg.scrollback_lines, 1_000);
    assert!(!cfg.clipboard_write_allowed);
    assert!(cfg.clipboard_read_allowed);
    assert!(cfg.title_report);
    assert_eq!(cfg.enquiry_response.as_deref(), Some(b"ghostty-cpui".as_slice()));
    assert_eq!(cfg.kitty_storage_limit_bytes, 8_388_608);
    assert!(!cfg.scroll_to_bottom_on_input);
    assert!((cfg.scroll_lines_per_notch - 6.0).abs() < 1e-4);

    match &cfg.theme {
        ThemeSource::Adaptive { light, dark } => {
            assert_eq!(dark.background, Rgb(0x1a, 0x1b, 0x26));
            assert_eq!(light.background, Rgb(0xe1, 0xe2, 0xe7));
            assert_eq!(dark.cursor_text, Some(Rgb(0x00, 0xff, 0xff)));
            assert_eq!(light.cursor_text, Some(Rgb(0x00, 0xff, 0xff)));
            assert_eq!(dark.selection_fg, Some(Rgb(0x00, 0xff, 0x00)));
            assert_eq!(light.palette[2], Rgb(0x11, 0x22, 0x33));
        }
        other => panic!("expected ThemeSource::Adaptive, got {other:?}"),
    }

    // 2. Load from disk with `config-file` includes (optional missing file + local custom theme).
    let tmp = std::env::temp_dir().join(format!(
        "cpui-ghostty-cfg-test-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    let themes_dir = tmp.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    std::fs::write(
        themes_dir.join("MyCustom"),
        "background = #101820\nforeground = #f2aa4c\ncursor-text = #101820\n",
    )
    .unwrap();
    std::fs::write(tmp.join("extra.conf"), "font-size = 17\n").unwrap();
    let main_cfg = tmp.join("config");
    std::fs::write(
        &main_cfg,
        "theme = MyCustom\nconfig-file = ?does-not-exist.conf\nconfig-file = extra.conf\n",
    )
    .unwrap();

    let from_file = TerminalConfig::from_ghostty_file(&main_cfg).unwrap();
    assert!((from_file.font_size - 17.0).abs() < 1e-4);
    match &from_file.theme {
        ThemeSource::Custom(theme) => {
            assert_eq!(theme.background, Rgb(0x10, 0x18, 0x20));
            assert_eq!(theme.foreground, Rgb(0xf2, 0xaa, 0x4c));
            assert_eq!(theme.cursor_text, Some(Rgb(0x10, 0x18, 0x20)));
        }
        other => panic!("expected ThemeSource::Custom loaded from themes/MyCustom, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&tmp);

    // 3. Adaptive theme switches automatically with CPUI Theme polarity + emits DEC 2031,
    //    and `Terminal::apply_ghostty_config_str` hot-reloads settings live.
    let mut target = Offscreen::new(640.0, 360.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut app = SingleTerminalApp::new(cfg);
    let t0 = Instant::now();
    ctx.input.time = Some(t0);
    for i in 0..3u64 {
        ctx.input.time = Some(t0 + Duration::from_millis(i * 16));
        ctx.frame(&mut target, &mut app);
    }
    assert_eq!(app.terminal.theme().background, Rgb(0x1a, 0x1b, 0x26));

    app.terminal.feed(b"\x1b[?2031h");
    app.last_outbound.clear();
    ctx.set_theme(Theme::light());
    for step in 1..=15u64 {
        ctx.input.time = Some(t0 + Duration::from_millis(50 + step * 25));
        ctx.frame(&mut target, &mut app);
    }
    assert_eq!(app.terminal.theme().background, Rgb(0xe1, 0xe2, 0xe7));
    assert_eq!(app.last_outbound, b"\x1b[?997;2n");

    // Hot-reload via Ghostty config string: switch to Dracula (dark), font-size 13, block cursor.
    app.last_outbound.clear();
    app.terminal.apply_ghostty_config_str(
        "theme = Dracula\nfont-size = 13\ncursor-style = block\nmacos-option-as-alt = right\n",
    );
    ctx.input.time = Some(t0 + Duration::from_millis(600));
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.terminal.theme().background, Rgb(0x28, 0x2a, 0x36));
    assert!((app.terminal.config().font_size - 13.0).abs() < 1e-4);
    assert_eq!(app.terminal.config().cursor_style, CursorStyle::Block);
    assert_eq!(app.terminal.config().option_as_alt, OptionAsAlt::Right);
    assert_eq!(app.last_outbound, b"\x1b[?997;1n");
}

#[test]
fn offscreen_renders_selection_fg_and_cursor_text() {
    let base_theme = TerminalTheme::from_name(TerminalThemeName::TokyoNight, true)
        .with_background(Rgb(0x10, 0x10, 0x18))
        .with_foreground(Rgb(0xe8, 0xe8, 0xe8))
        .with_cursor(Rgb(0x20, 0x20, 0x20))
        .with_cursor_text(None)
        .with_selection_bg(Rgb(0x22, 0x22, 0x44))
        .with_selection_fg(None);

    let config = TerminalConfig::new()
        .custom_theme(base_theme.clone())
        .font_size(16.0)
        .cursor_style(CursorStyle::Block)
        .cursor_blink(false)
        .minimum_contrast(1.0);

    let mut target = Offscreen::new(480.0, 200.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut app = SingleTerminalApp::new(config);

    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    focus_terminal(&mut ctx, &mut target, &mut app);

    // Write ASCII + wide CJK text, then place the focused block cursor directly on `M`.
    app.terminal.feed("MMMMMM 中文字体\x1b[1;1H".as_bytes());
    app.terminal.engine_mut().select_range(2, 0, 12, 0, false);
    ctx.frame(&mut target, &mut app);
    let baseline = target.snapshot().pixels.clone();

    // Enable bright green `selection_fg` and verify pixels change where text is selected.
    app.terminal
        .set_custom_theme(base_theme.clone().with_selection_fg(Some(Rgb(0x00, 0xff, 0x00))));
    ctx.frame(&mut target, &mut app);
    let with_sel_fg = target.snapshot().pixels.clone();
    let sel_diff = baseline.iter().zip(&with_sel_fg).filter(|(a, b)| a != b).count();
    assert!(
        sel_diff > 20,
        "enabling TerminalTheme::selection_fg must visibly recolor selected glyph pixels (diff={sel_diff})"
    );

    // Enable bright cyan `cursor_text` and verify pixels inside the focused block cursor change.
    app.terminal.set_custom_theme(
        base_theme
            .with_selection_fg(Some(Rgb(0x00, 0xff, 0x00)))
            .with_cursor_text(Some(Rgb(0x00, 0xff, 0xff))),
    );
    ctx.frame(&mut target, &mut app);
    let with_cursor_text = target.snapshot().pixels.clone();
    let cursor_diff = with_sel_fg.iter().zip(&with_cursor_text).filter(|(a, b)| a != b).count();
    assert!(
        cursor_diff > 5,
        "enabling TerminalTheme::cursor_text must visibly recolor the glyph under the block cursor (diff={cursor_diff})"
    );
}

#[test]
fn vector_box_drawing_braille_visual_bell_opacity_and_file_hover() {
    use std::time::{Duration, Instant};

    let config = TerminalConfig::new()
        .theme_preset(TerminalThemeName::TokyoNight)
        .font_size(14.0)
        .cursor_blink(false)
        .visual_bell(true)
        .unfocused_opacity(0.6)
        .padding_xy(12.0, 8.0);
    let mut target = Offscreen::new(640.0, 320.0, 2.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut app = SingleTerminalApp::new(config);
    let t0 = Instant::now();
    ctx.input.time = Some(t0);

    for i in 0..3u64 {
        ctx.input.time = Some(t0 + Duration::from_millis(i * 16));
        ctx.frame(&mut target, &mut app);
    }
    focus_terminal(&mut ctx, &mut target, &mut app);

    // Render all Box Drawing styles (light, heavy, double, dashed, rounded, diagonal) + Braille.
    app.terminal.feed(
        concat!(
            "╭───┬───╮ ╔═══╦═══╗ ┏━━━┳━━━┓\r\n",
            "│ ╱ │ ╲ │ ║ ╳ ║ ┄ ║ ┃ ┅ ┃ ┆ ┃\r\n",
            "╰───┴───╯ ╚═══╩═══╝ ┗━━━┻━━━┛\r\n",
            "Braille: ⠀⠁⠂⠃⠄⠅⠆⠇⣿\r\n",
        )
        .as_bytes(),
    );
    ctx.input.time = Some(t0 + Duration::from_millis(80));
    let out = ctx.frame(&mut target, &mut app);
    assert!(out.drawn);
    let focused_baseline = target.snapshot().pixels.clone();
    let bg_px = focused_baseline[0];
    let non_bg = focused_baseline.iter().filter(|&&p| p != bg_px).count();
    assert!(non_bg > 300, "box drawing & braille glyphs must visibly paint (non_bg={non_bg})");

    // Idle frame stays zero-damage.
    ctx.input.time = Some(t0 + Duration::from_millis(96));
    assert_eq!(ctx.frame(&mut target, &mut app).damaged, 0.0);

    // Trigger visual bell via BEL (0x07): pixels must visibly brighten, then settle back after decay.
    app.terminal.feed(b"\x07");
    ctx.input.time = Some(t0 + Duration::from_millis(112));
    ctx.frame(&mut target, &mut app);
    let during_bell = target.snapshot().pixels.clone();
    let bell_diff = focused_baseline.iter().zip(&during_bell).filter(|(a, b)| a != b).count();
    assert!(bell_diff > 1_000, "visual bell must tint framebuffer (diff={bell_diff})");

    // Advance past bell duration (140 ms): pixels return cleanly to baseline.
    ctx.input.time = Some(t0 + Duration::from_millis(400));
    ctx.frame(&mut target, &mut app);
    let after_bell = target.snapshot().pixels.clone();
    assert_eq!(
        after_bell, focused_baseline,
        "framebuffer should recover cleanly after visual bell"
    );

    // File-hover drop highlight draws an accent frame around the terminal rect.
    let r = app.last_rect;
    ctx.input.pointer = Some((r.x + 20.0, r.y + 20.0));
    ctx.input.file_hover = true;
    ctx.input.time = Some(t0 + Duration::from_millis(420));
    ctx.frame(&mut target, &mut app);
    let with_hover = target.snapshot().pixels.clone();
    let hover_diff = focused_baseline.iter().zip(&with_hover).filter(|(a, b)| a != b).count();
    assert!(hover_diff > 50, "file_hover must render a drop-target border (diff={hover_diff})");
    ctx.input.file_hover = false;

    // Translucent background_opacity renders cleanly without opaque-fast-path issues.
    let mut trans_app = SingleTerminalApp::new(
        TerminalConfig::new().background_opacity(0.65).cursor_opacity(0.8).cursor_blink(false),
    );
    ctx.frame(&mut target, &mut trans_app);
    trans_app.terminal.feed(b"Translucent surface\r\n");
    let trans_out = ctx.frame(&mut target, &mut trans_app);
    assert!(trans_out.drawn);
}

#[test]
fn native_gesture_autoscroll_shift_click_copy_on_select_click_to_move_and_hscroll() {
    use std::time::{Duration, Instant};

    let config = TerminalConfig::new()
        .font_size(14.0)
        .cursor_blink(false)
        .copy_on_select(CopyOnSelect::Clipboard)
        .cursor_click_to_move(true);
    let mut target = Offscreen::new(640.0, 260.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut app = SingleTerminalApp::new(config);
    let t0 = Instant::now();
    ctx.input.time = Some(t0);

    for i in 0..3u64 {
        ctx.input.time = Some(t0 + Duration::from_millis(i * 16));
        ctx.frame(&mut target, &mut app);
    }

    // Populate scrollback so edge autoscroll can scroll upward into history.
    for i in 0..80 {
        app.terminal.feed(format!("history-line-{i:03} alpha beta gamma\r\n").as_bytes());
    }
    ctx.input.time = Some(t0 + Duration::from_millis(60));
    ctx.frame(&mut target, &mut app);
    let initial_offset = app.terminal.scrollbar().offset;
    assert!(initial_offset > 30, "expected scrollback history");

    // 1. Start drag inside terminal, then drag above top edge to trigger native autoscroll.
    let r = app.last_rect;
    ctx.input.pointer = Some((r.x + 40.0, r.y + 80.0));
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.input.time = Some(t0 + Duration::from_millis(100));
    ctx.frame(&mut target, &mut app);

    ctx.input.pressed = false;
    ctx.input.pointer = Some((r.x + 20.0, r.y - 20.0));
    for step in 1..=6u64 {
        ctx.input.time = Some(t0 + Duration::from_millis(100 + step * 50));
        ctx.frame(&mut target, &mut app);
    }
    let scrolled_offset = app.terminal.scrollbar().offset;
    assert!(
        scrolled_offset < initial_offset,
        "dragging above viewport must autoscroll upward (before={initial_offset}, after={scrolled_offset})"
    );
    assert!(app.terminal.selection_text().is_some(), "drag autoscroll must maintain selection");

    // Release pointer (copy-on-select triggers cleanly).
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.input.time = Some(t0 + Duration::from_millis(450));
    ctx.frame(&mut target, &mut app);
    ctx.input.released = false;

    // 2. Shift+Click extends existing selection cleanly.
    let sel_before = app.terminal.selection_text().unwrap_or_default();
    ctx.input.shift = true;
    ctx.input.pointer = Some((r.x + 180.0, r.y + 180.0));
    ctx.input.pressed = true;
    ctx.input.time = Some(t0 + Duration::from_millis(500));
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = false;
    ctx.input.shift = false;
    let sel_after = app.terminal.selection_text().unwrap_or_default();
    assert!(!sel_after.is_empty() && sel_after != sel_before);

    // 3. `cursor-click-to-move`: single click inside an OSC 133 prompt emits arrow keys.
    app.terminal.reset();
    app.terminal.feed(b"\x1b]133;A\x07$ hello world");
    ctx.input.time = Some(t0 + Duration::from_millis(600));
    ctx.frame(&mut target, &mut app);
    assert!(app.terminal.is_cursor_at_prompt());
    let metrics = app.terminal.metrics();
    let (pad_x, pad_y) = app.terminal.config().effective_padding();
    // Cursor is at col 13 (`$ hello world`); click at col 5 (`l`) -> expect 8 Left arrows.
    let click_x = r.x + pad_x + 5.5 * metrics.cell_width;
    let click_y = r.y + pad_y + 0.5 * metrics.line_height;
    app.last_outbound.clear();
    ctx.input.pointer = Some((click_x, click_y));
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.input.time = Some(t0 + Duration::from_millis(1200));
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = false;
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.input.time = Some(t0 + Duration::from_millis(1220));
    ctx.frame(&mut target, &mut app);
    ctx.input.released = false;
    assert_eq!(
        app.last_outbound,
        b"\x1b[D".repeat(8),
        "single click inside OSC 133 prompt must emit Left arrow steps"
    );

    // 4. Horizontal wheel (`scroll_x`) encodes SGR WheelLeft / WheelRight in mouse tracking mode.
    app.terminal.feed(b"\x1b[?1000h\x1b[?1006h");
    app.last_outbound.clear();
    ctx.input.pointer = Some((r.x + 50.0, r.y + 50.0));
    ctx.input.scroll_x = 40.0;
    ctx.input.time = Some(t0 + Duration::from_millis(1300));
    ctx.frame(&mut target, &mut app);
    let hscroll = String::from_utf8_lossy(&app.last_outbound);
    assert!(
        hscroll.contains("\x1b[<67;"),
        "horizontal scroll right in SGR mouse mode must emit button 67, got {hscroll:?}"
    );
}

#[test]
fn zoom_custom_keybinds_search_bar_and_context_menu() {
    let config = TerminalConfig::from_ghostty_str(
        r#"
        font-size = 14
        keybind = ctrl+shift+z=text:CUSTOM_BIND\n
        keybind = ctrl+shift+u=esc:[5~
        keybind = ctrl+shift+x=increase_font_size:2
        "#,
    );
    let mut target = Offscreen::new(640.0, 360.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut app = SingleTerminalApp::new(config);

    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    focus_terminal(&mut ctx, &mut target, &mut app);
    app.terminal.feed(b"needle alpha\r\nother line\r\nneedle beta\r\n");
    ctx.frame(&mut target, &mut app);

    // 1. Custom text, esc, and font zoom keybinds.
    app.last_outbound.clear();
    ctx.input.shortcuts.push(Shortcut::new('z').ctrl().shift());
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.last_outbound, b"CUSTOM_BIND\n");

    app.last_outbound.clear();
    ctx.input.shortcuts.push(Shortcut::new('u').ctrl().shift());
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.last_outbound, b"\x1b[5~");

    ctx.input.shortcuts.push(Shortcut::new('x').ctrl().shift());
    ctx.frame(&mut target, &mut app);
    assert!((app.terminal.config().font_size - 16.0).abs() < 1e-4);

    // Built-in reset zoom shortcut (`Cmd+0` on Apple, `Ctrl+0` elsewhere).
    ctx.input.shortcuts.push(Shortcut::command('0'));
    ctx.frame(&mut target, &mut app);
    assert!((app.terminal.config().font_size - 14.0).abs() < 1e-4);

    // 2. Built-in floating search bar opens, renders cleanly, and closes cleanly.
    assert!(!app.terminal.is_search_open());
    app.terminal.open_search();
    assert!(app.terminal.is_search_open());
    let open_out = ctx.frame(&mut target, &mut app);
    assert!(open_out.drawn);
    app.terminal.close_search();
    assert!(!app.terminal.is_search_open());
    ctx.frame(&mut target, &mut app);

    // 3. Built-in right-click context menu opens cleanly on secondary click.
    let r = app.last_rect;
    ctx.input.pointer = Some((r.x + 40.0, r.y + 40.0));
    ctx.input.secondary = true;
    let menu_out = ctx.frame(&mut target, &mut app);
    assert!(menu_out.drawn);
}

#[test]
fn group3_vt_apis_overscan_da_xtversion_anchor_ground_and_clipboard_reply() {
    let mut cfg = TerminalConfig::new().initial_size(80, 12).scrollback_lines(500);
    cfg.render_overscan_rows = 2;
    let mut term = Terminal::new(cfg);

    // 1. Overscan keeps visible viewport exact while scrolling.
    assert_eq!(term.engine().render_overscan(), (2, 2));
    assert!(term.set_render_overscan(3, 3));
    assert_eq!(term.engine().render_overscan(), (3, 3));

    // 2. Custom XTVERSION (`CSI > q`) and DA1/DA2 (`CSI c` / `CSI > c`).
    term.set_xtversion(Some(String::from("my-cpui-term 9.9")));
    term.set_device_attributes(Some(DeviceAttributesConfig {
        primary_conformance: 65,
        primary_features: vec![22, 52],
        secondary_device_type: 65,
        secondary_firmware_version: 42,
        secondary_rom_cartridge: 0,
        tertiary_unit_id: 7,
    }));
    let mut evs = Vec::new();
    term.engine_mut().feed(b"\x1b[>q\x1b[c\x1b[>c", &mut evs);
    let replies: String = evs
        .iter()
        .filter_map(|e| match e {
            TerminalEvent::PtyWrite(b) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        })
        .collect();
    assert!(replies.contains("my-cpui-term 9.9"), "expected custom XTVERSION in {replies:?}");
    assert!(replies.contains("\x1b[?65;22;52c"), "expected custom DA1 in {replies:?}");
    assert!(replies.contains("\x1b[>65;42;0c"), "expected custom DA2 in {replies:?}");

    // 3. Terminfo name, glyph protocol toggle, and DEC mode default.
    assert!(term.set_terminfo_name(Some("xterm-256color")));
    assert!(term.set_glyph_protocol_enabled(true));
    assert!(term.set_glyph_protocol_enabled(false));
    assert!(term.set_dec_mode_default(1004, true));

    // 4. `feed_until_ground` stops cleanly at the exact byte where an in-flight sequence returns
    //    to ground state (and returns `Some(0)` if already at ground).
    assert_eq!(term.feed_until_ground(b"already-ground"), Some(0));
    term.feed(b"\x1b[31");
    assert!(!term.engine().is_vt_ground());
    let rest = b"mRED\x1b[0m";
    let stopped = term.feed_until_ground(rest);
    assert_eq!(stopped, Some(1), "must stop immediately after finishing CSI SGR with 'm'");
    assert!(term.engine().is_vt_ground());
    term.feed(&rest[stopped.unwrap()..]);
    assert!(term.engine().screen_text().contains("RED"));

    // 5. `track_viewport_cell` survives scrolling into scrollback!
    term.reset();
    term.feed(b"ANCHOR_ROW_TEXT\r\n");
    let anchor = term.track_viewport_cell(0, 0).expect("tracked grid anchor");
    assert!(anchor.is_valid());
    assert_eq!(term.resolve_anchor_viewport(&anchor), Some((0, 0)));
    for i in 0..40 {
        term.feed(format!("push-line-{i:02}\r\n").as_bytes());
    }
    assert!(anchor.is_valid());
    // Scrolled off the visible 12-row viewport, but still resolvable in absolute screen space!
    assert_eq!(term.resolve_anchor_viewport(&anchor), None);
    assert_eq!(term.resolve_anchor_screen(&anchor), Some((0, 0)));

    // 6. `reply_clipboard_read` encodes and queues OSC 52 reply directly.
    let mut target = Offscreen::new(400.0, 200.0, 1.0).unwrap();
    let mut ctx = Context::new(Theme::dark());
    let mut app = SingleTerminalApp::new(TerminalConfig::new().clipboard_read_allowed(true));
    ctx.frame(&mut target, &mut app);
    app.last_outbound.clear();
    app.terminal.reply_clipboard_read("c", "secret");
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.last_outbound, b"\x1b]52;c;c2VjcmV0\x1b\\");
}

#[cfg(feature = "serde")]
#[test]
fn serde_traits_compile_for_config_and_theme() {
    fn assert_serde<T: serde::Serialize + serde::de::DeserializeOwned>() {}

    assert_serde::<Rgb>();
    assert_serde::<TerminalThemeName>();
    assert_serde::<TerminalTheme>();
    assert_serde::<CursorStyle>();
    assert_serde::<OptionAsAlt>();
    assert_serde::<CopyOnSelect>();
    assert_serde::<KeyTriggerCode>();
    assert_serde::<KeyTrigger>();
    assert_serde::<TerminalAction>();
    assert_serde::<KeyBinding>();
    assert_serde::<ThemeSource>();
    assert_serde::<TerminalConfig>();
}
