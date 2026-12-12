//! The steady-state frame loop (render, glyphs, ANSI encode) does not touch the heap: every buffer is kept
//! and reused across frames. A counting global allocator wraps the system one and the test asserts zero.

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator, only counting.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(l.size(), Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(n, Ordering::Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

#[test]
fn frames_do_not_allocate() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for name in ["katana", "orbs", "planet", "koi", "lava", "neon", "monolith", "clockwork", "aurora", "fireplace"] {
        let mut scene = glintfx::load_preset_file(&root.join(format!("presets/{name}/{name}.glint"))).unwrap();
        scene.render.scale = Some(1.0);
        let (px, py, pa) = glintfx::glyph::cell_pixels(scene.render.mode);
        let (cols, rows) = (160, 48);
        let mut r = glintfx::render::Renderer::new(cols * px, rows * py, pa);
        let mut p = glintfx::present::Presenter::new(cols, rows);
        let bg = glintfx::render::background_display(&scene);
        let mut cells = Vec::new();
        let mut frame = |k: usize| {
            let t = k as f32 / 30.0;
            r.render(&scene, t, 1.0 / 30.0);
            glintfx::glyph::Glypher { cols, rows }.build(&r.out, r.w, r.h, &scene.render, bg, &mut cells);
            p.encode(&cells, scene.render.color).len()
        };
        // warm-up: buffers grow to size, particle pools fill, TAA history becomes valid
        for k in 0..40 {
            frame(k);
        }
        let (a0, b0) = (ALLOCS.load(Ordering::Relaxed), BYTES.load(Ordering::Relaxed));
        for k in 40..60 {
            frame(k);
        }
        let (a, b) = (ALLOCS.load(Ordering::Relaxed) - a0, BYTES.load(Ordering::Relaxed) - b0);
        println!("{name:>9}: {a} allocations, {b} bytes over 20 frames");
        assert_eq!(a, 0, "{name}: {a} heap allocations ({b} bytes) in 20 steady-state frames");
    }
}
