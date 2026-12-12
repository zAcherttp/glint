//! glintfx for the browser: a C-ABI wasm module (no wasm-bindgen) that renders the built-in presets into
//! terminal cells. `web/glint.js` draws the cells on a canvas the way a terminal would.
//!
//! Calls: `glint_count()`, `glint_name(i)` + `glint_name_len(i)` (UTF-8 in wasm memory),
//! `glint_load(i, cols, rows)`, then per frame `glint_frame(t, dt)`, which returns a pointer to
//! `cols * rows` cells of 3 `u32`: the char code, then fg and bg packed as 0xRRGGBB.
//! Overrides: write `SECTION:KEY=VALUE` lines (UTF-8) into `glint_input(len)` and call
//! `glint_load_set(i, cols, rows, len)` instead, e.g. `render:mode=ascii` and `render:ramp=blocks`.

use glintfx::glyph::{cell_pixels, Cell, Glypher};
use glintfx::render::{background_display, Renderer};
use glintfx::scene::Scene;
use std::path::Path;
use std::sync::Mutex;

pub const PRESETS: &[(&str, &str)] = &[
    ("katana", include_str!("../../../presets/katana/katana.glint")),
    ("neon", include_str!("../../../presets/neon/neon.glint")),
    ("koi", include_str!("../../../presets/koi/koi.glint")),
    ("lava", include_str!("../../../presets/lava/lava.glint")),
    ("monolith", include_str!("../../../presets/monolith/monolith.glint")),
    ("planet", include_str!("../../../presets/planet/planet.glint")),
    ("aurora", include_str!("../../../presets/aurora/aurora.glint")),
    ("fireplace", include_str!("../../../presets/fireplace/fireplace.glint")),
    ("clockwork", include_str!("../../../presets/clockwork/clockwork.glint")),
    ("orbs", include_str!("../../../presets/orbs/orbs.glint")),
];

struct State {
    scene: Scene,
    r: Renderer,
    cols: usize,
    rows: usize,
    cells: Vec<Cell>,
    out: Vec<u32>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static INPUT: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// A `len`-byte buffer for the caller to fill before `glint_load_set` (valid until the next call).
#[no_mangle]
pub extern "C" fn glint_input(len: u32) -> *mut u8 {
    let mut buf = INPUT.lock().unwrap_or_else(|e| e.into_inner());
    buf.clear();
    buf.resize(len.min(1 << 16) as usize, 0);
    buf.as_mut_ptr()
}

#[no_mangle]
pub extern "C" fn glint_count() -> u32 {
    PRESETS.len() as u32
}

#[no_mangle]
pub extern "C" fn glint_name(i: u32) -> *const u8 {
    PRESETS.get(i as usize).map_or(std::ptr::null(), |p| p.0.as_ptr())
}

#[no_mangle]
pub extern "C" fn glint_name_len(i: u32) -> u32 {
    PRESETS.get(i as usize).map_or(0, |p| p.0.len() as u32)
}

/// Load preset `i` for a `cols` x `rows` cell grid. Returns 1 on success.
#[no_mangle]
pub extern "C" fn glint_load(i: u32, cols: u32, rows: u32) -> u32 {
    glint_load_set(i, cols, rows, 0)
}

/// Like `glint_load`, applying the first `len` bytes of the input buffer as `SECTION:KEY=VALUE` lines.
/// Returns 0 when the preset is unknown or an override is malformed.
#[no_mangle]
pub extern "C" fn glint_load_set(i: u32, cols: u32, rows: u32, len: u32) -> u32 {
    let Some((_, src)) = PRESETS.get(i as usize) else { return 0 };
    let sets: Vec<String> = {
        let buf = INPUT.lock().unwrap_or_else(|e| e.into_inner());
        let text = String::from_utf8_lossy(&buf[..(len as usize).min(buf.len())]).into_owned();
        text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
    };
    let Ok(scene) = glintfx::load_preset_str_with(src, Path::new("."), &sets) else { return 0 };
    let (cols, rows) = (cols.clamp(8, 400) as usize, rows.clamp(4, 200) as usize);
    let (px, py, pa) = cell_pixels(scene.render.mode);
    let r = Renderer::new(cols * px, rows * py, pa);
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(State { scene, r, cols, rows, cells: Vec::new(), out: vec![0; cols * rows * 3] });
    1
}

/// Render the frame at time `t` (seconds since load) and return the packed cells (null before a load).
#[no_mangle]
pub extern "C" fn glint_frame(t: f32, dt: f32) -> *const u32 {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = guard.as_mut() else { return std::ptr::null() };
    s.r.render(&s.scene, t, dt.clamp(0.0, 0.25));
    let bg = background_display(&s.scene);
    Glypher { cols: s.cols, rows: s.rows }.build(&s.r.out, s.r.w, s.r.h, &s.scene.render, bg, &mut s.cells);
    let pack = |c: [u8; 3]| (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32;
    for (o, c) in s.out.chunks_exact_mut(3).zip(&s.cells) {
        o[0] = c.ch as u32;
        o[1] = pack(c.fg);
        o[2] = pack(c.bg);
    }
    s.out.as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The module state is global: tests that load and render must not interleave.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn every_preset_loads_and_renders() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..glint_count() {
            assert_eq!(glint_load(i, 40, 12), 1, "{}", PRESETS[i as usize].0);
            let p = glint_frame(0.5, 1.0 / 30.0);
            assert!(!p.is_null());
            let s = STATE.lock().unwrap();
            let s = s.as_ref().unwrap();
            assert!(s.out.chunks_exact(3).any(|c| c[1] != c[2]), "{}: blank frame", PRESETS[i as usize].0);
        }
    }

    #[test]
    fn overrides_reach_the_cells() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let set = "render:mode=ascii\nrender:ramp=blocks\n";
        let p = glint_input(set.len() as u32);
        unsafe { std::ptr::copy_nonoverlapping(set.as_ptr(), p, set.len()) };
        assert_eq!(glint_load_set(0, 40, 12, set.len() as u32), 1);
        glint_frame(0.5, 1.0 / 30.0);
        let s = STATE.lock().unwrap();
        let chars: Vec<u32> = s.as_ref().unwrap().out.chunks_exact(3).map(|c| c[0]).collect();
        assert!(chars.iter().all(|&c| " ░▒▓█".chars().any(|r| r as u32 == c)), "only shade blocks");
        assert!(chars.iter().any(|&c| c != 32), "something drawn");
        drop(s);
        let bad = "render";
        let p = glint_input(bad.len() as u32);
        unsafe { std::ptr::copy_nonoverlapping(bad.as_ptr(), p, bad.len()) };
        assert_eq!(glint_load_set(0, 40, 12, bad.len() as u32), 0, "malformed override");
    }
}
