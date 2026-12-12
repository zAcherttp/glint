//! PNG encoder: every golden frame survives encode -> decode exactly, and compresses well below raw.

use std::path::Path;

fn read_ppm(path: &Path) -> (usize, usize, Vec<u8>) {
    let b = std::fs::read(path).unwrap();
    let mut it = b.splitn(4, |&c| c == b'\n');
    let _magic = it.next();
    let dims = std::str::from_utf8(it.next().unwrap()).unwrap().to_string();
    let _max = it.next();
    let mut d = dims.split_whitespace().map(|x| x.parse::<usize>().unwrap());
    let (w, h) = (d.next().unwrap(), d.next().unwrap());
    (w, h, it.next().unwrap()[..w * h * 3].to_vec())
}

#[test]
fn golden_frames_round_trip_and_shrink() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden");
    let mut n = 0;
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_none_or(|x| x != "ppm") {
            continue;
        }
        let (w, h, rgb) = read_ppm(&p);
        for chain in [1, 8, 32] {
            let t = std::time::Instant::now();
            let png = glintfx::png::encode(&rgb, w, h, chain);
            let ms = t.elapsed().as_secs_f64() * 1e3;
            let img = glintfx::png::decode(&png).unwrap();
            assert_eq!((img.w, img.h), (w, h));
            for (i, px) in img.px.iter().enumerate() {
                assert_eq!(&px[..3], &rgb[i * 3..i * 3 + 3], "{}: pixel {i}", p.display());
            }
            let ratio = png.len() as f64 / rgb.len() as f64;
            println!(
                "{:>12} {w}x{h} chain {chain:>2}: {:>6} bytes ({:.0}% of raw) {ms:.2} ms",
                p.file_stem().unwrap().to_string_lossy(),
                png.len(),
                ratio * 100.0
            );
            assert!(ratio < 0.8, "{}: {:.0}% of raw", p.display(), ratio * 100.0);
        }
        n += 1;
    }
    assert!(n >= 5);
}

/// `cargo test --release --test png_write -- --ignored --nocapture`: encode cost at live terminal sizes.
#[test]
#[ignore]
fn bench_live_size() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for name in ["katana", "neon", "koi"] {
        let mut scene = glintfx::load_preset_file(&root.join(format!("presets/{name}/{name}.glint"))).unwrap();
        scene.render.scale = Some(1.0);
        let (r, _) = glintfx::render_offscreen(&scene, 240, 70, 2.0, 6);
        let rgb: Vec<u8> = r.out.iter().flat_map(|c| [c.x, c.y, c.z]).map(|v| (v * 255.0).round() as u8).collect();
        for chain in [1, 4, 16] {
            let t = std::time::Instant::now();
            let mut len = 0;
            for _ in 0..10 {
                len = glintfx::png::encode(&rgb, r.w, r.h, chain).len();
            }
            let ms = t.elapsed().as_secs_f64() * 100.0;
            println!("{name:>8} {}x{} chain {chain:>2}: {len:>7} / {} bytes, {ms:.2} ms", r.w, r.h, rgb.len());
        }
    }
}
