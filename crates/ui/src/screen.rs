//! Terminal screen: feeds PTY bytes to `alacritty_terminal` and exposes the visible grid.

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor};

pub const DEFAULT_FG: u32 = 0xd0d0d0;
pub const DEFAULT_BG: u32 = 0x101010;

/// xterm colours 0-15.
const ANSI: [u32; 16] = [
    0x000000, 0xcd0000, 0x00cd00, 0xcdcd00, 0x0000ee, 0xcd00cd, 0x00cdcd, 0xe5e5e5, //
    0x7f7f7f, 0xff0000, 0x00ff00, 0xffff00, 0x5c5cff, 0xff00ff, 0x00ffff, 0xffffff,
];

#[derive(Clone, Copy)]
struct Size {
    rows: usize,
    cols: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// One visible cell. Colours are 0xRRGGBB. `bg` is None for the default background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glyph {
    pub c: char,
    pub fg: u32,
    pub bg: Option<u32>,
}

pub struct Screen {
    term: Term<VoidListener>,
    parser: Processor,
}

impl Screen {
    pub fn new(rows: usize, cols: usize) -> Self {
        Screen {
            term: Term::new(Config::default(), &Size { rows, cols }, VoidListener),
            parser: Processor::new(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.term.resize(Size { rows, cols });
    }

    pub fn rows(&self) -> usize {
        self.term.screen_lines()
    }

    /// Visible cells of row `row`. Wide-char spacer cells are left out.
    pub fn row(&self, row: usize) -> Vec<Glyph> {
        let grid = self.term.grid();
        (0..self.term.columns())
            .map(|col| &grid[Line(row as i32)][Column(col)])
            .filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER))
            .map(|cell| Glyph {
                c: cell.c,
                fg: rgb(cell.fg, DEFAULT_FG),
                bg: match cell.bg {
                    Color::Named(NamedColor::Background) => None,
                    other => Some(rgb(other, DEFAULT_BG)),
                },
            })
            .collect()
    }
}

// ponytail: 256-colour cube and dim/bold variants fall back to the default colours.
fn rgb(c: Color, default: u32) -> u32 {
    match c {
        Color::Spec(rgb) => (rgb.r as u32) << 16 | (rgb.g as u32) << 8 | rgb.b as u32,
        Color::Indexed(i) if (i as usize) < 16 => ANSI[i as usize],
        Color::Indexed(_) => default,
        Color::Named(n) => match n as usize {
            i if i < 16 => ANSI[i],
            256 => DEFAULT_FG,
            257 => DEFAULT_BG,
            _ => default,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_and_cursor_moves_land_in_the_grid() {
        let mut s = Screen::new(3, 10);
        // Red "hi", then move to row 2 col 3 and write "x".
        s.feed(b"\x1b[31mhi\x1b[0m\x1b[2;3Hx");
        let row0 = s.row(0);
        assert_eq!((row0[0].c, row0[0].fg), ('h', ANSI[1]));
        assert_eq!((row0[1].c, row0[1].fg), ('i', ANSI[1]));
        assert_eq!(row0[2].fg, DEFAULT_FG);
        assert_eq!(s.row(1)[2].c, 'x');
        assert_eq!(s.row(1)[2].bg, None);
    }
}
