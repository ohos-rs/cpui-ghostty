//! Side-by-side split Ghostty terminals demonstrating multi-tag `App::paint` dispatch in CPUI.
//!
//! Run with:
//! ```text
//! cargo run --release --example split_terminals
//! ```

use cpui::{App, Frame, Options, Rect, Ui};
use cpui_ghostty::prelude::*;

const LEFT_TAG: u32 = 1;
const RIGHT_TAG: u32 = 2;

struct SplitApp {
    split: f32,
    left: Terminal,
    right: Terminal,
}

impl App for SplitApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        ui.resizable(&mut self.split)
            .min(200)
            .max(1000)
            .first(|ui| {
                let _ = self.left.show(ui);
            })
            .second(|ui| {
                let _ = self.right.show(ui);
            });
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        if self.left.paint_if(tag, frame, rect) {
            return;
        }
        self.right.paint_if(tag, frame, rect);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let left = Terminal::spawn_shell(
        TerminalConfig::new().theme_preset(TerminalThemeName::TokyoNight).font_size(13.5),
    )?
    .with_tag(LEFT_TAG);

    let right = Terminal::spawn_shell(
        TerminalConfig::new().theme_preset(TerminalThemeName::CatppuccinMocha).font_size(13.5),
    )?
    .with_tag(RIGHT_TAG);

    cpui::run(
        Options::new("CPUI Ghostty — Split Panes")
            .size(1200, 680)
            .appearance(cpui::Appearance::Dark),
        SplitApp { split: 600.0, left, right },
    )?;
    Ok(())
}
