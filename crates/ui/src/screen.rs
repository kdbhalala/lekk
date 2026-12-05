//! Terminal screen: feeds PTY bytes to `alacritty_terminal` and exposes the visible grid.

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor};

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
        let narrower = cols < self.term.columns();
        self.term.resize(Size { rows, cols });
        if !narrower {
            return;
        }

        // Reflow can push the start of a wrapped line into history even if the
        // viewport still has empty rows below the cursor. Recover only that
        // prefix, and only when no live content or cursor position will be lost.
        let grid = self.term.grid();
        let cursor = grid.cursor.point.line.0 as usize;
        let spare = (cursor + 1..rows)
            .rev()
            .take_while(|&row| grid[Line(row as i32)].is_clear())
            .count();
        let prefix = (1..=spare.min(grid.history_size()))
            .take_while(|&row| {
                grid[Line(-(row as i32))][Column(cols - 1)]
                    .flags
                    .contains(Flags::WRAPLINE)
            })
            .count();
        if prefix != 0 {
            self.term.resize(Size {
                rows: rows + prefix,
                cols,
            });
            self.term.resize(Size { rows, cols });
        }
    }

    /// True when the program asked for application cursor keys (ESC O A instead of ESC [ A).
    pub fn app_cursor(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    pub fn rows(&self) -> usize {
        self.term.screen_lines()
    }

    /// True when a full-screen program uses the alternate screen, which has no scrollback.
    pub fn alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Scroll the view `lines` into the scrollback (positive) or back towards the live screen.
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// The scrollback and the screen as text. A wrapped line stays one line.
    pub fn text(&self) -> String {
        let grid = self.term.grid();
        let cols = self.term.columns();
        let mut out = String::new();
        for line in -(grid.history_size() as i32)..self.rows() as i32 {
            let row = &grid[Line(line)];
            let mut text: String = (0..cols).map(|c| &row[Column(c)])
                .filter(|cell| !cell.flags.contains(Flags::WIDE_CHAR_SPACER)).map(|cell| cell.c).collect();
            if row[Column(cols - 1)].flags.contains(Flags::WRAPLINE) {
                out.push_str(&text);
            } else {
                text.truncate(text.trim_end().len());
                out.push_str(&text);
                out.push('\n');
            }
        }
        out.truncate(out.trim_end().len());
        out
    }

    /// Visible cells of row `row`. Wide-char spacer cells are left out.
    pub fn row(&self, row: usize) -> Vec<Glyph> {
        self.themed_row(row, DEFAULT_FG, DEFAULT_BG, None)
    }

    pub fn themed_row(&self, row: usize, fg: u32, bg: u32, cursor_colour: Option<u32>) -> Vec<Glyph> {
        let line = row as i32 - self.term.grid().display_offset() as i32;
        let cursor = cursor_colour.and_then(|colour| {
            let cursor = self.term.renderable_content().cursor;
            (cursor.shape != CursorShape::Hidden && cursor.point.line.0 == line)
                .then_some((cursor.point.column.0, colour))
        });
        let grid = self.term.grid();
        (0..self.term.columns())
            .filter_map(|col| {
                let cell = &grid[Line(line)][Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    return None;
                }
                let highlight = cursor.filter(|(position, _)| *position == col).map(|(_, colour)| colour);
                Some(Glyph {
                    c: cell.c,
                    fg: if highlight.is_some() { bg } else { rgb(cell.fg, fg) },
                    bg: highlight.or_else(|| match cell.bg {
                        Color::Named(NamedColor::Background) => None,
                        other => Some(rgb(other, bg)),
                    }),
                })
            })
            .collect()
    }
}

/// Bytes a terminal sends for one key press. `key` is the GPUI key name, `text` the typed text.
/// None for keys a terminal does not send, such as Cmd shortcuts.
pub fn key_bytes(
    key: &str,
    text: Option<&str>,
    ctrl: bool,
    shift: bool,
    alt: bool,
    app_cursor: bool,
) -> Option<String> {
    let cursor = |c| format!("\x1b{}{c}", if app_cursor { 'O' } else { '[' });
    let mut bytes = match key {
        "enter" => "\r".into(),
        "backspace" => "\x7f".into(),
        "tab" if shift => "\x1b[Z".into(),
        "tab" => "\t".into(),
        "escape" => "\x1b".into(),
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
        "insert" => "\x1b[2~".into(),
        "delete" => "\x1b[3~".into(),
        "pageup" => "\x1b[5~".into(),
        "pagedown" => "\x1b[6~".into(),
        "f1" => "\x1bOP".into(),
        "f2" => "\x1bOQ".into(),
        "f3" => "\x1bOR".into(),
        "f4" => "\x1bOS".into(),
        "f5" => "\x1b[15~".into(),
        "f6" => "\x1b[17~".into(),
        "f7" => "\x1b[18~".into(),
        "f8" => "\x1b[19~".into(),
        "f9" => "\x1b[20~".into(),
        "f10" => "\x1b[21~".into(),
        "f11" => "\x1b[23~".into(),
        "f12" => "\x1b[24~".into(),
        k if ctrl => match k.as_bytes() {
            [c @ b'a'..=b'z'] => ((c - b'a' + 1) as char).to_string(),
            _ => return None,
        },
        // GPUI's typed text includes Option's layout substitutions. Meta uses the base key.
        "space" if alt => " ".into(),
        k if alt && k.chars().count() == 1 => {
            if shift {
                k.to_ascii_uppercase()
            } else {
                k.to_owned()
            }
        }
        // Some synthetic key events carry no text; a one-character key name is the text then.
        k => match text.filter(|t| !t.is_empty()) {
            Some(t) => t.to_owned(),
            None if k.chars().count() == 1 => k.to_owned(),
            None => return None,
        },
    };
    if alt {
        bytes.insert(0, '\x1b');
    }
    Some(bytes)
}

// ponytail: 256-colour cube and dim/bold variants fall back to the default colours.
fn rgb(c: Color, default: u32) -> u32 {
    match c {
        Color::Spec(rgb) => (rgb.r as u32) << 16 | (rgb.g as u32) << 8 | rgb.b as u32,
        Color::Indexed(i) if (i as usize) < 16 => ANSI[i as usize],
        Color::Indexed(_) => default,
        Color::Named(n) => match n as usize {
            i if i < 16 => ANSI[i],
            _ => default,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrowing_a_screen_keeps_both_rows_of_wrapped_output_visible() {
        let mut s = Screen::new(8, 20);
        s.backfill(0, b"abcdefghijklmnop\r\n");
        s.resize(8, 10);

        let text = |row| s.row(row).iter().map(|g| g.c).collect::<String>();
        assert_eq!(text(0), "abcdefghij");
        assert_eq!(text(1).trim_end(), "klmnop");
        assert_eq!(s.rows(), 8);
    }

    #[test]
    fn narrowing_a_full_screen_keeps_newest_output_visible() {
        let mut s = Screen::new(3, 20);
        s.backfill(0, b"abcdefghijklmnop\r\nnext line\r\nlast line");
        s.resize(3, 10);

        let text = |row| s.row(row).iter().map(|g| g.c).collect::<String>();
        assert_eq!(text(0).trim_end(), "klmnop");
        assert_eq!(text(2).trim_end(), "last line");
    }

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
    fn theme_uses_default_colours_and_honours_cursor_visibility() {
        let mut screen = Screen::new(2, 10);
        screen.backfill(0, b"a\x1b[31mb");
        let row = screen.themed_row(0, 0x222530, 0xf1f3f6, Some(0x294db0));
        assert_eq!(row[0].fg, 0x222530);
        assert_eq!(row[1].fg, ANSI[1]);
        assert_eq!((row[2].fg, row[2].bg), (0xf1f3f6, Some(0x294db0)));
        screen.live(1, b"\x1b[?25l");
        assert_eq!(screen.themed_row(0, 0x222530, 0xf1f3f6, Some(0x294db0))[2].bg, None);
    }

    #[test]
    fn keys_map_to_terminal_bytes() {
        for (key, text, expected) in [
            ("a", Some("a"), "a"),
            ("enter", None, "\r"),
            ("backspace", None, "\x7f"),
            ("tab", None, "\t"),
            ("escape", None, "\x1b"),
            ("up", None, "\x1b[A"),
            ("x", None, "x"),
            ("home", None, "\x1b[H"),
            ("end", None, "\x1b[F"),
            ("insert", None, "\x1b[2~"),
            ("delete", None, "\x1b[3~"),
            ("pageup", None, "\x1b[5~"),
            ("pagedown", None, "\x1b[6~"),
            ("f1", None, "\x1bOP"),
            ("f2", None, "\x1bOQ"),
            ("f3", None, "\x1bOR"),
            ("f4", None, "\x1bOS"),
            ("f5", None, "\x1b[15~"),
            ("f6", None, "\x1b[17~"),
            ("f7", None, "\x1b[18~"),
            ("f8", None, "\x1b[19~"),
            ("f9", None, "\x1b[20~"),
            ("f10", None, "\x1b[21~"),
            ("f11", None, "\x1b[23~"),
            ("f12", None, "\x1b[24~"),
        ] {
            assert_eq!(
                key_bytes(key, text, false, false, false, false).as_deref(),
                Some(expected),
                "{key}"
            );
        }
        for (key, expected) in [("down", "\x1bOB"), ("home", "\x1bOH"), ("end", "\x1bOF")] {
            assert_eq!(
                key_bytes(key, None, false, false, false, true).as_deref(),
                Some(expected)
            );
        }
        for (key, expected) in [("c", "\x03"), ("z", "\x1a")] {
            assert_eq!(
                key_bytes(key, None, true, false, false, false).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            key_bytes("tab", None, false, true, false, false).as_deref(),
            Some("\x1b[Z")
        );
        assert_eq!(
            key_bytes("b", Some("∫"), false, false, true, false).as_deref(),
            Some("\x1bb")
        );
        assert_eq!(
            key_bytes("b", Some("ı"), false, true, true, false).as_deref(),
            Some("\x1bB")
        );
        assert_eq!(
            key_bytes("space", Some(" "), false, false, true, false).as_deref(),
            Some("\x1b ")
        );
        assert_eq!(
            key_bytes("up", None, false, false, true, false).as_deref(),
            Some("\x1b\x1b[A")
        );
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

    #[test]
    fn text_has_scrollback_and_scrolling_shows_older_rows() {
        let mut s = Screen::new(2, 10);
        s.backfill(0, b"one\r\ntwo\r\nabcdefghijklmn\r\nlast");
        assert_eq!(s.text(), "one\ntwo\nabcdefghijklmn\nlast");
        let first = |s: &Screen| s.row(0).iter().map(|g| g.c).collect::<String>();
        assert_eq!(first(&s).trim_end(), "klmn");
        s.scroll(2);
        assert_eq!(first(&s).trim_end(), "two");
        s.scroll_to_bottom();
        assert_eq!(first(&s).trim_end(), "klmn");
    }
}
