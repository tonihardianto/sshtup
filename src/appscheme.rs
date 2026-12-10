//! Colour schemes for the app itself (the terminal has its own, in `schemes.rs`). Each one is the dozen colours the
//! whole interface is built from. The Claude ones follow Anthropic's brand colours (warm greys, terracotta accent). Nord, Dracula, Solarized, Gruvbox, Catppuccin and Tokyo Night are community themes
//! that belong to their authors; the accents here are nudged so white text stays readable on them.

pub struct Palette {
    pub name: &'static str,
    /// Whether the scheme is a light one (picks egui's light base widgets and the light variant of fixed colours).
    pub light: bool,
    pub bg_window: u32,
    pub bg_content: u32,
    pub card: u32,
    pub card_hover: u32,
    pub hover: u32,
    pub border: u32,
    pub text: u32,
    pub muted: u32,
    pub blue: u32,
    pub green: u32,
    pub red: u32,
    pub amber: u32,
}

const fn p(name: &'static str, light: bool, c: [u32; 12]) -> Palette {
    Palette { name, light, bg_window: c[0], bg_content: c[1], card: c[2], card_hover: c[3], hover: c[4], border: c[5], text: c[6], muted: c[7], blue: c[8], green: c[9], red: c[10], amber: c[11] }
}

/// Order of `c`: window, content, card, card hover, hover, border, text, muted, blue, green, red, amber.
pub const SCHEMES: &[Palette] = &[
    p("SSHTUP Legacy Dark", false, [0x1A1A1A, 0x141414, 0x191919, 0x222222, 0x2C2C2C, 0x2E2E2E, 0xE8E8E8, 0x9A9A9A, 0xB9740F, 0x5BC27F, 0xF24E50, 0xE8A23A]),
    p("Claude Dark", false, [0x141413, 0x1F1E1D, 0x2B2A27, 0x34332F, 0x403E3A, 0x3A3834, 0xF0EEE6, 0xA8A59A, 0xC4633F, 0x8FA874, 0xE0675F, 0xE0B04A]),
    p("Claude Light", true, [0xEDEBE1, 0xFAF9F5, 0xFFFFFF, 0xF3F1E9, 0xE8E6DC, 0xDEDBD0, 0x141413, 0x6B6960, 0xC4633F, 0x5A6E42, 0xC23B35, 0x946A12]),
    p("Nord", false, [0x242933, 0x2E3440, 0x3B4252, 0x434C5E, 0x4C566A, 0x4C566A, 0xECEFF4, 0x9AA5BA, 0x5E81AC, 0xA3BE8C, 0xD9747E, 0xEBCB8B]),
    p("Dracula", false, [0x1E1F29, 0x282A36, 0x343746, 0x3D4052, 0x4A4E65, 0x44475A, 0xF8F8F2, 0xA3A9C9, 0x7B5FD1, 0x50FA7B, 0xFF5555, 0xFFB86C]),
    p("Solarized Dark", false, [0x00212B, 0x002B36, 0x073642, 0x0D4150, 0x17505F, 0x1B4D5B, 0xEEE8D5, 0x93A1A1, 0x268BD2, 0x859900, 0xF0504D, 0xB58900]),
    p("Solarized Light", true, [0xEEE8D5, 0xFDF6E3, 0xFFFBEF, 0xF3ECD6, 0xE5DEC6, 0xDDD6BD, 0x073642, 0x586E75, 0x268BD2, 0x5E7600, 0xC62B28, 0x946A00]),
    p("Gruvbox Dark", false, [0x1D2021, 0x282828, 0x3C3836, 0x45403D, 0x5A524C, 0x504945, 0xEBDBB2, 0xA89984, 0x3E7F83, 0xB8BB26, 0xFB4934, 0xFABD2F]),
    p("Catppuccin Mocha", false, [0x11111B, 0x1E1E2E, 0x313244, 0x3A3B4F, 0x45475A, 0x3F4157, 0xCDD6F4, 0x9399B2, 0x4F7DE0, 0xA6E3A1, 0xF38BA8, 0xF9E2AF]),
    p("Catppuccin Latte", true, [0xE6E9EF, 0xEFF1F5, 0xFFFFFF, 0xE6E9EF, 0xDCE0E8, 0xCCD0DA, 0x4C4F69, 0x6C6F85, 0x1E66F5, 0x2F8A1F, 0xD20F39, 0xB7600B]),
    p("Tokyo Night", false, [0x16161E, 0x1A1B26, 0x24283B, 0x2F344D, 0x3B4261, 0x33395A, 0xC0CAF5, 0x8089B5, 0x4A6BD6, 0x9ECE6A, 0xF7768E, 0xE0AF68]),
];

/// The scheme called `name`, if there is one. The empty name (and any unknown one) means the default look.
pub fn find(name: &str) -> Option<usize> {
    SCHEMES.iter().position(|s| s.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lum(c: u32) -> f64 {
        let f = |v: u32| {
            let v = v as f64 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f((c >> 16) & 255) + 0.7152 * f((c >> 8) & 255) + 0.0722 * f(c & 255)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn every_scheme_is_readable() {
        for s in SCHEMES {
            for (what, fg, bg, min) in [
                ("text on card", s.text, s.card, 7.0),
                ("text on content", s.text, s.bg_content, 7.0),
                ("muted on card", s.muted, s.card, 3.5),
                ("muted on content", s.muted, s.bg_content, 3.5),
                ("white on blue", 0xFFFFFF, s.blue, 3.4),
                ("green on card", s.green, s.card, 3.0),
                ("red on card", s.red, s.card, 3.0),
                ("amber on card", s.amber, s.card, 3.0),
            ] {
                let c = contrast(fg, bg);
                assert!(c >= min, "{}: {what} has contrast {c:.2}, needs {min}", s.name);
            }
        }
    }

    #[test]
    fn light_schemes_are_light_and_dark_ones_dark() {
        for s in SCHEMES {
            assert_eq!(lum(s.bg_content) > 0.4, s.light, "{}", s.name);
            assert_eq!(lum(s.text) < 0.4, s.light, "{}: text should be {} than the background", s.name, if s.light { "darker" } else { "lighter" });
        }
    }

    #[test]
    fn surfaces_step_apart() {
        for s in SCHEMES {
            let l = |c| lum(c);
            // window, content and card must be told apart, and hover must differ from the card
            assert!((l(s.bg_window) - l(s.bg_content)).abs() > 0.0005 || s.bg_window != s.bg_content, "{}", s.name);
            assert_ne!(s.card, s.bg_content, "{}", s.name);
            assert_ne!(s.hover, s.card, "{}", s.name);
        }
    }

    #[test]
    fn names_are_unique_and_found() {
        for (i, s) in SCHEMES.iter().enumerate() {
            assert_eq!(find(s.name), Some(i));
        }
        assert_eq!(find(""), None);
        assert_eq!(find("nope"), None);
    }
}
