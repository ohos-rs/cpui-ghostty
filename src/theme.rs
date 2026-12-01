//! Terminal color palettes, built-in presets, and WCAG 2.1 minimum-contrast adjustment.

use cpui::Color;

/// An 8-bit sRGB color triple `(r, g, b)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    /// Constructs an [`Rgb`] color from a 24-bit `0xRRGGBB` literal.
    #[inline]
    pub const fn from_hex(hex: u32) -> Self {
        Self(((hex >> 16) & 0xff) as u8, ((hex >> 8) & 0xff) as u8, (hex & 0xff) as u8)
    }

    /// Converts this opaque RGB color into a [`cpui::Color`].
    #[inline]
    pub const fn to_color(self) -> Color {
        Color::hex(((self.0 as u32) << 16) | ((self.1 as u32) << 8) | (self.2 as u32))
    }

    /// Converts this RGB color into a [`cpui::Color`] with alpha `a` in `0.0..=1.0`.
    #[inline]
    pub fn to_color_alpha(self, alpha: f32) -> Color {
        self.to_color().alpha(alpha)
    }

    /// Converts a [`cpui::Color`] to the nearest 8-bit [`Rgb`].
    #[inline]
    pub fn from_color(c: Color) -> Self {
        Self(
            (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        )
    }

    /// Formats this color as lowercase `#rrggbb`.
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.0, self.1, self.2)
    }

    /// Returns `true` when this color is perceptually dark (Rec. 601 luma < 128).
    #[inline]
    pub const fn is_dark(self) -> bool {
        let luma = (self.0 as u32 * 299 + self.1 as u32 * 587 + self.2 as u32 * 114) / 1000;
        luma < 128
    }

    /// Parses `#rgb`, `#rrggbb`, X11 `rgb:r/g/b`, or common named CSS/X11 colors.
    pub fn parse(input: &str) -> Option<Self> {
        let s = input.trim();
        if s.is_empty() {
            return None;
        }
        if let Some(hex) = s.strip_prefix('#') {
            return match hex.len() {
                3 => {
                    let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
                    let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
                    let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
                    Some(Self(r * 17, g * 17, b * 17))
                }
                6 => {
                    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                    Some(Self(r, g, b))
                }
                _ => None,
            };
        }
        if let Some(rest) = s.strip_prefix("rgb:") {
            let mut parts = rest.split('/');
            let r = parse_x11_channel(parts.next()?)?;
            let g = parse_x11_channel(parts.next()?)?;
            let b = parse_x11_channel(parts.next()?)?;
            if parts.next().is_some() {
                return None;
            }
            return Some(Self(r, g, b));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(vt) = ghostty_vt::style::RgbColor::parse(s) {
            return Some(Self(vt.r, vt.g, vt.b));
        }
        parse_named_color(s)
    }
}

impl From<Rgb> for Color {
    #[inline]
    fn from(rgb: Rgb) -> Self {
        rgb.to_color()
    }
}

fn parse_x11_channel(hex: &str) -> Option<u8> {
    if hex.is_empty() || hex.len() > 4 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let val = u16::from_str_radix(hex, 16).ok()?;
    let scaled = match hex.len() {
        1 => (u32::from(val) * 0xff) / 0xf,
        2 => u32::from(val),
        3 => (u32::from(val) * 0xff) / 0xfff,
        4 => (u32::from(val) * 0xff) / 0xffff,
        _ => return None,
    };
    Some(scaled as u8)
}

fn parse_named_color(name: &str) -> Option<Rgb> {
    let key: String =
        name.chars().filter(|c| !c.is_ascii_whitespace()).map(|c| c.to_ascii_lowercase()).collect();
    let hex = match key.as_str() {
        "black" => 0x000000,
        "white" => 0xffffff,
        "red" => 0xff0000,
        "green" => 0x008000,
        "lime" => 0x00ff00,
        "blue" => 0x0000ff,
        "yellow" => 0xffff00,
        "cyan" | "aqua" => 0x00ffff,
        "magenta" | "fuchsia" => 0xff00ff,
        "silver" => 0xc0c0c0,
        "gray" | "grey" => 0x808080,
        "darkgray" | "darkgrey" => 0xa9a9a9,
        "lightgray" | "lightgrey" => 0xd3d3d3,
        "maroon" => 0x800000,
        "olive" => 0x808000,
        "purple" => 0x800080,
        "teal" => 0x008080,
        "navy" => 0x000080,
        "orange" => 0xffa500,
        _ => return None,
    };
    Some(Rgb::from_hex(hex))
}

/// Built-in terminal color theme presets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TerminalThemeName {
    /// Follow the host CPUI theme's light/dark appearance (`GhosttyDark` / `GhosttyLight`).
    #[default]
    Auto,
    /// Ghostty's signature dark palette.
    GhosttyDark,
    /// Clean high-contrast light palette.
    GhosttyLight,
    /// Tokyo Night dark palette.
    TokyoNight,
    /// Catppuccin Mocha dark palette.
    CatppuccinMocha,
    /// Solarized Dark precision palette.
    SolarizedDark,
    /// Solarized Light precision palette.
    SolarizedLight,
    /// Gruvbox Dark warm retro palette.
    GruvboxDark,
}

/// Complete resolved 256-color palette for a terminal surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalTheme {
    /// Default text foreground color.
    pub foreground: Rgb,
    /// Default surface background color.
    pub background: Rgb,
    /// Default cursor color.
    pub cursor: Rgb,
    /// Selection highlight fill color.
    pub selection_bg: Rgb,
    /// Optional explicit foreground color for selected cells.
    pub selection_fg: Option<Rgb>,
    /// Background color for non-active search matches.
    pub search_match_bg: Rgb,
    /// Background color for the currently active search match.
    pub search_active_bg: Rgb,
    /// Full 256-color palette (`0..16` ANSI, `16..232` 6x6x6 cube, `232..256` grayscale ramp).
    pub palette: [Rgb; 256],
}

impl Default for TerminalTheme {
    fn default() -> Self {
        Self::from_name(TerminalThemeName::GhosttyDark, true)
    }
}

impl TerminalTheme {
    /// Constructs a theme from a built-in preset name and dark-mode hint.
    pub fn from_name(name: TerminalThemeName, dark: bool) -> Self {
        let resolved = match name {
            TerminalThemeName::Auto => {
                if dark {
                    TerminalThemeName::GhosttyDark
                } else {
                    TerminalThemeName::GhosttyLight
                }
            }
            other => other,
        };

        match resolved {
            TerminalThemeName::Auto | TerminalThemeName::GhosttyDark => Self::from_ansi16(
                Rgb::from_hex(0xd8dee9),
                Rgb::from_hex(0x161922),
                Rgb::from_hex(0x88c0d0),
                Rgb::from_hex(0x364461),
                None,
                Rgb::from_hex(0x5c4b1e),
                Rgb::from_hex(0xd08770),
                [
                    Rgb::from_hex(0x282c34),
                    Rgb::from_hex(0xe06c75),
                    Rgb::from_hex(0x98c379),
                    Rgb::from_hex(0xe5c07b),
                    Rgb::from_hex(0x61afef),
                    Rgb::from_hex(0xc678dd),
                    Rgb::from_hex(0x56b6c2),
                    Rgb::from_hex(0xabb2bf),
                    Rgb::from_hex(0x5c6370),
                    Rgb::from_hex(0xff7a85),
                    Rgb::from_hex(0xb5e890),
                    Rgb::from_hex(0xffd68a),
                    Rgb::from_hex(0x7cc4ff),
                    Rgb::from_hex(0xdf95f5),
                    Rgb::from_hex(0x70d7e3),
                    Rgb::from_hex(0xffffff),
                ],
            ),
            TerminalThemeName::GhosttyLight => Self::from_ansi16(
                Rgb::from_hex(0x24292f),
                Rgb::from_hex(0xf8f9fb),
                Rgb::from_hex(0x0969da),
                Rgb::from_hex(0xc7dffb),
                None,
                Rgb::from_hex(0xfae596),
                Rgb::from_hex(0xf59e0b),
                [
                    Rgb::from_hex(0x24292f),
                    Rgb::from_hex(0xcf222e),
                    Rgb::from_hex(0x116329),
                    Rgb::from_hex(0x9a6700),
                    Rgb::from_hex(0x0969da),
                    Rgb::from_hex(0x8250df),
                    Rgb::from_hex(0x1b7c83),
                    Rgb::from_hex(0x6e7781),
                    Rgb::from_hex(0x57606a),
                    Rgb::from_hex(0xa40e26),
                    Rgb::from_hex(0x1a7f37),
                    Rgb::from_hex(0xbf8700),
                    Rgb::from_hex(0x218bff),
                    Rgb::from_hex(0xa475f9),
                    Rgb::from_hex(0x3192aa),
                    Rgb::from_hex(0x8c959f),
                ],
            ),
            TerminalThemeName::TokyoNight => Self::from_ansi16(
                Rgb::from_hex(0xc0caf5),
                Rgb::from_hex(0x1a1b26),
                Rgb::from_hex(0xc0caf5),
                Rgb::from_hex(0x33467c),
                None,
                Rgb::from_hex(0x3d59a1),
                Rgb::from_hex(0xff9e64),
                [
                    Rgb::from_hex(0x15161e),
                    Rgb::from_hex(0xf7768e),
                    Rgb::from_hex(0x9ece6a),
                    Rgb::from_hex(0xe0af68),
                    Rgb::from_hex(0x7aa2f7),
                    Rgb::from_hex(0xbb9af7),
                    Rgb::from_hex(0x7dcfff),
                    Rgb::from_hex(0xa9b1d6),
                    Rgb::from_hex(0x414868),
                    Rgb::from_hex(0xf7768e),
                    Rgb::from_hex(0x9ece6a),
                    Rgb::from_hex(0xe0af68),
                    Rgb::from_hex(0x7aa2f7),
                    Rgb::from_hex(0xbb9af7),
                    Rgb::from_hex(0x7dcfff),
                    Rgb::from_hex(0xc0caf5),
                ],
            ),
            TerminalThemeName::CatppuccinMocha => Self::from_ansi16(
                Rgb::from_hex(0xcdd6f4),
                Rgb::from_hex(0x1e1e2e),
                Rgb::from_hex(0xf5e0dc),
                Rgb::from_hex(0x45475a),
                None,
                Rgb::from_hex(0x585b70),
                Rgb::from_hex(0xfab387),
                [
                    Rgb::from_hex(0x45475a),
                    Rgb::from_hex(0xf38ba8),
                    Rgb::from_hex(0xa6e3a1),
                    Rgb::from_hex(0xf9e2af),
                    Rgb::from_hex(0x89b4fa),
                    Rgb::from_hex(0xf5c2e7),
                    Rgb::from_hex(0x94e2d5),
                    Rgb::from_hex(0xbac2de),
                    Rgb::from_hex(0x585b70),
                    Rgb::from_hex(0xf38ba8),
                    Rgb::from_hex(0xa6e3a1),
                    Rgb::from_hex(0xf9e2af),
                    Rgb::from_hex(0x89b4fa),
                    Rgb::from_hex(0xf5c2e7),
                    Rgb::from_hex(0x94e2d5),
                    Rgb::from_hex(0xa6adc8),
                ],
            ),
            TerminalThemeName::SolarizedDark => Self::from_ansi16(
                Rgb::from_hex(0x839496),
                Rgb::from_hex(0x002b36),
                Rgb::from_hex(0x93a1a1),
                Rgb::from_hex(0x073642),
                Some(Rgb::from_hex(0x93a1a1)),
                Rgb::from_hex(0x586e75),
                Rgb::from_hex(0xcb4b16),
                [
                    Rgb::from_hex(0x073642),
                    Rgb::from_hex(0xdc322f),
                    Rgb::from_hex(0x859900),
                    Rgb::from_hex(0xb58900),
                    Rgb::from_hex(0x268bd2),
                    Rgb::from_hex(0xd33682),
                    Rgb::from_hex(0x2aa198),
                    Rgb::from_hex(0xeee8d5),
                    Rgb::from_hex(0x002b36),
                    Rgb::from_hex(0xcb4b16),
                    Rgb::from_hex(0x586e75),
                    Rgb::from_hex(0x657b83),
                    Rgb::from_hex(0x839496),
                    Rgb::from_hex(0x6c71c4),
                    Rgb::from_hex(0x93a1a1),
                    Rgb::from_hex(0xfdf6e3),
                ],
            ),
            TerminalThemeName::SolarizedLight => Self::from_ansi16(
                Rgb::from_hex(0x657b83),
                Rgb::from_hex(0xfdf6e3),
                Rgb::from_hex(0x586e75),
                Rgb::from_hex(0xeee8d5),
                Some(Rgb::from_hex(0x586e75)),
                Rgb::from_hex(0xeee8d5),
                Rgb::from_hex(0xcb4b16),
                [
                    Rgb::from_hex(0x073642),
                    Rgb::from_hex(0xdc322f),
                    Rgb::from_hex(0x859900),
                    Rgb::from_hex(0xb58900),
                    Rgb::from_hex(0x268bd2),
                    Rgb::from_hex(0xd33682),
                    Rgb::from_hex(0x2aa198),
                    Rgb::from_hex(0xeee8d5),
                    Rgb::from_hex(0x002b36),
                    Rgb::from_hex(0xcb4b16),
                    Rgb::from_hex(0x586e75),
                    Rgb::from_hex(0x657b83),
                    Rgb::from_hex(0x839496),
                    Rgb::from_hex(0x6c71c4),
                    Rgb::from_hex(0x93a1a1),
                    Rgb::from_hex(0xfdf6e3),
                ],
            ),
            TerminalThemeName::GruvboxDark => Self::from_ansi16(
                Rgb::from_hex(0xebdbb2),
                Rgb::from_hex(0x282828),
                Rgb::from_hex(0xebdbb2),
                Rgb::from_hex(0x504945),
                None,
                Rgb::from_hex(0x665c54),
                Rgb::from_hex(0xfe8019),
                [
                    Rgb::from_hex(0x282828),
                    Rgb::from_hex(0xcc241d),
                    Rgb::from_hex(0x98971a),
                    Rgb::from_hex(0xd79921),
                    Rgb::from_hex(0x458588),
                    Rgb::from_hex(0xb16286),
                    Rgb::from_hex(0x689d6a),
                    Rgb::from_hex(0xa89984),
                    Rgb::from_hex(0x928374),
                    Rgb::from_hex(0xfb4934),
                    Rgb::from_hex(0xb8bb26),
                    Rgb::from_hex(0xfabd2f),
                    Rgb::from_hex(0x83a598),
                    Rgb::from_hex(0xd3869b),
                    Rgb::from_hex(0x8ec07c),
                    Rgb::from_hex(0xebdbb2),
                ],
            ),
        }
    }

    /// Derives a terminal theme that blends seamlessly with a [`cpui::Theme`], inheriting its
    /// surface/foreground/accent colors while preserving crisp ANSI 16-color readability.
    pub fn from_cpui_theme(theme: &cpui::Theme) -> Self {
        let mut out = Self::from_name(TerminalThemeName::Auto, theme.is_dark());
        out.background = Rgb::from_color(theme.surface);
        out.foreground = Rgb::from_color(theme.foreground);
        out.cursor = Rgb::from_color(theme.accent);
        out
    }

    /// Builds a full 256-color theme from custom foreground, background, cursor, highlight colors,
    /// and a 16-color ANSI palette.
    #[allow(clippy::too_many_arguments)]
    pub fn from_ansi16(
        foreground: Rgb,
        background: Rgb,
        cursor: Rgb,
        selection_bg: Rgb,
        selection_fg: Option<Rgb>,
        search_match_bg: Rgb,
        search_active_bg: Rgb,
        ansi16: [Rgb; 16],
    ) -> Self {
        Self {
            foreground,
            background,
            cursor,
            selection_bg,
            selection_fg,
            search_match_bg,
            search_active_bg,
            palette: build_palette_256(&ansi16),
        }
    }

    /// Returns a copy with `foreground` replaced.
    #[must_use]
    pub fn with_foreground(mut self, color: Rgb) -> Self {
        self.foreground = color;
        self
    }

    /// Returns a copy with `background` replaced.
    #[must_use]
    pub fn with_background(mut self, color: Rgb) -> Self {
        self.background = color;
        self
    }

    /// Returns a copy with `cursor` replaced.
    #[must_use]
    pub fn with_cursor(mut self, color: Rgb) -> Self {
        self.cursor = color;
        self
    }

    /// Returns a copy with `selection_bg` replaced.
    #[must_use]
    pub fn with_selection_bg(mut self, color: Rgb) -> Self {
        self.selection_bg = color;
        self
    }

    /// Returns a copy with one palette entry `index` replaced.
    #[must_use]
    pub fn with_palette_color(mut self, index: u8, color: Rgb) -> Self {
        self.palette[usize::from(index)] = color;
        self
    }
}

/// Builds a standard xterm 256-color table from a 16-color ANSI base palette.
pub fn build_palette_256(ansi16: &[Rgb; 16]) -> [Rgb; 256] {
    const CUBE: [u8; 6] = [0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff];
    let mut table = [Rgb(0, 0, 0); 256];
    table[..16].copy_from_slice(ansi16);
    for (n, slot) in table[16..232].iter_mut().enumerate() {
        let r = CUBE[n / 36];
        let g = CUBE[(n / 6) % 6];
        let b = CUBE[n % 6];
        *slot = Rgb(r, g, b);
    }
    for (i, slot) in table[232..256].iter_mut().enumerate() {
        let v = (8 + i * 10) as u8;
        *slot = Rgb(v, v, v);
    }
    table
}

/// Relative luminance in `0.0..=1.0` per WCAG 2.1.
#[inline]
pub fn luminance(c: Color) -> f32 {
    #[inline]
    fn linearize(x: f32) -> f32 {
        if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
    }
    0.2126 * linearize(c.r) + 0.7152 * linearize(c.g) + 0.0722 * linearize(c.b)
}

/// Contrast ratio in `1.0..=21.0` per WCAG 2.1.
#[inline]
pub fn contrast_ratio(a: Color, b: Color) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Adjusts `fg` so its WCAG 2.1 contrast ratio against `bg` is at least `min_contrast`.
///
/// Follows Winc's minimum-contrast algorithm:
/// - Returns `fg` unchanged when `min_contrast <= 1.0`, `fg == bg` (concealed text), or contrast
///   already meets `min_contrast`.
/// - Pushes `fg` toward white if lighter than `bg` or black if darker, preserving hue via binary
///   search; flips to pure black/white only if the original side cannot achieve `min_contrast`.
pub fn ensure_contrast(fg: Color, bg: Color, min_contrast: f32) -> Color {
    const WHITE: Color = Color::hex(0xffffff);
    const BLACK: Color = Color::hex(0x000000);

    if min_contrast <= 1.0 || fg == bg || contrast_ratio(fg, bg) >= min_contrast {
        return fg;
    }
    let bg_lum = luminance(bg);
    let lighter = luminance(fg) > bg_lum;
    let (near, far) = if lighter { (WHITE, BLACK) } else { (BLACK, WHITE) };
    let near_c = contrast_ratio(near, bg);
    let far_c = contrast_ratio(far, bg);
    let toward = if near_c >= min_contrast || near_c >= far_c { near } else { far };
    if toward == far {
        return far;
    }
    let want_lighter = toward == WHITE;
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..12 {
        let mid = 0.5 * (lo + hi);
        let candidate = toward.mix(fg, mid);
        let past = (luminance(candidate) > bg_lum) == want_lighter;
        if past && contrast_ratio(candidate, bg) >= min_contrast {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    toward.mix(fg, hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_parse_and_palette() {
        assert_eq!(Rgb::parse("#f80"), Some(Rgb(0xff, 0x88, 0x00)));
        assert_eq!(Rgb::parse("#1a1b26"), Some(Rgb(0x1a, 0x1b, 0x26)));
        assert_eq!(Rgb::parse("rgb:ff/80/00"), Some(Rgb(0xff, 0x80, 0x00)));
        assert_eq!(Rgb::parse("white"), Some(Rgb(255, 255, 255)));
        assert_eq!(Rgb::parse("   "), None);

        let theme = TerminalTheme::from_name(TerminalThemeName::TokyoNight, true);
        assert_eq!(theme.palette[16], Rgb(0, 0, 0));
        assert_eq!(theme.palette[231], Rgb(255, 255, 255));
        assert_eq!(theme.palette[232], Rgb(8, 8, 8));
        assert_eq!(theme.palette[255], Rgb(238, 238, 238));
    }

    #[test]
    fn contrast_adjustment_respects_threshold() {
        let bg = Color::hex(0x1a1b26);
        let dim_blue = Color::hex(0x283050);
        assert!(contrast_ratio(dim_blue, bg) < 4.5);
        let boosted = ensure_contrast(dim_blue, bg, 4.5);
        assert!(contrast_ratio(boosted, bg) >= 4.4);
        // Same color stays unchanged (deliberate concealment).
        assert_eq!(ensure_contrast(bg, bg, 4.5), bg);
        // Disabled threshold stays unchanged.
        assert_eq!(ensure_contrast(dim_blue, bg, 1.0), dim_blue);
    }
}
