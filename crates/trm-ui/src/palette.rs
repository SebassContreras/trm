//! Maps terminal colors (named, indexed, true-color) to RGB. Colors the program changed
//! with OSC sequences take precedence over the defaults here.

use alacritty_terminal::{
    term::color::Colors,
    vte::ansi::{Color, Rgb},
};

pub const FOREGROUND: Rgb = Rgb {
    r: 0xcc,
    g: 0xcc,
    b: 0xcc,
};
pub const BACKGROUND: Rgb = Rgb {
    r: 0x1e,
    g: 0x1e,
    b: 0x1e,
};

const ANSI: [u32; 16] = [
    0x1e1e1e, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, // normal
    0x666666, 0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff, // bright
];

const CUBE_STEPS: [u8; 6] = [0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff];

fn from_hex(value: u32) -> Rgb {
    Rgb {
        r: (value >> 16) as u8,
        g: (value >> 8) as u8,
        b: value as u8,
    }
}

fn dimmed(color: Rgb) -> Rgb {
    let scale = |c: u8| (u16::from(c) * 2 / 3) as u8;
    Rgb {
        r: scale(color.r),
        g: scale(color.g),
        b: scale(color.b),
    }
}

fn default_for(index: usize) -> Rgb {
    match index {
        0..=15 => from_hex(ANSI[index]),
        16..=231 => {
            let n = index - 16;
            Rgb {
                r: CUBE_STEPS[n / 36],
                g: CUBE_STEPS[(n / 6) % 6],
                b: CUBE_STEPS[n % 6],
            }
        }
        232..=255 => {
            let level = 8 + 10 * (index - 232) as u8;
            Rgb {
                r: level,
                g: level,
                b: level,
            }
        }
        257 => BACKGROUND,
        259..=266 => dimmed(from_hex(ANSI[index - 259])),
        268 => dimmed(FOREGROUND),
        // Foreground (256), cursor (258), bright foreground (267) and anything unknown.
        _ => FOREGROUND,
    }
}

pub fn resolve(color: Color, overrides: &Colors) -> Rgb {
    let index = match color {
        Color::Spec(rgb) => return rgb,
        Color::Named(name) => name as usize,
        Color::Indexed(index) => usize::from(index),
    };
    overrides[index].unwrap_or_else(|| default_for(index))
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::vte::ansi::NamedColor;

    use super::*;

    #[test]
    fn indexed_colors_cover_cube_and_grayscale() {
        let none = Colors::default();
        assert_eq!(resolve(Color::Indexed(1), &none), from_hex(0xcd3131));
        assert_eq!(resolve(Color::Indexed(16), &none), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(
            resolve(Color::Indexed(231), &none),
            Rgb {
                r: 255,
                g: 255,
                b: 255
            }
        );
        assert_eq!(
            resolve(Color::Indexed(196), &none),
            Rgb { r: 255, g: 0, b: 0 }
        );
        assert_eq!(
            resolve(Color::Indexed(232), &none),
            Rgb { r: 8, g: 8, b: 8 }
        );
        assert_eq!(
            resolve(Color::Indexed(255), &none),
            Rgb {
                r: 238,
                g: 238,
                b: 238
            }
        );
    }

    #[test]
    fn named_defaults_and_true_color() {
        let none = Colors::default();
        assert_eq!(
            resolve(Color::Named(NamedColor::Foreground), &none),
            FOREGROUND
        );
        assert_eq!(
            resolve(Color::Named(NamedColor::Background), &none),
            BACKGROUND
        );
        assert_eq!(
            resolve(Color::Named(NamedColor::Red), &none),
            from_hex(0xcd3131)
        );
        let spec = Rgb { r: 1, g: 2, b: 3 };
        assert_eq!(resolve(Color::Spec(spec), &none), spec);
    }

    #[test]
    fn program_overrides_win() {
        let mut colors = Colors::default();
        let custom = Rgb { r: 9, g: 9, b: 9 };
        colors[NamedColor::Red] = Some(custom);
        assert_eq!(resolve(Color::Named(NamedColor::Red), &colors), custom);
        assert_eq!(resolve(Color::Indexed(1), &colors), custom);
    }
}
