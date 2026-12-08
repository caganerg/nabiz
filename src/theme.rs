//! Colours and gradients. A [`Theme`] turns semantic roles ("muted",
//! "usage at 70 %", "temperature near TjMax") into styles, and degrades to
//! plain attributes when `NO_COLOR` is set.

use ratatui::style::{Color, Modifier, Style};

use crate::temp::Reading;
use crate::topology::CoreKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// A gradient: `(position in 0..=1, colour)`, positions ascending.
pub type Stops = [(f32, Rgb)];

// A calm, low-saturation palette (Nord-like) that reads well on dark and
// light backgrounds.
pub const BORDER: Rgb = Rgb(0x4c, 0x56, 0x6a);
pub const ACCENT: Rgb = Rgb(0x88, 0xc0, 0xd0);
pub const MUTED: Rgb = Rgb(0x7b, 0x84, 0x96);
pub const TRACK: Rgb = Rgb(0x43, 0x4c, 0x5e);
pub const CACHE: Rgb = Rgb(0x5e, 0x69, 0x82);
pub const P_CORE: Rgb = Rgb(0xb4, 0x8e, 0xad);
pub const E_CORE: Rgb = Rgb(0x8f, 0xbc, 0xbb);

/// Usage: green → yellow → orange → red.
pub const USAGE: &Stops = &[
    (0.0, Rgb(0xa3, 0xbe, 0x8c)),
    (0.5, Rgb(0xeb, 0xcb, 0x8b)),
    (0.8, Rgb(0xd0, 0x87, 0x70)),
    (1.0, Rgb(0xbf, 0x61, 0x6a)),
];

/// Temperature, on the chip-relative scale of [`crate::temp::Limits::heat`]:
/// cool blue → teal → warm amber → hot red.
pub const HEAT: &Stops = &[
    (0.0, Rgb(0x81, 0xa1, 0xc1)),
    (0.3, Rgb(0x8f, 0xbc, 0xbb)),
    (0.6, Rgb(0xeb, 0xcb, 0x8b)),
    (0.85, Rgb(0xd0, 0x87, 0x70)),
    (1.0, Rgb(0xbf, 0x61, 0x6a)),
];

/// Linear interpolation between gradient stops; `t` is clamped.
pub fn gradient(stops: &Stops, t: f32) -> Rgb {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let Some(&(_, first)) = stops.first() else {
        return Rgb(0, 0, 0);
    };
    let mut prev = (0.0, first);
    for &(pos, color) in stops {
        if t <= pos {
            let span = pos - prev.0;
            let f = if span > 0.0 { (t - prev.0) / span } else { 1.0 };
            return lerp(prev.1, color, f);
        }
        prev = (pos, color);
    }
    prev.1
}

fn lerp(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgb(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// Nearest colour in the xterm 256-colour palette (6×6×6 cube or grey ramp).
pub fn ansi256(Rgb(r, g, b): Rgb) -> u8 {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let level = |c: u8| match c {
        0..48 => 0,
        48..115 => 1,
        _ => (c - 35) / 40,
    };
    let dist = |(r2, g2, b2): (u8, u8, u8)| {
        let d = |x: u8, y: u8| (x as i32 - y as i32).pow(2);
        d(r, r2) + d(g, g2) + d(b, b2)
    };
    let (ri, gi, bi) = (level(r), level(g), level(b));
    let cube = (
        LEVELS[ri as usize],
        LEVELS[gi as usize],
        LEVELS[bi as usize],
    );
    let avg = ((r as u16 + g as u16 + b as u16) / 3) as u8;
    let gray_i = if avg > 238 {
        23
    } else {
        avg.saturating_sub(3) / 10
    };
    let gray = 8 + 10 * gray_i;
    if dist((gray, gray, gray)) < dist(cube) {
        232 + gray_i
    } else {
        16 + 36 * ri + 6 * gi + bi
    }
}

/// One of the 16 ANSI colours for `c`, chosen by hue rather than by
/// distance: the palette is muted, and the nearest of 16 colours to most of
/// it is a grey, which would lose the green → yellow → red of a usage bar.
/// Low-saturation colours become greys (never black, which vanishes on a
/// dark background); the rest take their hue's colour, the light variant
/// for light colours.
pub fn ansi16(Rgb(r, g, b): Rgb) -> Color {
    let (r, g, b) = (f32::from(r), f32::from(g), f32::from(b));
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let chroma = max - min;
    let light = (max + min) / 2.0;
    // HSL saturation.
    let sat = chroma / (255.0 - (2.0 * light - 255.0).abs()).max(1.0);
    if sat < 0.18 {
        return match light {
            l if l < 125.0 => Color::DarkGray,
            l if l < 200.0 => Color::Gray,
            _ => Color::White,
        };
    }
    let hue = if max == r {
        60.0 * ((g - b) / chroma).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / chroma) + 120.0
    } else {
        60.0 * ((r - g) / chroma) + 240.0
    };
    let bright = light >= 150.0;
    let pick = |dark: Color, lit: Color| if bright { lit } else { dark };
    match hue {
        h if h < 25.0 || h >= 330.0 => pick(Color::Red, Color::LightRed),
        h if h < 75.0 => pick(Color::Yellow, Color::LightYellow),
        h if h < 160.0 => pick(Color::Green, Color::LightGreen),
        h if h < 200.0 => pick(Color::Cyan, Color::LightCyan),
        h if h < 260.0 => pick(Color::Blue, Color::LightBlue),
        _ => pick(Color::Magenta, Color::LightMagenta),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// `NO_COLOR`: bars and text only.
    Mono,
    /// The 16 ANSI colours, for terminals such as the Linux console.
    Ansi16,
    Ansi256,
    TrueColor,
}

impl ColorMode {
    /// `NO_COLOR` set to any non-empty value wins (see no-color.org);
    /// `COLORTERM=truecolor|24bit` enables RGB. A `TERM` known to have only
    /// 16 colours (the Linux console, `*-16color`, `*-color`, …) gets
    /// those; anything else gets 256, which nearly every terminal has.
    pub fn detect(no_color: Option<&str>, colorterm: Option<&str>, term: Option<&str>) -> Self {
        if no_color.is_some_and(|v| !v.is_empty()) {
            ColorMode::Mono
        } else if matches!(colorterm, Some("truecolor" | "24bit")) {
            ColorMode::TrueColor
        } else if term.is_some_and(has_16_colors) {
            ColorMode::Ansi16
        } else {
            ColorMode::Ansi256
        }
    }
}

/// `TERM` values whose terminals show 8 or 16 colours, not 256.
fn has_16_colors(term: &str) -> bool {
    !term.contains("256color")
        && (matches!(term, "linux" | "cons25" | "ansi" | "rxvt" | "eterm")
            || term.ends_with("-16color")
            || term.ends_with("-8color")
            || term.ends_with("-color"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub mode: ColorMode,
}

impl Theme {
    pub fn new(mode: ColorMode) -> Self {
        Theme { mode }
    }

    pub fn mono(&self) -> bool {
        self.mode == ColorMode::Mono
    }

    pub fn color(&self, c: Rgb) -> Option<Color> {
        match self.mode {
            ColorMode::Mono => None,
            ColorMode::Ansi16 => Some(ansi16(c)),
            ColorMode::Ansi256 => Some(Color::Indexed(ansi256(c))),
            ColorMode::TrueColor => Some(Color::Rgb(c.0, c.1, c.2)),
        }
    }

    /// The colour at `t` along `stops`. With 16 colours there is nothing to
    /// blend into (a mix of two hues is often a grey), so it is the colour of
    /// the nearest stop instead, and gradients step from one to the next.
    pub fn gradient(&self, stops: &Stops, t: f32) -> Rgb {
        if self.mode != ColorMode::Ansi16 {
            return gradient(stops, t);
        }
        let t = if t.is_finite() { t } else { 0.0 };
        stops
            .iter()
            .min_by(|a, b| (a.0 - t).abs().total_cmp(&(b.0 - t).abs()))
            .map_or(Rgb(0, 0, 0), |&(_, c)| c)
    }

    pub fn fg(&self, c: Rgb) -> Style {
        self.color(c)
            .map_or_else(Style::new, |c| Style::new().fg(c))
    }

    /// Secondary text. Mono mode keeps plain text for legibility.
    pub fn muted(&self) -> Style {
        self.fg(MUTED)
    }

    pub fn border(&self) -> Style {
        self.fg(BORDER)
    }

    pub fn title(&self) -> Style {
        self.fg(ACCENT).add_modifier(Modifier::BOLD)
    }

    pub fn accent(&self) -> Style {
        self.fg(ACCENT)
    }

    pub fn bold(&self) -> Style {
        Style::new().add_modifier(Modifier::BOLD)
    }

    pub fn dim(&self) -> Style {
        Style::new().add_modifier(Modifier::DIM)
    }

    pub fn track(&self) -> Style {
        if self.mono() {
            Style::new().add_modifier(Modifier::DIM)
        } else {
            self.fg(TRACK)
        }
    }

    pub fn usage(&self, frac: f32) -> Style {
        self.fg(self.gradient(USAGE, frac))
    }

    pub fn heat(&self, r: &Reading) -> Style {
        let style = self.fg(self.gradient(HEAT, r.heat()));
        if r.critical() {
            style.add_modifier(Modifier::BOLD)
        } else {
            style
        }
    }

    pub fn kind(&self, kind: CoreKind) -> Style {
        match kind {
            CoreKind::Performance => self.fg(P_CORE),
            CoreKind::Efficiency => self.fg(E_CORE),
            CoreKind::Uniform => self.accent(),
        }
        .add_modifier(Modifier::BOLD)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradient_endpoints_and_midpoints() {
        let stops: &Stops = &[(0.0, Rgb(0, 0, 0)), (1.0, Rgb(200, 100, 50))];
        assert_eq!(gradient(stops, 0.0), Rgb(0, 0, 0));
        assert_eq!(gradient(stops, 1.0), Rgb(200, 100, 50));
        assert_eq!(gradient(stops, 0.5), Rgb(100, 50, 25));
        assert_eq!(gradient(stops, -3.0), Rgb(0, 0, 0));
        assert_eq!(gradient(stops, 9.0), Rgb(200, 100, 50));
        assert_eq!(gradient(stops, f32::NAN), Rgb(0, 0, 0));
        assert_eq!(gradient(USAGE, 0.5), USAGE[1].1);
    }

    #[test]
    fn ansi256_mapping() {
        assert_eq!(ansi256(Rgb(0, 0, 0)), 16);
        assert_eq!(ansi256(Rgb(255, 255, 255)), 231);
        assert_eq!(ansi256(Rgb(255, 0, 0)), 196);
        assert_eq!(ansi256(Rgb(128, 128, 128)), 244);
        assert_eq!(ansi256(Rgb(0x5f, 0x87, 0xaf)), 67);
    }

    #[test]
    fn color_mode_detection() {
        assert_eq!(
            ColorMode::detect(Some("1"), Some("truecolor"), None),
            ColorMode::Mono
        );
        // An empty NO_COLOR does not disable colour.
        assert_eq!(
            ColorMode::detect(Some(""), Some("truecolor"), None),
            ColorMode::TrueColor
        );
        assert_eq!(
            ColorMode::detect(None, Some("24bit"), None),
            ColorMode::TrueColor
        );
        assert_eq!(ColorMode::detect(None, None, None), ColorMode::Ansi256);
        let term = |t| ColorMode::detect(None, None, Some(t));
        for t in ["linux", "xterm-16color", "xterm-color", "rxvt", "ansi"] {
            assert_eq!(term(t), ColorMode::Ansi16, "{t}");
        }
        for t in ["xterm-256color", "tmux-256color", "xterm", "screen", "foot"] {
            assert_eq!(term(t), ColorMode::Ansi256, "{t}");
        }
        // NO_COLOR and truecolor still win over TERM.
        assert_eq!(
            ColorMode::detect(Some("1"), None, Some("linux")),
            ColorMode::Mono
        );
        assert_eq!(
            ColorMode::detect(None, Some("truecolor"), Some("linux")),
            ColorMode::TrueColor
        );
    }

    #[test]
    fn ansi16_keeps_the_palette_meaning() {
        // Greys stay grey and are never black.
        assert_eq!(ansi16(BORDER), Color::DarkGray);
        assert_eq!(ansi16(TRACK), Color::DarkGray);
        assert_eq!(ansi16(CACHE), Color::DarkGray);
        assert_eq!(ansi16(MUTED), Color::Gray);
        assert_eq!(ansi16(Rgb(0, 0, 0)), Color::DarkGray);
        assert_eq!(ansi16(Rgb(255, 255, 255)), Color::White);
        // Usage runs green → yellow → orange → red.
        let usage: Vec<Color> = USAGE.iter().map(|&(_, c)| ansi16(c)).collect();
        assert_eq!(
            usage,
            [
                Color::LightGreen,
                Color::LightYellow,
                Color::LightRed,
                Color::Red
            ]
        );
        // Heat runs blue → cyan → yellow → orange → red.
        let heat: Vec<Color> = HEAT.iter().map(|&(_, c)| ansi16(c)).collect();
        assert_eq!(
            heat,
            [
                Color::LightBlue,
                Color::LightCyan,
                Color::LightYellow,
                Color::LightRed,
                Color::Red
            ]
        );
        assert_eq!(ansi16(ACCENT), Color::LightCyan);
        assert_eq!(ansi16(P_CORE), Color::LightMagenta);
        assert_eq!(ansi16(E_CORE), Color::LightCyan);
        // No point along either gradient falls to a grey.
        let t = Theme::new(ColorMode::Ansi16);
        for stops in [USAGE, HEAT] {
            for i in 0..=100 {
                let c = ansi16(t.gradient(stops, i as f32 / 100.0));
                assert!(
                    !matches!(c, Color::DarkGray | Color::Gray | Color::White),
                    "{i}% → {c:?}"
                );
            }
        }
        // Usage steps at the midpoints between stops.
        let at = |f: f32| t.usage(f).fg.unwrap();
        assert_eq!(at(0.2), Color::LightGreen);
        assert_eq!(at(0.3), Color::LightYellow);
        assert_eq!(at(0.7), Color::LightRed);
        assert_eq!(at(0.95), Color::Red);
        // Other modes still blend.
        let rgb = Theme::new(ColorMode::TrueColor);
        assert_eq!(rgb.gradient(USAGE, 0.25), gradient(USAGE, 0.25));
        // Pure primaries.
        assert_eq!(ansi16(Rgb(200, 0, 0)), Color::Red);
        assert_eq!(ansi16(Rgb(0, 0, 200)), Color::Blue);
        assert_eq!(ansi16(Rgb(0, 160, 0)), Color::Green);
    }

    #[test]
    fn mono_theme_has_no_colors() {
        let t = Theme::new(ColorMode::Mono);
        assert_eq!(t.usage(0.9).fg, None);
        assert_eq!(t.border().fg, None);
        assert!(t.track().add_modifier.contains(Modifier::DIM));
    }
}
