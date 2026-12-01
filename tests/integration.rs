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
