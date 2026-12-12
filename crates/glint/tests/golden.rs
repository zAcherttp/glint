//! Golden images: the conformance suite. Any port (e.g. to Blood) must reproduce these frames within
//! tolerance. Regenerate after an intended visual change with `GLINT_BLESS=1 cargo test --release`.

use std::path::{Path, PathBuf};

const PRESETS: &[&str] =
    &["katana", "orbs", "lava", "monolith", "clockwork", "neon", "koi", "planet", "aurora", "fireplace"];
const COLS: usize = 80;
const ROWS: usize = 24;
const T: f32 = 2.0;
const FRAMES: usize = 30;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write_ppm(path: &Path, w: usize, h: usize, rgb: &[u8]) {
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    out.extend_from_slice(rgb);
    std::fs::write(path, out).unwrap();
}

fn read_ppm(path: &Path) -> Option<(usize, usize, Vec<u8>)> {
    let data = std::fs::read(path).ok()?;
    // header: P6\n<w> <h>\n255\n
    let mut fields = Vec::new();
    let mut i = 0;
    while fields.len() < 4 {
        while data[i].is_ascii_whitespace() {
            i += 1;
        }
        let s = i;
        while !data[i].is_ascii_whitespace() {
            i += 1;
        }
        fields.push(String::from_utf8_lossy(&data[s..i]).to_string());
    }
    let (w, h) = (fields[1].parse().ok()?, fields[2].parse().ok()?);
    Some((w, h, data[i + 1..].to_vec()))
}

#[test]
fn golden_frames() {
    let bless = std::env::var("GLINT_BLESS").is_ok();
    let mut failures = Vec::new();
    for name in PRESETS {
        let file = root().join("presets").join(name).join(format!("{name}.glint"));
        let mut scene = glintfx::load_preset_file(&file).unwrap();
        scene.render.scale = Some(1.0);
        let (r, _) = glintfx::render_offscreen(&scene, COLS, ROWS, T, FRAMES);
        let rgb: Vec<u8> = r.out.iter().flat_map(|c| [c.x, c.y, c.z]).map(|v| (v * 255.0).round() as u8).collect();
        let gold = root().join("tests/golden").join(format!("{name}.ppm"));
        if bless || !gold.exists() {
            write_ppm(&gold, r.w, r.h, &rgb);
            continue;
        }
        let (w, h, want) = read_ppm(&gold).unwrap();
        assert_eq!((w, h), (r.w, r.h), "{name}: size changed");
        let n = want.len() as f32;
        let mean = rgb.iter().zip(&want).map(|(a, b)| a.abs_diff(*b) as f32).sum::<f32>() / n;
        let big = rgb.iter().zip(&want).filter(|(a, b)| a.abs_diff(**b) > 24).count() as f32 / n;
        if mean > 1.5 || big > 0.01 {
            write_ppm(&gold.with_extension("actual.ppm"), r.w, r.h, &rgb);
            failures.push(format!("{name}: mean diff {mean:.2}, {:.2}% channels off by >24", big * 100.0));
        }
    }
    assert!(failures.is_empty(), "golden mismatch:\n{}", failures.join("\n"));
}
