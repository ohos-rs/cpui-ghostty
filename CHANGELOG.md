# Changelog

All notable changes to `cpui-ghostty` are documented in this file.

## [0.2.0] - 2026-12-11

### Changed

- **Breaking:** Upgraded `cpui` dependency from `0.1.2` to `0.2.0` (compatible with `0.2.x`).
- Replaced the stacked `Ui::custom` + zero-command `Ui::canvas` overlay in `Terminal::show` with a single native `Ui::custom_area` node using `Ui::set_ime_caret` for IME candidate positioning.
- Synchronized terminal cell metrics directly from `Ui::font_system()` and `Ui::scale_factor()` before layout/IME calculation, automatically tracking runtime font changes (`FontSystem::revision`) and display scale changes.
- Replaced the custom background `BlinkScheduler` thread with CPUI's native `Ui::request_repaint_after` timed wakeup scheduling (zero extra timer threads, zero idle wakeups when unfocused).

### Added

- Added `CellMetrics::from_cpui_metrics` to derive cell geometry from `cpui::Metrics` and display scale.
- Added `Key::Insert`, `Key::Undo`, and `Key::Redo` capture to `TERMINAL_KEYS`, mapped `Key::Insert` to `libghostty-vt`'s `Insert` key, and handled `Shift+Insert` paste on non-Apple platforms.

### Fixed

- Updated crate documentation, `README.md`, and rustdoc links to reference `Ui::custom_area` and `Ui::set_ime_caret` with zero `broken_intra_doc_links` warnings.

## [0.1.0] - 2026-12-02

### Added

- Initial release integrating `libghostty-vt 1.0.1` with pure-CPU `cpui::Frame` rendering, zero steady-state allocations, bounded scrollback & PTY queues, Kitty Graphics Protocol, Box Drawing/Braille/Block/Powerline vector rendering, Ghostty config/theme loading, 14 built-in theme presets, built-in floating search bar & context menu, custom keybinds, shell integration injection, and optional `serde` support.
