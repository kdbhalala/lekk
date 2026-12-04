//! Terminal screen: feeds PTY bytes to `alacritty_terminal` and exposes the visible grid.

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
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
    /// Live chunks held back until the scrollback arrives. None once it has.
    pending: Option<Vec<(u64, Vec<u8>)>>,
    /// Seq of the last chunk the scrollback held. Live chunks up to it are already shown.
    shown: u64,
}

impl Screen {
    pub fn new(rows: usize, cols: usize) -> Self {
        Screen {
            term: Term::new(Config::default(), &Size { rows, cols }, VoidListener),
            parser: Processor::new(),
            pending: Some(Vec::new()),
            shown: 0,
        }
    }

    /// Live chunk `seq`. Held back until `backfill` so it lands after the scrollback.
    pub fn live(&mut self, seq: u64, bytes: &[u8]) {
        match &mut self.pending {
            Some(buf) => buf.push((seq, bytes.to_vec())),
            // seq 0 comes from a daemon without seq numbers: always show it.
            None if seq != 0 && seq <= self.shown => {}
            None => self.feed(bytes),
        }
    }

    /// Feed the scrollback, which ends with chunk `seq`, then the held-back chunks it lacks.
    pub fn backfill(&mut self, seq: u64, scrollback: &[u8]) {
        self.feed(scrollback);
        self.shown = seq;
        for (seq, bytes) in self.pending.take().unwrap_or_default() {
            self.live(seq, &bytes);
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.term.resize(Size { rows, cols });
    }

    /// True when the program asked for application cursor keys (ESC O A instead of ESC [ A).
    pub fn app_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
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

/// Bytes a terminal sends for one key press. `key` is the GPUI key name, `text` the typed text.
/// None for keys a terminal does not send, such as Cmd shortcuts.
// ponytail: no Alt/Meta prefix, function keys or Shift+Tab. Add them when an agent needs them.
pub fn key_bytes(key: &str, text: Option<&str>, ctrl: bool, app_cursor: bool) -> Option<String> {
    let arrow = |c: char| Some(format!("\x1b{}{c}", if app_cursor { 'O' } else { '[' }));
    match key {
        "enter" => Some("\r".into()),
        "backspace" => Some("\x7f".into()),
        "tab" => Some("\t".into()),
        "escape" => Some("\x1b".into()),
        "up" => arrow('A'),
        "down" => arrow('B'),
        "right" => arrow('C'),
        "left" => arrow('D'),
        k if ctrl => match k.as_bytes() {
            [c @ b'a'..=b'z'] => Some(((c - b'a' + 1) as char).to_string()),
            _ => None,
        },
        // Some synthetic key events carry no text; a one-character key name is the text then.
        k => match text.filter(|t| !t.is_empty()) {
            Some(t) => Some(t.to_owned()),
            None if k.chars().count() == 1 => Some(k.to_owned()),
            None => None,
        },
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
        s.backfill(0, b"\x1b[31mhi\x1b[0m\x1b[2;3Hx");
        let row0 = s.row(0);
        assert_eq!((row0[0].c, row0[0].fg), ('h', ANSI[1]));
        assert_eq!((row0[1].c, row0[1].fg), ('i', ANSI[1]));
        assert_eq!(row0[2].fg, DEFAULT_FG);
        assert_eq!(s.row(1)[2].c, 'x');
        assert_eq!(s.row(1)[2].bg, None);
    }

    #[test]
    fn keys_map_to_terminal_bytes() {
        assert_eq!(
            key_bytes("a", Some("a"), false, false).as_deref(),
            Some("a")
        );
        assert_eq!(
            key_bytes("enter", None, false, false).as_deref(),
            Some("\r")
        );
        assert_eq!(
            key_bytes("backspace", None, false, false).as_deref(),
            Some("\x7f")
        );
        assert_eq!(
            key_bytes("escape", None, false, false).as_deref(),
            Some("\x1b")
        );
        assert_eq!(
            key_bytes("up", None, false, false).as_deref(),
            Some("\x1b[A")
        );
        assert_eq!(
            key_bytes("down", None, false, true).as_deref(),
            Some("\x1bOB")
        );
        assert_eq!(
            key_bytes("c", Some("c"), true, false).as_deref(),
            Some("\x03")
        );
        assert_eq!(key_bytes("z", None, true, false).as_deref(), Some("\x1a"));
        assert_eq!(key_bytes("f1", None, false, false), None);
        assert_eq!(key_bytes("x", None, false, false).as_deref(), Some("x"));
        // The program turns on app cursor mode; the screen reports it.
        let mut s = Screen::new(2, 10);
        s.backfill(0, b"\x1b[?1h");
        assert!(s.app_cursor());
    }

    #[test]
    fn live_output_waits_for_scrollback_and_skips_what_it_holds() {
        let text = |s: &Screen| s.row(0).iter().map(|g| g.c).collect::<String>();
        let mut s = Screen::new(2, 20);
        s.live(2, b"b");
        s.live(3, b"c");
        assert_eq!(text(&s).trim_end(), "");
        // The scrollback already holds chunks 1 and 2, so live chunk 2 is dropped.
        s.backfill(2, b"ab");
        s.live(2, b"X");
        s.live(4, b"d");
        assert_eq!(text(&s).trim_end(), "abcd");
        // A daemon without seq numbers sends 0 everywhere: nothing is dropped.
        let mut old = Screen::new(2, 20);
        old.live(0, b"y");
        old.backfill(0, b"x");
        old.live(0, b"z");
        assert_eq!(text(&old).trim_end(), "xyz");
    }
}
