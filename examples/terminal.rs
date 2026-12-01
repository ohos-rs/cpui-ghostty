//! Interactive Ghostty terminal emulator running inside CPUI.
//!
//! Run with:
//! ```text
//! cargo run --release --example terminal
//! ```

use cpui::{App, Frame, Options, Rect, Shortcut, Ui};
use cpui_ghostty::prelude::*;

const THEMES: [(TerminalThemeName, &str); 6] = [
    (TerminalThemeName::GhosttyDark, "Ghostty Dark"),
    (TerminalThemeName::TokyoNight, "Tokyo Night"),
    (TerminalThemeName::CatppuccinMocha, "Catppuccin Mocha"),
    (TerminalThemeName::GruvboxDark, "Gruvbox Dark"),
    (TerminalThemeName::SolarizedDark, "Solarized Dark"),
    (TerminalThemeName::GhosttyLight, "Ghostty Light"),
];

struct TerminalApp {
    terminal: Terminal,
    theme_idx: usize,
    font_size: f32,
    search_open: bool,
    search_query: String,
    search_matches: usize,
    title: String,
}

impl App for TerminalApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if ui.shortcut_pressed(Shortcut::command('f')) {
            self.search_open = !self.search_open;
            if !self.search_open {
                self.search_query.clear();
                self.search_matches = 0;
                self.terminal.clear_search();
            }
        }
        if ui.shortcut_pressed(Shortcut::command('='))
            || ui.shortcut_pressed(Shortcut::command('+'))
        {
            self.font_size = (self.font_size + 1.0).min(28.0);
            self.terminal.set_font_size(self.font_size);
        }
        if ui.shortcut_pressed(Shortcut::command('-')) {
            self.font_size = (self.font_size - 1.0).max(9.0);
            self.terminal.set_font_size(self.font_size);
        }

        ui.column().fill().children(|ui| {
            // Compact toolbar
            ui.row().w_fill().px(10).py(6).gap(8).items_center().children(|ui| {
                ui.text(&self.title).text_sm();
                ui.spacer();

                if ui.button("Theme").small().outline().clicked() {
                    self.theme_idx = (self.theme_idx + 1) % THEMES.len();
                    let (preset, _) = THEMES[self.theme_idx];
                    self.terminal.set_theme_preset(preset, true);
                }
                if ui.button("A-").small().ghost().clicked() {
                    self.font_size = (self.font_size - 1.0).max(9.0);
                    self.terminal.set_font_size(self.font_size);
                }
                if ui.button("A+").small().ghost().clicked() {
                    self.font_size = (self.font_size + 1.0).min(28.0);
                    self.terminal.set_font_size(self.font_size);
                }
                if ui.button("Find").small().ghost().clicked() {
                    self.search_open = !self.search_open;
                    if !self.search_open {
                        self.terminal.clear_search();
                    }
                }
            });

            if self.search_open {
                ui.row().w_fill().px(10).pb(6).gap(6).items_center().children(|ui| {
                    let resp = ui
                        .text_input(&mut self.search_query)
                        .placeholder("Search scrollback...")
                        .w(240)
                        .response();
                    if resp.changed() {
                        let (total, _) = self.terminal.search(&self.search_query);
                        self.search_matches = total;
                    }
                    if ui.button("Prev").small().outline().clicked() {
                        let _ = self.terminal.find_prev();
                    }
                    if ui.button("Next").small().outline().clicked() {
                        let _ = self.terminal.find_next();
                    }
                    ui.text(format_args!("{} matches", self.search_matches)).text_sm().muted();
                });
            }

            let resp = self.terminal.show(ui);
            if let Some(title) = resp.title_changed
                && !title.is_empty()
            {
                self.title.clear();
                self.title.push_str(title);
                ui.set_title(title);
            }
            if !resp.alive {
                ui.quit();
            }
            let cols = resp.cols;
            let rows = resp.rows;
            let mem = self.terminal.memory_usage();

            // Status bar
            ui.row().w_fill().px(10).py(4).gap(12).children(|ui| {
                ui.text(format_args!(
                    "libghostty-vt {} | {}x{} | viewport {:.1} KiB | {}",
                    cpui_ghostty::vt_version(),
                    cols,
                    rows,
                    mem.viewport_bytes as f64 / 1024.0,
                    THEMES[self.theme_idx].1,
                ))
                .text_sm()
                .muted();
            });
        });
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        self.terminal.paint_if(tag, frame, rect);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config =
        TerminalConfig::new().theme_preset(THEMES[0].0).font_size(14.0).minimum_contrast(4.5);
    let terminal = Terminal::spawn_shell(config)?;
    let app = TerminalApp {
        terminal,
        theme_idx: 0,
        font_size: 14.0,
        search_open: false,
        search_query: String::new(),
        search_matches: 0,
        title: String::from("CPUI Ghostty"),
    };
    cpui::run(
        Options::new("CPUI Ghostty")
            .size(1024, 660)
            .min_size(420, 260)
            .appearance(cpui::Appearance::Dark),
        app,
    )?;
    Ok(())
}
