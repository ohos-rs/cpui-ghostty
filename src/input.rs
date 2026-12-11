//! Keyboard, paste, file-drop, and mouse modifier bridge between [`cpui::Input`] and
//! `libghostty-vt`.

use std::path::Path;

use cpui::{Input, Key, KeyCode, Mods, Shortcut};
use ghostty_vt::key as vt_key;

use crate::config::{KeyBinding, OptionAsAlt, TerminalAction};
use crate::engine::GhosttyEngine;

/// Local UI actions triggered by terminal shortcuts or custom [`KeyBinding`] rules rather than raw
/// PTY bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LocalAction {
    /// Copy active selection as plain text to clipboard.
    Copy,
    /// Copy active selection formatted as HTML to clipboard.
    CopyHtml,
    /// Copy active selection formatted with ANSI VT escapes to clipboard.
    CopyVt,
    /// Select all content in scrollback and active screen.
    SelectAll,
    /// Clear retained scrollback history.
    ClearScrollback,
    /// Perform full terminal reset (RIS).
    Reset,
    /// Scroll viewport by pages (`-1` = page up, `+1` = page down).
    ScrollPage(i32),
    /// Scroll viewport to the top of scrollback.
    ScrollToTop,
    /// Scroll viewport back to the live bottom.
    ScrollToBottom,
    /// Increase font size by `delta` logical pixels.
    IncreaseFontSize(f32),
    /// Decrease font size by `delta` logical pixels.
    DecreaseFontSize(f32),
    /// Reset font size back to the initial configured size.
    ResetFontSize,
    /// Jump across OSC 133 semantic prompts (`< 0` previous, `> 0` next).
    JumpToPrompt(i32),
    /// Toggle the built-in search bar (`Cmd+F` / `Ctrl+Shift+F`).
    ToggleSearch,
    /// Jump to the next search match.
    SearchNext,
    /// Jump to the previous search match.
    SearchPrev,
}

/// Result of translating one frame's [`cpui::Input`] for a focused terminal.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InputOutcome {
    /// Whether any PTY input bytes were appended to the output buffer.
    pub wrote_bytes: bool,
    /// Whether printable/pasted text was sent (signals clearing any active selection).
    pub clear_selection: bool,
    /// Whether `Tab` / `Shift+Tab` was consumed by the terminal (for focus retention).
    pub tab_captured: bool,
    /// Optional local UI action triggered by a shortcut (copy, select-all, clear, page scroll).
    pub local_action: Option<LocalAction>,
}

/// Keys claimed by the terminal area while focused so they do not leak to outer CPUI widgets.
pub const TERMINAL_KEYS: &[Key] = &[
    Key::Backspace,
    Key::Delete,
    Key::Insert,
    Key::Left,
    Key::Right,
    Key::Up,
    Key::Down,
    Key::WordLeft,
    Key::WordRight,
    Key::SelectAll,
    Key::Copy,
    Key::Cut,
    Key::Undo,
    Key::Redo,
    Key::Home,
    Key::End,
    Key::Enter,
    Key::Tab,
    Key::Space,
    Key::Escape,
    Key::PageUp,
    Key::PageDown,
    Key::F1,
    Key::F2,
    Key::F3,
    Key::F4,
    Key::F5,
    Key::F6,
    Key::F7,
    Key::F8,
    Key::F9,
    Key::F10,
    Key::F11,
    Key::F12,
];

/// Returns `true` when running with Apple keyboard conventions (`Cmd` for shortcuts, `Option` for
/// accented characters unless configured as Alt).
#[inline]
pub const fn is_apple_platform() -> bool {
    cfg!(target_vendor = "apple")
}

/// Converts [`cpui::Mods`] into `ghostty_vt::key::Mods`.
#[inline]
pub fn to_vt_mods(mods: Mods) -> vt_key::Mods {
    let mut out = vt_key::Mods::empty();
    if mods.shift {
        out |= vt_key::Mods::SHIFT;
    }
    if mods.ctrl {
        out |= vt_key::Mods::CTRL;
    }
    if mods.alt {
        out |= vt_key::Mods::ALT;
    }
    if mods.cmd {
        out |= vt_key::Mods::SUPER;
    }
    out
}

/// Converts pointer modifier booleans from [`cpui::Input`] into `ghostty_vt::key::Mods`.
#[inline]
pub fn pointer_vt_mods(input: &Input) -> vt_key::Mods {
    let mut out = vt_key::Mods::empty();
    if input.shift {
        out |= vt_key::Mods::SHIFT;
    }
    if input.command {
        if is_apple_platform() {
            out |= vt_key::Mods::SUPER;
        } else {
            out |= vt_key::Mods::CTRL;
        }
    }
    out
}

/// Translates one frame of [`cpui::Input`] into encoded terminal bytes appended to `out` (zero
/// allocations when `out` has sufficient capacity).
pub fn translate_frame_input(
    engine: &mut GhosttyEngine,
    input: &Input,
    capture_tab: bool,
    has_selection: bool,
    out: &mut Vec<u8>,
) -> InputOutcome {
    translate_frame_input_with_keybinds(engine, input, capture_tab, has_selection, &[], out)
}

/// Translates one frame of [`cpui::Input`] while honoring custom [`KeyBinding`] rules before
/// built-in shortcuts (zero allocations when `out` has sufficient capacity).
pub fn translate_frame_input_with_keybinds(
    engine: &mut GhosttyEngine,
    input: &Input,
    capture_tab: bool,
    has_selection: bool,
    keybinds: &[KeyBinding],
    out: &mut Vec<u8>,
) -> InputOutcome {
    let apple = is_apple_platform();
    let start_len = out.len();
    let mut outcome = InputOutcome::default();

    let mut is_paste = false;
    let mut suppress_spaces = 0usize;
    let mut consumed_text_via_shortcuts = false;
    let option_as_alt = engine.option_as_alt() != OptionAsAlt::False;
    let kitty_protocol = engine.has_kitty_keyboard_protocol();
    let alt_screen = engine.is_alternate_screen();

    if !input.shortcuts.is_empty() {
        for &shortcut in &input.shortcuts {
            let mods = shortcut.mods;

            // 0. User-configured custom keybindings take precedence over built-in shortcuts.
            if let Some(binding) = keybinds.iter().find(|b| b.trigger.matches(shortcut)) {
                if matches!(shortcut.key, KeyCode::Char(_)) {
                    consumed_text_via_shortcuts = true;
                }
                match &binding.action {
                    TerminalAction::Unbind => continue,
                    TerminalAction::SendText(text) => {
                        out.extend_from_slice(text.as_bytes());
                        outcome.clear_selection = true;
                        continue;
                    }
                    TerminalAction::SendEsc(seq) => {
                        out.push(0x1b);
                        out.extend_from_slice(seq.as_bytes());
                        outcome.clear_selection = true;
                        continue;
                    }
                    TerminalAction::Copy => {
                        if has_selection {
                            outcome.local_action = Some(LocalAction::Copy);
                        }
                        continue;
                    }
                    TerminalAction::CopyHtml => {
                        if has_selection {
                            outcome.local_action = Some(LocalAction::CopyHtml);
                        }
                        continue;
                    }
                    TerminalAction::CopyVt => {
                        if has_selection {
                            outcome.local_action = Some(LocalAction::CopyVt);
                        }
                        continue;
                    }
                    TerminalAction::SelectAll => {
                        outcome.local_action = Some(LocalAction::SelectAll);
                        continue;
                    }
                    TerminalAction::ClearScrollback => {
                        outcome.local_action = Some(LocalAction::ClearScrollback);
                        continue;
                    }
                    TerminalAction::Reset => {
                        outcome.local_action = Some(LocalAction::Reset);
                        continue;
                    }
                    TerminalAction::IncreaseFontSize(d) => {
                        outcome.local_action = Some(LocalAction::IncreaseFontSize(*d));
                        continue;
                    }
                    TerminalAction::DecreaseFontSize(d) => {
                        outcome.local_action = Some(LocalAction::DecreaseFontSize(*d));
                        continue;
                    }
                    TerminalAction::ResetFontSize => {
                        outcome.local_action = Some(LocalAction::ResetFontSize);
                        continue;
                    }
                    TerminalAction::ScrollPage(p) => {
                        outcome.local_action = Some(LocalAction::ScrollPage(*p));
                        continue;
                    }
                    TerminalAction::ScrollToTop => {
                        outcome.local_action = Some(LocalAction::ScrollToTop);
                        continue;
                    }
                    TerminalAction::ScrollToBottom => {
                        outcome.local_action = Some(LocalAction::ScrollToBottom);
                        continue;
                    }
                    TerminalAction::JumpToPrompt(dir) => {
                        outcome.local_action = Some(LocalAction::JumpToPrompt(*dir));
                        continue;
                    }
                    TerminalAction::ToggleSearch => {
                        outcome.local_action = Some(LocalAction::ToggleSearch);
                        continue;
                    }
                    TerminalAction::SearchNext => {
                        outcome.local_action = Some(LocalAction::SearchNext);
                        continue;
                    }
                    TerminalAction::SearchPrev => {
                        outcome.local_action = Some(LocalAction::SearchPrev);
                        continue;
                    }
                }
            }

            // Detect clipboard paste shortcut (CPUI already copied clipboard text into `input.text`).
            if is_paste_shortcut(shortcut, apple) {
                is_paste = true;
                continue;
            }

            // Local terminal UI shortcuts.
            if let Some(action) = classify_local_action(shortcut, apple, alt_screen, has_selection)
            {
                if matches!(shortcut.key, KeyCode::Char(_)) {
                    consumed_text_via_shortcuts = true;
                }
                outcome.local_action = Some(action);
                continue;
            }

            // macOS line-editing conventions in primary screen when Kitty protocol is inactive.
            if apple && mods.cmd && !mods.ctrl && !mods.alt && !mods.shift {
                if !alt_screen && !kitty_protocol {
                    match shortcut.key {
                        KeyCode::Named(Key::Left) => {
                            out.push(0x01); // Ctrl+A (beginning of line)
                            continue;
                        }
                        KeyCode::Named(Key::Right) => {
                            out.push(0x05); // Ctrl+E (end of line)
                            continue;
                        }
                        KeyCode::Named(Key::Backspace) => {
                            out.push(0x15); // Ctrl+U (kill to line start)
                            continue;
                        }
                        _ => {}
                    }
                }
                // Ignore other Command chords so host app shortcuts (Cmd+Q, Cmd+W, Cmd+T, ...) pass through.
                continue;
            }

            // Tab / Shift+Tab capture.
            if shortcut.key == KeyCode::Named(Key::Tab) {
                if !capture_tab && !mods.ctrl && !mods.alt {
                    continue;
                }
                outcome.tab_captured = true;
            }

            // Unmodified Space is already placed in `input.text` by CPUI; avoid double-sending,
            // while Ctrl+Space / Alt+Space must encode directly and suppress CPUI's synthetic space.
            if shortcut.key == KeyCode::Named(Key::Space) {
                if mods.ctrl || mods.alt || kitty_protocol {
                    suppress_spaces += 1;
                    encode_shortcut_with_ghostty(engine, shortcut, None, out);
                } else if input.text.is_empty() {
                    encode_shortcut_with_ghostty(engine, shortcut, Some(" "), out);
                }
                continue;
            }

            match shortcut.key {
                KeyCode::Named(_) => {
                    encode_shortcut_with_ghostty(engine, shortcut, None, out);
                }
                KeyCode::Char(_) => {
                    let send_as_chord = mods.ctrl || (mods.alt && (!apple || option_as_alt));
                    if send_as_chord {
                        encode_shortcut_with_ghostty(engine, shortcut, None, out);
                        if mods.alt && !mods.ctrl && apple && option_as_alt {
                            // Suppress the accented character CPUI might have put in `input.text`.
                            consumed_text_via_shortcuts = true;
                        }
                    } else if kitty_protocol && !input.text.is_empty() {
                        encode_shortcut_with_ghostty(
                            engine,
                            shortcut,
                            sanitize_utf8(&input.text),
                            out,
                        );
                        consumed_text_via_shortcuts = true;
                        outcome.clear_selection = true;
                    } else if input.text.is_empty() {
                        // Synthetic test frame with only `Shortcut` populated.
                        let mut buf = [0u8; 4];
                        let s = shortcut_fallback_char(shortcut).encode_utf8(&mut buf);
                        encode_shortcut_with_ghostty(engine, shortcut, Some(s), out);
                        outcome.clear_selection = true;
                    }
                }
            }
        }
    } else if !input.keys.is_empty() {
        // Fallback path for synthetic headless tests or mobile IME edit commands that populate
        // `input.keys` without `input.shortcuts`.
        let mods = Mods {
            shift: input.shift,
            cmd: apple && input.command,
            ctrl: !apple && input.command,
            alt: false,
        };
        for &key in &input.keys {
            match key {
                Key::Copy if has_selection => {
                    outcome.local_action = Some(LocalAction::Copy);
                }
                Key::SelectAll => {
                    outcome.local_action = Some(LocalAction::SelectAll);
                }
                Key::WordLeft => out.extend_from_slice(b"\x1bb"),
                Key::WordRight => out.extend_from_slice(b"\x1bf"),
                Key::Space => {
                    if input.text.is_empty() {
                        out.push(b' ');
                        outcome.clear_selection = true;
                    }
                }
                Key::Tab => {
                    if capture_tab {
                        outcome.tab_captured = true;
                        encode_shortcut_with_ghostty(
                            engine,
                            Shortcut { mods, key: KeyCode::Named(Key::Tab) },
                            None,
                            out,
                        );
                    }
                }
                other => {
                    encode_shortcut_with_ghostty(
                        engine,
                        Shortcut { mods, key: KeyCode::Named(other) },
                        None,
                        out,
                    );
                }
            }
        }
    }

    // Handle typed text, IME committed text, and pasted clipboard text.
    if !input.text.is_empty() && !consumed_text_via_shortcuts {
        if is_paste {
            engine.encode_paste(&input.text, out);
            outcome.clear_selection = true;
        } else if suppress_spaces > 0 {
            let mut skipped = 0usize;
            for ch in input.text.chars() {
                if ch == ' ' && skipped < suppress_spaces {
                    skipped += 1;
                    continue;
                }
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                outcome.clear_selection = true;
            }
        } else {
            out.extend_from_slice(input.text.as_bytes());
            outcome.clear_selection = true;
        }
    }

    // Handle dropped files as POSIX shell-escaped paths separated by spaces.
    if !input.dropped.is_empty() {
        for (i, path) in input.dropped.iter().enumerate() {
            if i > 0 {
                out.push(b' ');
            }
            append_shell_quoted_path(path, out);
        }
        outcome.clear_selection = true;
    }

    outcome.wrote_bytes = out.len() > start_len;
    outcome
}

fn is_paste_shortcut(shortcut: Shortcut, apple: bool) -> bool {
    let m = shortcut.mods;
    if !apple && shortcut.key == KeyCode::Named(Key::Insert) {
        // CPUI puts clipboard text in `input.text` on Shift+Insert outside Apple platforms.
        return m.shift && !m.ctrl && !m.alt && !m.cmd;
    }
    if shortcut.key != KeyCode::Char('v') {
        return false;
    }
    if apple {
        m.cmd && !m.ctrl && !m.alt && !m.shift
    } else {
        // CPUI puts clipboard text in `input.text` on Ctrl+V; support both Ctrl+V and Ctrl+Shift+V.
        m.ctrl && !m.cmd && !m.alt
    }
}

fn classify_local_action(
    shortcut: Shortcut,
    apple: bool,
    alt_screen: bool,
    has_selection: bool,
) -> Option<LocalAction> {
    let m = shortcut.mods;
    // Shift+PageUp / Shift+PageDown / Shift+Home / Shift+End scroll primary scrollback buffer.
    if !alt_screen && m.shift && !m.ctrl && !m.alt && !m.cmd {
        match shortcut.key {
            KeyCode::Named(Key::PageUp) => return Some(LocalAction::ScrollPage(-1)),
            KeyCode::Named(Key::PageDown) => return Some(LocalAction::ScrollPage(1)),
            KeyCode::Named(Key::Home) => return Some(LocalAction::ScrollToTop),
            KeyCode::Named(Key::End) => return Some(LocalAction::ScrollToBottom),
            _ => {}
        }
    }

    // Cross-platform Ctrl+Shift+Up/Down jumps across OSC 133 semantic prompts.
    if !alt_screen && m.ctrl && m.shift && !m.alt && !m.cmd {
        match shortcut.key {
            KeyCode::Named(Key::Up) => return Some(LocalAction::JumpToPrompt(-1)),
            KeyCode::Named(Key::Down) => return Some(LocalAction::JumpToPrompt(1)),
            _ => {}
        }
    }

    if apple {
        // Cmd+Up / Cmd+Down jump across semantic prompts; Cmd+Shift+G jumps to prev search match.
        if m.cmd && !m.ctrl && !m.alt && m.shift {
            return match shortcut.key {
                KeyCode::Char('g') | KeyCode::Char('G') => Some(LocalAction::SearchPrev),
                KeyCode::Char('+') | KeyCode::Char('=') => Some(LocalAction::IncreaseFontSize(1.0)),
                KeyCode::Named(Key::Up) if !alt_screen => Some(LocalAction::JumpToPrompt(-1)),
                KeyCode::Named(Key::Down) if !alt_screen => Some(LocalAction::JumpToPrompt(1)),
                _ => None,
            };
        }
        if m.cmd && !m.ctrl && !m.alt && !m.shift {
            return match shortcut.key {
                KeyCode::Char('c') if has_selection => Some(LocalAction::Copy),
                KeyCode::Char('a') => Some(LocalAction::SelectAll),
                KeyCode::Char('k') => Some(LocalAction::ClearScrollback),
                KeyCode::Char('f') => Some(LocalAction::ToggleSearch),
                KeyCode::Char('g') => Some(LocalAction::SearchNext),
                KeyCode::Char('+') | KeyCode::Char('=') => Some(LocalAction::IncreaseFontSize(1.0)),
                KeyCode::Char('-') => Some(LocalAction::DecreaseFontSize(1.0)),
                KeyCode::Char('0') => Some(LocalAction::ResetFontSize),
                KeyCode::Named(Key::Up) if !alt_screen => Some(LocalAction::JumpToPrompt(-1)),
                KeyCode::Named(Key::Down) if !alt_screen => Some(LocalAction::JumpToPrompt(1)),
                _ => None,
            };
        }
    } else {
        if m.ctrl && !m.alt && !m.cmd && !m.shift {
            return match shortcut.key {
                KeyCode::Char('+') | KeyCode::Char('=') => Some(LocalAction::IncreaseFontSize(1.0)),
                KeyCode::Char('-') => Some(LocalAction::DecreaseFontSize(1.0)),
                KeyCode::Char('0') => Some(LocalAction::ResetFontSize),
                _ => None,
            };
        }
        if m.ctrl && m.shift && !m.alt && !m.cmd {
            return match shortcut.key {
                KeyCode::Char('c') | KeyCode::Char('C') if has_selection => Some(LocalAction::Copy),
                KeyCode::Char('a') | KeyCode::Char('A') => Some(LocalAction::SelectAll),
                KeyCode::Char('f') | KeyCode::Char('F') => Some(LocalAction::ToggleSearch),
                KeyCode::Char('g') | KeyCode::Char('G') => Some(LocalAction::SearchPrev),
                KeyCode::Char('+') | KeyCode::Char('=') => Some(LocalAction::IncreaseFontSize(1.0)),
                KeyCode::Char('-') => Some(LocalAction::DecreaseFontSize(1.0)),
                KeyCode::Char('0') => Some(LocalAction::ResetFontSize),
                _ => None,
            };
        }
    }

    None
}

fn encode_shortcut_with_ghostty(
    engine: &mut GhosttyEngine,
    shortcut: Shortcut,
    utf8: Option<&str>,
    out: &mut Vec<u8>,
) {
    // Handle macOS Option+Left/Right/Backspace readline ergonomics when not in alt screen or Kitty.
    let m = shortcut.mods;
    if m.alt
        && !m.ctrl
        && !m.cmd
        && !m.shift
        && !engine.is_alternate_screen()
        && !engine.has_kitty_keyboard_protocol()
    {
        match shortcut.key {
            KeyCode::Named(Key::Left) => {
                out.extend_from_slice(b"\x1bb");
                return;
            }
            KeyCode::Named(Key::Right) => {
                out.extend_from_slice(b"\x1bf");
                return;
            }
            KeyCode::Named(Key::Backspace) => {
                out.extend_from_slice(b"\x1b\x7f");
                return;
            }
            _ => {}
        }
    }

    let Ok(mut ev) = vt_key::Event::new() else {
        return;
    };
    ev.set_action(vt_key::Action::Press);
    ev.set_key(cpui_keycode_to_vt_key(shortcut.key));
    ev.set_mods(to_vt_mods(m));

    if let KeyCode::Char(c) = shortcut.key {
        ev.set_unshifted_codepoint(c);
    } else if shortcut.key == KeyCode::Named(Key::Space) {
        ev.set_unshifted_codepoint(' ');
    }

    if !m.ctrl && !m.cmd {
        let clean = utf8.and_then(sanitize_utf8);
        ev.set_utf8(clean);
        if m.shift && clean.is_some() {
            ev.set_consumed_mods(vt_key::Mods::SHIFT);
        }
    } else {
        ev.set_utf8(Option::<&str>::None);
    }

    engine.encode_vt_key(&ev, out);
}

fn sanitize_utf8(text: &str) -> Option<&str> {
    if text.is_empty() {
        return None;
    }
    if text.chars().any(|c| {
        let u = c as u32;
        u < 0x20 || u == 0x7f || (0xf700..=0xf8ff).contains(&u)
    }) {
        return None;
    }
    Some(text)
}

fn shortcut_fallback_char(shortcut: Shortcut) -> char {
    match shortcut.key {
        KeyCode::Char(c) if shortcut.mods.shift => match c {
            'a'..='z' => c.to_ascii_uppercase(),
            '1' => '!',
            '2' => '@',
            '3' => '#',
            '4' => '$',
            '5' => '%',
            '6' => '^',
            '7' => '&',
            '8' => '*',
            '9' => '(',
            '0' => ')',
            '-' => '_',
            '=' => '+',
            '[' => '{',
            ']' => '}',
            '\\' => '|',
            ';' => ':',
            '\'' => '"',
            ',' => '<',
            '.' => '>',
            '/' => '?',
            '`' => '~',
            other => other,
        },
        KeyCode::Char(c) => c,
        KeyCode::Named(_) => ' ',
    }
}

fn cpui_keycode_to_vt_key(code: KeyCode) -> vt_key::Key {
    use vt_key::Key as VK;
    match code {
        KeyCode::Named(key) => match key {
            Key::Backspace => VK::Backspace,
            Key::Delete => VK::Delete,
            Key::Insert => VK::Insert,
            Key::Left | Key::WordLeft => VK::ArrowLeft,
            Key::Right | Key::WordRight => VK::ArrowRight,
            Key::Up => VK::ArrowUp,
            Key::Down => VK::ArrowDown,
            Key::Home => VK::Home,
            Key::End => VK::End,
            Key::Enter => VK::Enter,
            Key::Tab => VK::Tab,
            Key::Space => VK::Space,
            Key::Escape => VK::Escape,
            Key::PageUp => VK::PageUp,
            Key::PageDown => VK::PageDown,
            Key::F1 => VK::F1,
            Key::F2 => VK::F2,
            Key::F3 => VK::F3,
            Key::F4 => VK::F4,
            Key::F5 => VK::F5,
            Key::F6 => VK::F6,
            Key::F7 => VK::F7,
            Key::F8 => VK::F8,
            Key::F9 => VK::F9,
            Key::F10 => VK::F10,
            Key::F11 => VK::F11,
            Key::F12 => VK::F12,
            _ => VK::Unidentified,
        },
        KeyCode::Char(ch) => match ch.to_ascii_lowercase() {
            'a' => VK::A,
            'b' => VK::B,
            'c' => VK::C,
            'd' => VK::D,
            'e' => VK::E,
            'f' => VK::F,
            'g' => VK::G,
            'h' => VK::H,
            'i' => VK::I,
            'j' => VK::J,
            'k' => VK::K,
            'l' => VK::L,
            'm' => VK::M,
            'n' => VK::N,
            'o' => VK::O,
            'p' => VK::P,
            'q' => VK::Q,
            'r' => VK::R,
            's' => VK::S,
            't' => VK::T,
            'u' => VK::U,
            'v' => VK::V,
            'w' => VK::W,
            'x' => VK::X,
            'y' => VK::Y,
            'z' => VK::Z,
            '0' => VK::Digit0,
            '1' => VK::Digit1,
            '2' => VK::Digit2,
            '3' => VK::Digit3,
            '4' => VK::Digit4,
            '5' => VK::Digit5,
            '6' => VK::Digit6,
            '7' => VK::Digit7,
            '8' => VK::Digit8,
            '9' => VK::Digit9,
            '`' => VK::Backquote,
            '-' => VK::Minus,
            '=' => VK::Equal,
            '[' => VK::BracketLeft,
            ']' => VK::BracketRight,
            '\\' => VK::Backslash,
            ';' => VK::Semicolon,
            '\'' => VK::Quote,
            ',' => VK::Comma,
            '.' => VK::Period,
            '/' => VK::Slash,
            ' ' => VK::Space,
            _ => VK::Unidentified,
        },
    }
}

/// Appends a shell-safe quoted path to `out` (single-quoted POSIX style on Unix, double-quoted on
/// Windows when containing spaces).
pub fn append_shell_quoted_path(path: &Path, out: &mut Vec<u8>) {
    let raw = path.to_string_lossy();
    let needs_quote = raw.is_empty()
        || raw.bytes().any(|b| {
            !(b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'+' | b':'))
        });
    if !needs_quote {
        out.extend_from_slice(raw.as_bytes());
        return;
    }
    #[cfg(windows)]
    {
        out.push(b'"');
        for b in raw.bytes() {
            if b == b'"' {
                out.extend_from_slice(b"\\\"");
            } else {
                out.push(b);
            }
        }
        out.push(b'"');
    }
    #[cfg(not(windows))]
    {
        out.push(b'\'');
        for b in raw.bytes() {
            if b == b'\'' {
                out.extend_from_slice(b"'\\''");
            } else {
                out.push(b);
            }
        }
        out.push(b'\'');
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::TerminalTheme;

    fn test_engine() -> GhosttyEngine {
        GhosttyEngine::new(&crate::config::TerminalConfig::default(), TerminalTheme::default())
    }

    #[test]
    fn encodes_ctrl_c_enter_arrows_and_paste() {
        let mut eng = test_engine();
        let mut out = Vec::new();

        // Ctrl+C -> ETX (0x03)
        let mut input = Input::default();
        input.shortcuts.push(Shortcut::new('c').ctrl());
        let res = translate_frame_input(&mut eng, &input, true, false, &mut out);
        assert!(res.wrote_bytes);
        assert_eq!(out, b"\x03");

        // Enter -> CR
        out.clear();
        let mut input = Input::default();
        input.shortcuts.push(Shortcut::new(Key::Enter));
        input.keys.push(Key::Enter);
        translate_frame_input(&mut eng, &input, true, false, &mut out);
        assert_eq!(out, b"\r");

        // Plain space is not doubled when CPUI puts ' ' in `input.text`
        out.clear();
        let mut input = Input::default();
        input.shortcuts.push(Shortcut::new(Key::Space));
        input.keys.push(Key::Space);
        input.text.push(' ');
        translate_frame_input(&mut eng, &input, true, false, &mut out);
        assert_eq!(out, b" ");

        // Bracketed paste wraps pasted text
        let _ = eng.feed_vec(b"\x1b[?2004h");
        out.clear();
        let mut input = Input::default();
        input.shortcuts.push(Shortcut::command('v'));
        input.text.push_str("echo hi");
        translate_frame_input(&mut eng, &input, true, false, &mut out);
        assert_eq!(out, b"\x1b[200~echo hi\x1b[201~");
        // Insert key encodes CSI 2 ~
        out.clear();
        let mut input = Input::default();
        input.shortcuts.push(Shortcut::new(Key::Insert));
        input.keys.push(Key::Insert);
        translate_frame_input(&mut eng, &input, true, false, &mut out);
        assert_eq!(out, b"\x1b[2~");
    }

    #[test]
    fn shift_insert_paste_classification_matches_platform() {
        let shift_ins = Shortcut::new(Key::Insert).shift();
        assert!(!is_paste_shortcut(shift_ins, true));
        assert!(is_paste_shortcut(shift_ins, false));
        assert!(!is_paste_shortcut(Shortcut::new(Key::Insert), false));
    }

    #[test]
    fn ctrl_space_suppresses_synthetic_cpui_space() {
        let mut eng = test_engine();
        let mut out = Vec::new();
        let mut input = Input::default();
        input.shortcuts.push(Shortcut::new(Key::Space).ctrl());
        input.keys.push(Key::Space);
        input.text.push(' ');
        translate_frame_input(&mut eng, &input, true, false, &mut out);
        assert_eq!(out, b"\x00");
    }
}
