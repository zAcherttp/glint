//! Cells -> ANSI byte stream. Only changed cells are sent, SGR state is cached, frames are wrapped in
//! synchronized-output markers so they never tear.

use crate::glyph::{index16, index256, Cell, QUAD};
use crate::scene::ColorDepth;
use std::fmt::Write;

fn close(a: [u8; 3], b: [u8; 3], t: u8) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| x.abs_diff(*y) <= t)
}

/// Quadrant mask of a block glyph (bit k lit = quadrant k: top-left, top-right, bottom-left, bottom-right).
fn quad_mask(ch: char) -> Option<usize> {
    if ch != ' ' && !('\u{2580}'..='\u{259f}').contains(&ch) {
        return None;
    }
    QUAD.iter().position(|&q| q == ch)
}

/// Whether two cells look the same on screen, colours within `t`. Block glyphs compare quadrant by quadrant,
/// so `▀` in fg A over bg B matches `▄` in fg B over bg A.
pub fn looks_same(a: &Cell, b: &Cell, t: u8) -> bool {
    if a.ch != b.ch {
        if let (Some(ma), Some(mb)) = (quad_mask(a.ch), quad_mask(b.ch)) {
            return (0..4).all(|k| {
                let ca = if ma >> k & 1 == 1 { a.fg } else { a.bg };
                let cb = if mb >> k & 1 == 1 { b.fg } else { b.bg };
                close(ca, cb, t)
            });
        }
        return false;
    }
    close(a.bg, b.bg, t) && (!a.uses_fg() || close(a.fg, b.fg, t))
}

/// Decimal digits of 0..=255, precomputed: SGR colours are most of the stream, and `write!` formatting
/// costs several times more than copying a few bytes.
const DIGITS: [([u8; 3], u8); 256] = {
    let mut t = [([0u8; 3], 0u8); 256];
    let mut i = 0;
    while i < 256 {
        let (h, d, o) = ((i / 100) as u8, ((i / 10) % 10) as u8, (i % 10) as u8);
        t[i] = if i >= 100 {
            ([b'0' + h, b'0' + d, b'0' + o], 3)
        } else if i >= 10 {
            ([b'0' + d, b'0' + o, 0], 2)
        } else {
            ([b'0' + o, 0, 0], 1)
        };
        i += 1;
    }
    t
};

#[inline]
fn push_ascii(buf: &mut String, b: &[u8]) {
    debug_assert!(b.is_ascii());
    // SAFETY: only ASCII bytes are appended, so the string stays valid UTF-8.
    unsafe { buf.as_mut_vec().extend_from_slice(b) }
}

#[inline]
fn push_u8(buf: &mut String, v: u8) {
    let (d, n) = &DIGITS[v as usize];
    push_ascii(buf, &d[..*n as usize]);
}

#[inline]
fn push_num(buf: &mut String, v: usize) {
    if v < 256 {
        push_u8(buf, v as u8);
    } else {
        let _ = write!(buf, "{v}");
    }
}

/// Synchronized-output begin (DEC mode 2026): the terminal shows the frame only once it is complete.
const SYNC_BEGIN: &str = "\x1b[?2026h";

pub struct Presenter {
    pub cols: usize,
    pub rows: usize,
    prev: Vec<Option<Cell>>,
    cur_fg: Option<[u8; 3]>,
    cur_bg: Option<[u8; 3]>,
    pub threshold: u8,
    pub buf: String,
}

impl Presenter {
    pub fn new(cols: usize, rows: usize) -> Presenter {
        Presenter {
            cols,
            rows,
            prev: vec![None; cols * rows],
            cur_fg: None,
            cur_bg: None,
            threshold: 3,
            buf: String::with_capacity(cols * rows * 24),
        }
    }

    /// Force a full repaint next frame.
    pub fn invalidate(&mut self) {
        self.prev.iter_mut().for_each(|c| *c = None);
        self.cur_fg = None;
        self.cur_bg = None;
    }

    fn close(a: [u8; 3], b: [u8; 3], t: u8) -> bool {
        close(a, b, t)
    }

    fn changed(&self, old: &Option<Cell>, new: &Cell) -> bool {
        old.as_ref().is_none_or(|o| !looks_same(o, new, self.threshold))
    }

    /// SGR parameters for one colour (no CSI prefix or final `m`).
    fn sgr(buf: &mut String, c: [u8; 3], fg: bool, depth: ColorDepth) {
        match depth {
            ColorDepth::True => {
                push_ascii(buf, if fg { b"38;2;" } else { b"48;2;" });
                push_u8(buf, c[0]);
                buf.push(';');
                push_u8(buf, c[1]);
                buf.push(';');
                push_u8(buf, c[2]);
            }
            ColorDepth::C256 => {
                push_ascii(buf, if fg { b"38;5;" } else { b"48;5;" });
                push_u8(buf, index256(c));
            }
            ColorDepth::C16 => {
                let i = index16(c);
                let code = match (fg, i < 8) {
                    (true, true) => 30 + i as u32,
                    (true, false) => 90 + (i - 8) as u32,
                    (false, true) => 40 + i as u32,
                    (false, false) => 100 + (i - 8) as u32,
                };
                push_num(buf, code as usize);
            }
        }
    }

    /// Encode a frame. Returns the bytes to write (may be just the sync markers).
    pub fn encode(&mut self, cells: &[Cell], depth: ColorDepth) -> &str {
        self.buf.clear();
        self.buf.push_str(SYNC_BEGIN);
        let mut cursor: Option<(usize, usize)> = None;
        for y in 0..self.rows {
            for x in 0..self.cols {
                let i = y * self.cols + x;
                let mut c = cells[i];
                if !self.changed(&self.prev[i], &c) {
                    continue;
                }
                // a two-colour block glyph can go out as its complement with the colours swapped (`▀` A/B =
                // `▄` B/A): take whichever orientation reuses more of the current pen colours
                if let Some(m) = quad_mask(c.ch).filter(|&m| m != 0 && m != 15) {
                    let t = self.threshold;
                    let pen = |p: Option<[u8; 3]>, x: [u8; 3]| p.is_some_and(|p| close(p, x, t)) as u32;
                    let keep = pen(self.cur_bg, c.bg) + pen(self.cur_fg, c.fg);
                    let flip = pen(self.cur_bg, c.fg) + pen(self.cur_fg, c.bg);
                    if flip > keep {
                        c = Cell { ch: QUAD[15 - m], fg: c.bg, bg: c.fg };
                    }
                }
                match cursor {
                    Some((cx, cy)) if cy == y && cx == x => {}
                    // same row: relative move is shorter than an absolute one
                    Some((cx, cy)) if cy == y && cx < x => {
                        let n = x - cx;
                        if n == 1 {
                            self.buf.push_str("\x1b[C");
                        } else {
                            self.buf.push_str("\x1b[");
                            push_num(&mut self.buf, n);
                            self.buf.push('C');
                        }
                    }
                    _ => {
                        self.buf.push_str("\x1b[");
                        push_num(&mut self.buf, y + 1);
                        self.buf.push(';');
                        push_num(&mut self.buf, x + 1);
                        self.buf.push('H');
                    }
                }
                // a colour within the threshold of the current pen is drawn with the pen: smooth
                // gradients then need far fewer SGR sequences
                let t = self.threshold;
                if let Some(b) = self.cur_bg.filter(|b| Self::close(*b, c.bg, t)) {
                    c.bg = b;
                }
                let fg_needed = c.uses_fg();
                if let Some(f) = self.cur_fg.filter(|f| fg_needed && Self::close(*f, c.fg, t)) {
                    c.fg = f;
                }
                let new_bg = self.cur_bg != Some(c.bg);
                let new_fg = fg_needed && self.cur_fg != Some(c.fg);
                if new_bg || new_fg {
                    // one SGR carries both colours when both change
                    self.buf.push_str("\x1b[");
                    if new_bg {
                        Self::sgr(&mut self.buf, c.bg, false, depth);
                        self.cur_bg = Some(c.bg);
                    }
                    if new_fg {
                        if new_bg {
                            self.buf.push(';');
                        }
                        Self::sgr(&mut self.buf, c.fg, true, depth);
                        self.cur_fg = Some(c.fg);
                    }
                    self.buf.push('m');
                }
                self.buf.push(c.ch);
                self.prev[i] = Some(c);
                cursor = if x + 1 < self.cols { Some((x + 1, y)) } else { None };
            }
        }
        if self.buf.len() == SYNC_BEGIN.len() {
            self.buf.clear(); // nothing changed: send nothing at all
        } else {
            self.buf.push_str("\x1b[?2026l");
        }
        &self.buf
    }
}
