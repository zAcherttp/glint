//! PNG reader and inflate against fixtures made by other encoders (PIL/libpng, zlib): every colour type,
//! bit depths 1/4/8/16, palette + tRNS, all five row filters, and stored / fixed / dynamic deflate blocks.
//! Each `x.png` has an `x.rgba` with the RGBA8 pixels the reader must produce.

use glintfx::{inflate, png};
use std::path::{Path, PathBuf};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
}

#[test]
fn inflate_all_block_types() {
    let want = std::fs::read(data("text.txt")).unwrap();
    for kind in ["stored", "fixed", "dynamic"] {
        let z = std::fs::read(data(&format!("text_{kind}.z"))).unwrap();
        let got = inflate::zlib(&z, want.len()).unwrap();
        assert!(got == want, "{kind}: decoded text differs");
        // the output cap is enforced
        assert!(inflate::zlib(&z, want.len() - 1).is_err(), "{kind}: cap not enforced");
    }
}

#[test]
fn png_fixtures_decode_exactly() {
    for name in ["rgb8", "rgba8", "pal4", "gray1", "gray16", "avg8"] {
        let img = png::read(&data(&format!("{name}.png"))).unwrap_or_else(|e| panic!("{name}: {e}"));
        let want = std::fs::read(data(&format!("{name}.rgba"))).unwrap();
        let got: Vec<u8> = img.px.iter().flatten().copied().collect();
        assert_eq!(got.len(), want.len(), "{name}: size {}x{}", img.w, img.h);
        if let Some(i) = got.iter().zip(&want).position(|(a, b)| a != b) {
            panic!("{name}: first mismatch at pixel {} channel {}: {} vs {}", i / 4, i % 4, got[i], want[i]);
        }
    }
}

#[test]
fn truncated_or_corrupt_png_is_an_error() {
    let full = std::fs::read(data("rgb8.png")).unwrap();
    for cut in [0, 8, 20, 40, full.len() - 20] {
        assert!(png::decode(&full[..cut]).is_err(), "cut at {cut}");
    }
    let mut bad = full.clone();
    let n = bad.len();
    for b in &mut bad[45..n - 12] {
        *b ^= 0x5a; // scramble the compressed data
    }
    let _ = png::decode(&bad); // must not panic; an error or garbage pixels are both fine
}

/// Random byte flips in every fixture (headers included): decoding may fail but must never panic.
#[test]
fn mutated_pngs_never_panic() {
    let mut seed = 0x9e37_79b9_u32;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for name in ["rgb8", "rgba8", "pal4", "gray1", "gray16", "avg8"] {
        let src = std::fs::read(data(&format!("{name}.png"))).unwrap();
        for _ in 0..300 {
            let mut b = src.clone();
            for _ in 0..1 + rnd() % 4 {
                let i = rnd() as usize % b.len();
                b[i] = rnd() as u8;
            }
            let _ = png::decode(&b);
        }
    }
}

/// A glTF quad with TEXCOORD_0 and a PNG baseColorTexture (all data: URIs) loads its UVs and texture.
#[test]
fn gltf_texture_and_uvs() {
    let g = glintfx::geo::load_model(&data("textured_quad.gltf")).unwrap();
    assert_eq!(g.tri.len(), 2);
    assert_eq!(g.uv.len(), g.pos.len(), "one UV per vertex");
    // first triangle is (0,1,2): uv (0,1) (1,1) (1,0)
    assert_eq!(&g.uv[..3], &[[0.0, 1.0], [1.0, 1.0], [1.0, 0.0]]);
    let tex = g.parts[0].texture.as_ref().expect("baseColorTexture decoded");
    assert_eq!((tex.w, tex.h), (13, 7));
    assert_eq!(g.parts[0].metallic, 0.0);
}
