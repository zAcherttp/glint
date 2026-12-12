//! Feed the presenter's ANSI stream for many animated frames into a tiny terminal emulator and check that the
//! emulated screen always matches the frame that was rendered (within the presenter's diff threshold).

use glintfx::glyph::{color16, color256, Cell, Glypher};
use glintfx::present::Presenter;
use glintfx::render::{self, Renderer};
use glintfx::scene::{ColorDepth, Mode};
use std::path::Path;

struct Vt {
    cols: usize,
    rows: usize,
    screen: Vec<Cell>,
    x: usize,
    y: usize,
    fg: [u8; 3],
    bg: [u8; 3],
}

impl Vt {
    fn new(cols: usize, rows: usize) -> Vt {
        Vt { cols, rows, screen: vec![Cell::BLANK; cols * rows], x: 0, y: 0, fg: [255; 3], bg: [0; 3] }
    }

    fn sgr(&mut self, params: &[u32]) {
        let mut i = 0;
        while i < params.len() {
            match params[i] {
                38 | 48 => {
                    let fg = params[i] == 38;
                    let c = match params.get(i + 1) {
                        Some(2) => {
                            let c = [params[i + 2] as u8, params[i + 3] as u8, params[i + 4] as u8];
                            i += 4;
                            c
                        }
                        Some(5) => {
                            let c = color256(params[i + 2] as u8);
                            i += 2;
                            c
                        }
                        _ => panic!("bad extended colour {params:?}"),
                    };
                    if fg {
                        self.fg = c;
                    } else {
                        self.bg = c;
                    }
                }
                p @ 30..=37 => self.fg = color16((p - 30) as u8),
                p @ 90..=97 => self.fg = color16((p - 90 + 8) as u8),
                p @ 40..=47 => self.bg = color16((p - 40) as u8),
                p @ 100..=107 => self.bg = color16((p - 100 + 8) as u8),
                0 => {
                    self.fg = [255; 3];
                    self.bg = [0; 3];
                }
                p => panic!("unexpected SGR {p}"),
            }
            i += 1;
        }
    }

    fn feed(&mut self, s: &str) {
        let mut it = s.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\x1b' {
                assert_eq!(it.next(), Some('['), "only CSI sequences expected");
                let mut body = String::new();
                let fin = loop {
                    let ch = it.next().expect("unterminated CSI");
                    if ch.is_ascii_alphabetic() {
                        break ch;
                    }
                    body.push(ch);
                };
                if body.starts_with('?') {
                    continue; // synchronized output / modes
                }
                let params: Vec<u32> = body.split(';').filter(|p| !p.is_empty()).map(|p| p.parse().unwrap()).collect();
                match fin {
                    'H' => {
                        self.y = params[0] as usize - 1;
                        self.x = params[1] as usize - 1;
                    }
                    'm' => self.sgr(&params),
                    'C' => self.x += params.first().copied().unwrap_or(1) as usize,
                    f => panic!("unexpected CSI final `{f}`"),
                }
                continue;
            }
            assert!(self.x < self.cols && self.y < self.rows, "write outside the screen");
            self.screen[self.y * self.cols + self.x] = Cell { ch: c, fg: self.fg, bg: self.bg };
            self.x += 1;
        }
    }
}

fn check(preset: &str, depth: ColorDepth) {
    check_mode(preset, depth, None);
}

fn check_mode(preset: &str, depth: ColorDepth, mode: Option<Mode>) {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../presets").join(preset).join(format!("{preset}.glint"));
    let mut scene = glintfx::load_preset_file(&file).unwrap();
    scene.render.color = depth;
    if let Some(m) = mode {
        scene.render.mode = m;
    }
    scene.render.scale = Some(0.5);
    let (cols, rows) = (48, 16);
    let (px, py, pa) = glintfx::glyph::cell_pixels(scene.render.mode);
    let mut r = Renderer::new(cols * px / 2, rows * py / 2, pa);
    let mut p = Presenter::new(cols, rows);
    let mut vt = Vt::new(cols, rows);
    let mut cells = Vec::new();
    let bg = render::background_display(&scene);
    for k in 0..40 {
        let t = k as f32 * 0.25;
        r.render(&scene, t, 0.25);
        Glypher { cols, rows }.build(&r.out, r.w, r.h, &scene.render, bg, &mut cells);
        vt.feed(p.encode(&cells, depth));
        for (i, (want, got)) in cells.iter().zip(&vt.screen).enumerate() {
            let ok = glintfx::present::looks_same(want, got, p.threshold);
            assert!(ok, "{preset} {depth:?} frame {k} cell {i}: want {want:?}, screen has {got:?}");
        }
    }
}

#[test]
fn stream_reproduces_frames_truecolor() {
    for p in ["katana", "orbs", "lava"] {
        check(p, ColorDepth::True);
    }
}

#[test]
fn stream_reproduces_frames_256_and_16() {
    check("orbs", ColorDepth::C256);
    check("orbs", ColorDepth::C16);
}

#[test]
fn unchanged_frame_sends_nothing() {
    let cell = Cell { ch: '▀', fg: [200, 100, 50], bg: [10, 20, 30] };
    let cells = vec![cell; 8 * 4];
    let mut p = Presenter::new(8, 4);
    assert!(!p.encode(&cells, ColorDepth::True).is_empty());
    assert_eq!(p.encode(&cells, ColorDepth::True), "", "a repeat frame must not even send the sync wrapper");
    let mut changed = cells.clone();
    changed[5].fg = [0, 255, 0];
    let s = p.encode(&changed, ColorDepth::True).to_string();
    assert!(s.starts_with("\x1b[?2026h") && s.ends_with("\x1b[?2026l"), "{s:?}");
}

#[test]
fn stream_reproduces_frames_quadrant() {
    check_mode("orbs", ColorDepth::True, Some(Mode::Quad));
    check_mode("katana", ColorDepth::C256, Some(Mode::Quad));
}
