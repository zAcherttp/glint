//! Frame loop (live terminal), offscreen snapshots and benchmarks.

use crate::glyph::{cell_pixels, Cell, Glypher};
use crate::png;
use crate::present::Presenter;
use crate::render::{self, Renderer};
use crate::scene::{Mode, Scene};
#[cfg(feature = "term")]
use crate::Saver;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct RunOptions {
    /// Fixed (cols, rows); `None` = terminal size.
    pub size: Option<(usize, usize)>,
    /// Draw fps + per-stage timings on the top row.
    pub stats: bool,
    /// Seconds per saver when several are given.
    pub cycle: Option<f32>,
    pub time_scale: f32,
    /// Exit on mouse movement or clicks too (turns on mouse reporting), like a desktop screensaver.
    pub mouse: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        RunOptions { size: None, stats: false, cycle: None, time_scale: 1.0, mouse: false }
    }
}

pub(crate) fn internal_size(cols: usize, rows: usize, mode: Mode, scale: f32) -> (usize, usize, f32) {
    let (px, py, pa) = cell_pixels(mode);
    let w = ((cols * px) as f32 * scale).round().max(8.0) as usize;
    let h = ((rows * py) as f32 * scale).round().max(4.0) as usize;
    (w, h, pa)
}

#[cfg(feature = "term")]
fn draw_text(cells: &mut [Cell], cols: usize, row: usize, text: &str) {
    for (i, ch) in text.chars().enumerate().take(cols) {
        cells[row * cols + i] = Cell { ch, fg: [230, 230, 230], bg: [20, 20, 24] };
    }
}

// ---------- live ----------

#[cfg(feature = "term")]
mod live {
    use super::*;
    use crossterm::event::{self, Event, KeyEventKind};
    use crossterm::{cursor, execute, terminal};
    use std::io::{self, Write};
    use std::time::Duration;

    /// Terminal output on its own thread: the frame loop hands over the encoded bytes and goes on rendering
    /// while the terminal drains them (a busy frame is 100-200 KB, which a terminal can take milliseconds to
    /// accept). At most one frame waits in the queue, so latency stays one frame, and the byte buffers are
    /// recycled, so the steady state does not allocate.
    struct Writer {
        tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
        back: std::sync::mpsc::Receiver<Vec<u8>>,
        spare: Vec<Vec<u8>>,
        broken: std::sync::Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Writer {
        fn new() -> Writer {
            Writer::spawn(io::stdout)
        }

        /// A writer thread over the sink `make` creates on that thread.
        fn spawn<W: Write>(make: impl FnOnce() -> W + Send + 'static) -> Writer {
            use std::sync::atomic::{AtomicBool, Ordering};
            let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(1);
            let (btx, back) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
            let broken = std::sync::Arc::new(AtomicBool::new(false));
            let flag = broken.clone();
            let handle = std::thread::Builder::new()
                .name("glint-out".into())
                .spawn(move || {
                    let mut out = make();
                    for buf in rx {
                        if out.write_all(&buf).and_then(|_| out.flush()).is_err() {
                            flag.store(true, Ordering::Relaxed);
                        }
                        let _ = btx.try_send(buf);
                    }
                })
                .ok();
            Writer { tx: Some(tx), back, spare: Vec::new(), broken, handle }
        }

        /// Queue `bytes` for the terminal; blocks only while an earlier frame is still waiting. False once
        /// the terminal is gone.
        fn send(&mut self, bytes: &[u8]) -> bool {
            while let Ok(b) = self.back.try_recv() {
                self.spare.push(b);
            }
            let mut buf = self.spare.pop().unwrap_or_default();
            buf.clear();
            buf.extend_from_slice(bytes);
            let ok = match (&self.tx, &self.handle) {
                (Some(tx), Some(_)) => tx.send(buf).is_ok(),
                _ => io::stdout().write_all(&buf).and_then(|_| io::stdout().flush()).is_ok(),
            };
            ok && !self.broken.load(std::sync::atomic::Ordering::Relaxed)
        }

        /// Flush everything queued and stop the thread.
        fn finish(&mut self) {
            self.tx = None;
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    impl Drop for Writer {
        fn drop(&mut self) {
            self.finish();
        }
    }

    struct TermGuard;
    impl Drop for TermGuard {
        fn drop(&mut self) {
            restore_terminal();
        }
    }

    fn restore_terminal() {
        let mut out = io::stdout();
        let _ = out.write_all(b"\x1b[0m\x1b[?2026l");
        let _ = execute!(out, event::DisableMouseCapture, cursor::Show, terminal::LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
        let _ = out.flush();
    }

    /// Run savers in the terminal until a key is pressed.
    pub fn run(mut savers: Vec<Box<dyn Saver>>, opts: RunOptions) -> Result<(), String> {
        if savers.is_empty() {
            return Err("nothing to run".into());
        }
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            prev_hook(info);
        }));
        terminal::enable_raw_mode().map_err(|e| format!("cannot enter raw mode (not a terminal?): {e}"))?;
        let _guard = TermGuard;
        let mut out = io::stdout().lock();
        execute!(out, terminal::EnterAlternateScreen, cursor::Hide, terminal::Clear(terminal::ClearType::All))
            .map_err(|e| e.to_string())?;
        if opts.mouse {
            execute!(out, event::EnableMouseCapture).map_err(|e| e.to_string())?;
        }
        drop(out); // the writer thread owns stdout from here on
        let mut writer = Writer::new();

        let term_size = || -> (usize, usize) {
            opts.size.unwrap_or_else(|| terminal::size().map(|(c, r)| (c as usize, r as usize)).unwrap_or((100, 30)))
        };
        let (mut cols, mut rows) = term_size();
        let mut si = 0usize;
        let mut scale = savers[0].scene().render.scale.unwrap_or(0.85);
        let first = savers[0].scene();
        let (w, h, pa) = internal_size(cols, rows, first.render.mode, scale);
        let mut r = Renderer::new(w, h, pa);
        let mut presenter = Presenter::new(cols, rows);
        let mut cells = Vec::new();

        let start = Instant::now();
        let mut scene_start = 0.0f32;
        let mut last = start;
        let (mut acc_ms, mut acc_n) = (0.0f32, 0u32);
        let (mut fps_avg, mut bytes_avg) = (0.0f32, 0.0f32);
        let mut notice: Option<(String, Instant)> = None;
        // frames in a row that changed nothing on screen: a still image drops to 2 fps
        let mut still = 0u32;
        let mut kitty_used = false;

        'outer: loop {
            let frame_start = Instant::now();
            let mut resized = false;
            while event::poll(Duration::ZERO).unwrap_or(false) {
                match event::read() {
                    Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => break 'outer,
                    Ok(Event::Resize(_, _)) => resized = true,
                    // a short grace period: some terminals report the pointer once when reporting starts
                    Ok(Event::Mouse(_)) if opts.mouse && start.elapsed() > Duration::from_millis(600) => break 'outer,
                    _ => {}
                }
            }
            let now_s = start.elapsed().as_secs_f32();
            if let Some(c) = opts.cycle {
                if savers.len() > 1 && now_s - scene_start > c {
                    si = (si + 1) % savers.len();
                    scene_start = now_s;
                    scale = savers[si].scene().render.scale.unwrap_or(scale);
                    r.reset();
                }
            }
            if let Some(w) = savers[si].poll_reload() {
                r.reset();
                presenter.invalidate();
                let msg = if w.is_empty() { "reloaded".to_string() } else { w.join(" | ") };
                notice = Some((msg, Instant::now()));
            }
            if resized {
                (cols, rows) = term_size();
                presenter = Presenter::new(cols, rows);
                writer.send(b"\x1b[2J");
            }

            let dt = frame_start.duration_since(last).as_secs_f32();
            last = frame_start;
            let t = (now_s - scene_start) * opts.time_scale;
            savers[si].update(t, dt * opts.time_scale);
            let scene = savers[si].scene();
            let (w, h, pa) = internal_size(cols, rows, scene.render.mode, scale);
            r.resize(w, h, pa);

            let t0 = Instant::now();
            r.render(scene, t, dt * opts.time_scale);
            let render_ms = t0.elapsed().as_secs_f32() * 1000.0;

            Glypher { cols, rows }.build(
                &r.out,
                r.w,
                r.h,
                &scene.render,
                render::background_display(scene),
                &mut cells,
            );
            // fade in on every scene start (hides TAA warm-up) and out before a cycle switch
            let el = now_s - scene_start;
            let mut fade = (el / 0.6).min(1.0);
            if let Some(c) = opts.cycle.filter(|_| savers.len() > 1) {
                fade = fade.min(((c - el) / 0.6).max(0.0));
            }
            if fade < 1.0 {
                let k = fade * fade * (3.0 - 2.0 * fade);
                let dim = |c: [u8; 3]| c.map(|v| (v as f32 * k).round() as u8);
                for c in cells.iter_mut() {
                    c.fg = dim(c.fg);
                    c.bg = dim(c.bg);
                }
            }
            if opts.stats {
                let tm = r.times;
                let line = format!(
                    " {} {:.0}fps {:.1}ms [sh {:.1} ras {:.1} ao {:.1} lit {:.1} taa {:.1} post {:.1}] {}x{} {:.0}KB/s ",
                    scene.name, fps_avg, render_ms, tm.shadow, tm.raster, tm.ao, tm.light, tm.taa, tm.post, r.w,
                    r.h, bytes_avg * fps_avg / 1024.0
                );
                draw_text(&mut cells, cols, 0, &line);
            }
            if let Some((msg, at)) = &notice {
                if at.elapsed().as_secs_f32() < 4.0 {
                    draw_text(&mut cells, cols, rows.saturating_sub(1), &format!(" {msg} "));
                } else {
                    notice = None;
                    presenter.invalidate();
                }
            }
            let pixel_mode = matches!(scene.render.mode, Mode::Sixel | Mode::Kitty);
            let frame_bytes;
            let bytes: &str = if pixel_mode {
                // the display buffer itself, faded like the cells, as one graphics-protocol image at home
                let k = if fade < 1.0 { fade * fade * (3.0 - 2.0 * fade) } else { 1.0 };
                let rgb: Vec<u8> = r
                    .out
                    .iter()
                    .flat_map(|c| [c.x, c.y, c.z])
                    .map(|v| (v * k * 255.0).round().clamp(0.0, 255.0) as u8)
                    .collect();
                let img = if scene.render.mode == Mode::Kitty {
                    crate::pixels::kitty(&rgb, r.w, r.h, cols, rows)
                } else {
                    // replicate pixels up to the terminal's cell size (fallback 8x16 per cell)
                    let (cw, ch) = terminal::window_size()
                        .ok()
                        .filter(|s| s.width > 0 && s.height > 0 && s.columns > 0 && s.rows > 0)
                        .map(|s| (s.width as usize / s.columns as usize, s.height as usize / s.rows as usize))
                        .unwrap_or((8, 16));
                    let sx = (cols * cw / r.w.max(1)).max(1);
                    let sy = (rows * ch / r.h.max(1)).max(1);
                    crate::pixels::sixel(&rgb, r.w, r.h, sx, sy)
                };
                frame_bytes = format!("\x1b[?2026h\x1b[H{img}\x1b[?2026l");
                &frame_bytes
            } else {
                presenter.encode(&cells, scene.render.color)
            };
            bytes_avg = bytes_avg * 0.9 + bytes.len() as f32 * 0.1;
            still = if bytes.is_empty() { still.saturating_add(1) } else { 0 };
            if !bytes.is_empty() && !writer.send(bytes.as_bytes()) {
                break;
            }
            kitty_used |= scene.render.mode == Mode::Kitty;

            // dynamic resolution: hold the fps target
            acc_ms += render_ms;
            acc_n += 1;
            let budget = 1000.0 / scene.render.fps;
            if scene.render.scale.is_none() && acc_n >= 20 {
                let avg = acc_ms / acc_n as f32;
                let old = scale;
                // cheaper sampling goes first (TAA hides it), resolution second; restored in reverse
                if avg > budget * 0.75 {
                    if r.lite {
                        scale = (scale - 0.05).max(0.35);
                    } else {
                        r.lite = true;
                    }
                } else if avg < budget * 0.4 {
                    if scale < 1.0 {
                        scale = (scale + 0.05).min(1.0);
                    } else {
                        r.lite = false;
                    }
                }
                if (old - scale).abs() > 1e-3 {
                    r.reset();
                }
                acc_ms = 0.0;
                acc_n = 0;
            }

            let idle = still as f32 > scene.render.fps * 2.0;
            let target = if idle { 0.5 } else { 1.0 / scene.render.fps };
            let spent = frame_start.elapsed().as_secs_f32();
            if spent < target {
                // wait on input, not a plain sleep: a key exits at once even at the idle rate
                let _ = event::poll(Duration::from_secs_f32(target - spent));
            }
            fps_avg = fps_avg * 0.9 + (1.0 / frame_start.elapsed().as_secs_f32().max(1e-4)) * 0.1;
        }
        if kitty_used {
            // drop the kitty image so it does not outlive the screensaver
            writer.send(b"\x1b_Ga=d,d=A,q=2\x1b\\");
        }
        writer.finish();
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::{Arc, Mutex};

        struct Shared(Arc<Mutex<Vec<u8>>>);
        impl Write for Shared {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                std::thread::sleep(Duration::from_micros(200)); // a slow terminal
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        #[test]
        fn writer_keeps_order_and_flushes_on_finish() {
            let sink = Arc::new(Mutex::new(Vec::new()));
            let s2 = sink.clone();
            let mut w = Writer::spawn(move || Shared(s2));
            let mut want = Vec::new();
            for k in 0..200u32 {
                let frame = format!("frame {k};").repeat(1 + (k % 7) as usize);
                assert!(w.send(frame.as_bytes()));
                want.extend_from_slice(frame.as_bytes());
            }
            w.finish();
            assert_eq!(*sink.lock().unwrap(), want);
            // buffers came back for reuse instead of piling up
            assert!(w.spare.len() <= 6, "{} spare buffers", w.spare.len());
        }
    }
}

#[cfg(feature = "term")]
pub use live::run;

// ---------- offscreen ----------

/// Render `frames` frames ending at `t_end` (warms up TAA and particles); returns the renderer and cells.
pub fn render_offscreen(scene: &Scene, cols: usize, rows: usize, t_end: f32, frames: usize) -> (Renderer, Vec<Cell>) {
    let scale = scene.render.scale.unwrap_or(1.0);
    let (w, h, pa) = internal_size(cols, rows, scene.render.mode, scale);
    let mut r = Renderer::new(w, h, pa);
    let dt = 1.0 / 30.0;
    for k in 0..frames.max(1) {
        let t = t_end - (frames.max(1) - 1 - k) as f32 * dt;
        r.render(scene, t, dt);
    }
    let mut cells = Vec::new();
    Glypher { cols, rows }.build(&r.out, r.w, r.h, &scene.render, render::background_display(scene), &mut cells);
    (r, cells)
}

/// 5x7 bitmap of a printable ASCII character (see `font.rs`).
fn glyph5x7(ch: char) -> Option<[u8; 7]> {
    crate::font::FONT5X7.iter().find(|g| g.0 == ch).map(|g| g.1)
}

/// Rasterise cells into an RGB image the way a terminal would show them (8x16 px per cell).
pub fn preview_rgb(cells: &[Cell], cols: usize, rows: usize) -> (usize, usize, Vec<u8>) {
    preview_rgb_sized(cells, cols, rows, 8, 16)
}

/// Like [`preview_rgb`] with a custom cell size in pixels (`cw` x `ch`, ch = 2 * cw looks right).
#[allow(non_snake_case)]
pub fn preview_rgb_sized(cells: &[Cell], cols: usize, rows: usize, CW: usize, CH: usize) -> (usize, usize, Vec<u8>) {
    let dot = (CW / 4).max(1);
    let (w, h) = (cols * CW, rows * CH);
    let mut img = vec![0u8; w * h * 3];
    let mut put = |x: usize, y: usize, c: [u8; 3]| {
        let i = (y * w + x) * 3;
        img[i..i + 3].copy_from_slice(&c);
    };
    for cy in 0..rows {
        for cx in 0..cols {
            let c = cells[cy * cols + cx];
            for y in 0..CH {
                for x in 0..CW {
                    put(cx * CW + x, cy * CH + y, c.bg);
                }
            }
            let code = c.ch as u32;
            if let Some(mask) = crate::glyph::QUAD.iter().position(|&q| q == c.ch).filter(|&m| m > 0) {
                for y in 0..CH {
                    for x in 0..CW {
                        let k = (x * 2 / CW) | ((y * 2 / CH) << 1);
                        if mask & (1 << k) != 0 {
                            put(cx * CW + x, cy * CH + y, c.fg);
                        }
                    }
                }
            } else if (0x2801..=0x28FF).contains(&code) {
                let bits = (code - 0x2800) as u8;
                const BITS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
                for (dy, row) in BITS.iter().enumerate() {
                    for (dx, b) in row.iter().enumerate() {
                        if bits & b != 0 {
                            let (ox, oy) = (cx * CW + dx * CW / 2 + CW / 8, cy * CH + dy * CH / 4 + CH / 16);
                            for y in 0..dot {
                                for x in 0..dot {
                                    put(ox + x, oy + y, c.fg);
                                }
                            }
                        }
                    }
                }
            } else if let Some(rows5) = glyph5x7(c.ch) {
                // 5x7 bitmap scaled into the cell, a margin like a terminal font's
                let (x0, y0) = (CW / 8, CH / 8);
                let (gw, gh) = ((CW - 2 * x0).max(1), (CH - 2 * y0 - CH / 8).max(1));
                for y in 0..gh {
                    let r = rows5[y * 7 / gh];
                    for x in 0..gw {
                        if r & (0x10 >> (x * 5 / gw)) != 0 {
                            put(cx * CW + x0 + x, cy * CH + y0 + y, c.fg);
                        }
                    }
                }
            } else if c.ch != ' ' {
                // no bitmap: an ordered stipple with the character's ink coverage (shade blocks, long ramp)
                const B4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
                let cov = crate::glyph::ink(c.ch);
                let solid = cov >= 0.99;
                let (x0, y0, x1, y1) = if solid { (0, 0, CW, CH) } else { (CW / 8, CH / 8, CW - CW / 8, CH - CH / 8) };
                for y in y0..y1 {
                    for x in x0..x1 {
                        let (px, py) = (x * 4 / CW.max(1), y * 8 / CH.max(1));
                        if (B4[py % 4][px % 4] as f32 + 0.5) / 16.0 < cov {
                            put(cx * CW + x, cy * CH + y, c.fg);
                        }
                    }
                }
            }
        }
    }
    (w, h, img)
}

/// Write `out.png` (terminal preview) + `out-raw.png` (render buffer), or `out.ans` (ANSI text).
pub fn snap(scene: &Scene, cols: usize, rows: usize, t: f32, out: &Path) -> Result<String, String> {
    let (r, cells) = render_offscreen(scene, cols, rows, t, 60);
    let ext = out.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if ext == "ans" || ext == "txt" {
        let mut p = Presenter::new(cols, rows);
        let mut text = p.encode(&cells, scene.render.color).to_string();
        text.push_str("\x1b[0m\n");
        std::fs::write(out, text).map_err(|e| e.to_string())?;
        return Ok(format!("wrote {}", out.display()));
    }
    if ext == "six" || ext == "sixel" || ext == "kitty" {
        // a graphics-protocol image file: `cat` it in a terminal that speaks sixel / kitty
        let rgb: Vec<u8> =
            r.out.iter().flat_map(|c| [c.x, c.y, c.z]).map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8).collect();
        let img = if ext == "kitty" {
            crate::pixels::kitty(&rgb, r.w, r.h, cols, rows)
        } else {
            crate::pixels::sixel(&rgb, r.w, r.h, (cols * 8 / r.w).max(1), (rows * 16 / r.h).max(1))
        };
        std::fs::write(out, format!("{img}\n")).map_err(|e| e.to_string())?;
        return Ok(format!("wrote {} ({} KB, {}x{} px source)", out.display(), img.len() / 1024, r.w, r.h));
    }
    let (w, h, img) = preview_rgb(&cells, cols, rows);
    png::write_rgb(out, w, h, &img).map_err(|e| e.to_string())?;
    let raw: Vec<u8> =
        r.out.iter().flat_map(|c| [(c.x * 255.0) as u8, (c.y * 255.0) as u8, (c.z * 255.0) as u8]).collect();
    let raw_path = PathBuf::from(format!("{}-raw.png", out.with_extension("").display()));
    png::write_rgb(&raw_path, r.w, r.h, &raw).map_err(|e| e.to_string())?;
    Ok(format!("wrote {} ({cols}x{rows} cells) and {} ({}x{} px)", out.display(), raw_path.display(), r.w, r.h))
}

#[derive(Clone, Debug, Default)]
pub struct BenchReport {
    pub cols: usize,
    pub rows: usize,
    pub w: usize,
    pub h: usize,
    pub frames: usize,
    pub render: f32,
    pub stages: render::Times,
    pub glyph: f32,
    pub encode: f32,
    pub bytes: f32,
}

impl std::fmt::Display for BenchReport {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let s = &self.stages;
        write!(
            f,
            "{}x{} cells, {}x{} px, {} threads, {} frames\n  render {:.2} ms (shadow {:.2}, raster {:.2}, ao/gi {:.2}, light {:.2}, taa {:.2}, post {:.2})\n  glyph {:.2} ms, encode {:.2} ms, {:.1} KB/frame",
            self.cols, self.rows, self.w, self.h, render::threads(), self.frames, self.render, s.shadow, s.raster,
            s.ao, s.light, s.taa, s.post, self.glyph, self.encode, self.bytes / 1024.0
        )
    }
}

/// Time the whole pipeline offscreen (averages per frame).
pub fn bench(scene: &Scene, cols: usize, rows: usize, frames: usize) -> BenchReport {
    let scale = scene.render.scale.unwrap_or(1.0);
    let (w, h, pa) = internal_size(cols, rows, scene.render.mode, scale);
    let mut r = Renderer::new(w, h, pa);
    let mut p = Presenter::new(cols, rows);
    let mut cells = Vec::new();
    let n = frames.max(1);
    let mut rep = BenchReport { cols, rows, w, h, frames: n, ..Default::default() };
    let bg = render::background_display(scene);
    for k in 0..n {
        let t = k as f32 / 30.0;
        let t0 = Instant::now();
        r.render(scene, t, 1.0 / 30.0);
        rep.render += t0.elapsed().as_secs_f32() * 1000.0;
        let tm = r.times;
        rep.stages.shadow += tm.shadow;
        rep.stages.raster += tm.raster;
        rep.stages.ao += tm.ao;
        rep.stages.light += tm.light;
        rep.stages.taa += tm.taa;
        rep.stages.post += tm.post;
        let t1 = Instant::now();
        Glypher { cols, rows }.build(&r.out, r.w, r.h, &scene.render, bg, &mut cells);
        rep.glyph += t1.elapsed().as_secs_f32() * 1000.0;
        let t2 = Instant::now();
        rep.bytes += p.encode(&cells, scene.render.color).len() as f32;
        rep.encode += t2.elapsed().as_secs_f32() * 1000.0;
    }
    let f = n as f32;
    rep.render /= f;
    rep.glyph /= f;
    rep.encode /= f;
    rep.bytes /= f;
    let s = &mut rep.stages;
    for v in [&mut s.shadow, &mut s.raster, &mut s.ao, &mut s.light, &mut s.taa, &mut s.post] {
        *v /= f;
    }
    rep
}

/// Render `seconds` of animation to a looping GIF of the terminal output (cell = `cell_w` x 2*`cell_w` px).
pub fn record(
    scene: &Scene,
    cols: usize,
    rows: usize,
    seconds: f32,
    fps: f32,
    cell_w: usize,
    out: &Path,
) -> Result<String, String> {
    let scale = scene.render.scale.unwrap_or(1.0);
    let (w, h, pa) = internal_size(cols, rows, scene.render.mode, scale);
    let mut r = Renderer::new(w, h, pa);
    let dt = 1.0 / fps;
    // warm up TAA and particles before the first recorded frame
    for k in 0..30 {
        r.render(scene, -1.0 + k as f32 / 30.0, 1.0 / 30.0);
    }
    let bg = render::background_display(scene);
    let n = (seconds * fps).round().max(1.0) as usize;
    let cast = out.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("cast"));
    if cast {
        return record_cast(&mut r, scene, cols, rows, n, dt, bg, out);
    }
    let mut frames = Vec::with_capacity(n);
    let mut cells = Vec::new();
    let (mut iw, mut ih) = (0, 0);
    for k in 0..n {
        r.render(scene, k as f32 * dt, dt);
        Glypher { cols, rows }.build(&r.out, r.w, r.h, &scene.render, bg, &mut cells);
        let (pw, ph, img) = preview_rgb_sized(&cells, cols, rows, cell_w, cell_w * 2);
        (iw, ih) = (pw, ph);
        frames.push(img);
    }
    crate::gif::write(out, iw, ih, &frames, (100.0 / fps).round() as u16).map_err(|e| e.to_string())?;
    let size = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(format!("wrote {} ({n} frames, {iw}x{ih}, {:.1} MB)", out.display(), size as f32 / 1e6))
}

/// JSON string literal (asciicast events carry raw escape codes).
fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// asciinema v2 recording of the real escape stream the live screensaver would send.
#[allow(clippy::too_many_arguments)]
fn record_cast(
    r: &mut Renderer,
    scene: &Scene,
    cols: usize,
    rows: usize,
    n: usize,
    dt: f32,
    bg: crate::math::V3,
    out: &Path,
) -> Result<String, String> {
    use std::fmt::Write as _;
    let mut s = String::new();
    let _ = writeln!(
        s,
        "{{\"version\": 2, \"width\": {cols}, \"height\": {rows}, \"title\": {}, \"env\": {{\"TERM\": \"xterm-256color\"}}}}",
        json_str(&format!("glint: {}", scene.name))
    );
    let _ = writeln!(s, "[0.0, \"o\", {}]", json_str("\x1b[?25l\x1b[2J"));
    let mut p = Presenter::new(cols, rows);
    let mut cells = Vec::new();
    let mut bytes = 0usize;
    for k in 0..n {
        let t = k as f32 * dt;
        r.render(scene, t, dt);
        Glypher { cols, rows }.build(&r.out, r.w, r.h, &scene.render, bg, &mut cells);
        let frame = p.encode(&cells, scene.render.color);
        bytes += frame.len();
        if !frame.is_empty() {
            let _ = writeln!(s, "[{t:.4}, \"o\", {}]", json_str(frame));
        }
    }
    let _ = writeln!(s, "[{:.4}, \"o\", {}]", n as f32 * dt, json_str("\x1b[0m\x1b[?25h"));
    std::fs::write(out, &s).map_err(|e| e.to_string())?;
    Ok(format!(
        "wrote {} ({n} frames, {cols}x{rows} cells, {:.1} MB; {:.1} KB/frame on the wire)",
        out.display(),
        s.len() as f32 / 1e6,
        bytes as f32 / n as f32 / 1e3
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asciicast_lines_are_json() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../presets/orbs/orbs.glint");
        let scene = crate::load_preset_file(&dir).unwrap();
        let out = std::env::temp_dir().join(format!("glint-test-{}.cast", std::process::id()));
        record(&scene, 40, 12, 0.3, 10.0, 4, &out).unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        let _ = std::fs::remove_file(&out);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1 + 1 + 3 + 1, "header, clear, 3 frames, reset");
        let head = crate::gltf::parse_json(lines[0]).unwrap();
        assert_eq!(head.get("width").and_then(|v| v.num()), Some(40.0));
        for l in &lines[1..] {
            let ev = crate::gltf::parse_json(l).unwrap_or_else(|e| panic!("{e}: {l}"));
            assert_eq!(ev.at(1).and_then(|v| v.str()), Some("o"));
        }
    }
}
