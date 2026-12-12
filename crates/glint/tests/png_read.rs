//! PNG reader and inflate against fixtures made by other encoders (PIL/libpng, zlib): every colour type,
//! bit depths 1/4/8/16, palette + tRNS, grey/RGB colour keys, all five row filters, and stored / fixed /
//! dynamic deflate blocks.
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
    for name in ["rgb8", "rgba8", "pal4", "gray1", "gray16", "avg8", "rgbkey", "graykey"] {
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
    let tex = g.parts[0].maps.base.as_ref().expect("baseColorTexture decoded");
    assert!(g.parts[0].maps.mr.is_none() && g.parts[0].maps.emissive.is_none());
    assert_eq!((tex.w, tex.h), (13, 7));
    assert_eq!(g.parts[0].metallic, 0.0);
}

/// JPEGs from libjpeg (via PIL), baseline and progressive: 4:4:4, 4:2:2, 4:2:0, greyscale and restart
/// markers, at an odd size.
/// IDCT rounding differs a little between decoders (measured: mean diff 0.01-0.27 of 255), hence a tolerance.
#[test]
fn jpeg_fixtures_decode_close_to_libjpeg() {
    // jrgb: RGB components marked by an Adobe APP14 segment (transform 0), no YCbCr conversion
    // jp*: progressive (spectral selection + successive approximation), jprst with restart markers
    for name in ["j444", "j422", "j420", "jgray", "jrst", "jrgb", "jp444", "jp420", "jpgray", "jprst", "jprog"] {
        let bytes = std::fs::read(data(&format!("{name}.jpg"))).unwrap();
        let img = glintfx::jpeg::decode(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((img.w, img.h), (37, 23), "{name}");
        let want = std::fs::read(data(&format!("{name}.rgba"))).unwrap();
        let got: Vec<u8> = img.px.iter().flatten().copied().collect();
        let n = got.len() as f32;
        let mean = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b) as f32).sum::<f32>() / n;
        let far = got.iter().zip(&want).filter(|(a, b)| a.abs_diff(**b) > 40).count();
        // chroma upsampling differs most at sharp colour edges (libjpeg interpolates, this decoder replicates)
        assert!(mean <= 0.5 && far == 0, "{name}: mean diff {mean:.2}, {far} channels off by > 40");
    }
}

#[test]
fn mutated_jpegs_never_panic() {
    for name in ["j420", "jp420"] {
        fuzz_jpeg(&std::fs::read(data(&format!("{name}.jpg"))).unwrap());
    }
}

/// A progressive file cut short still decodes: the scans that arrived, at their precision.
#[test]
fn truncated_progressive_jpeg_shows_its_first_scans() {
    let src = std::fs::read(data("jp420.jpg")).unwrap();
    let img = glintfx::jpeg::decode(&src[..src.len() * 2 / 3]).expect("partial progressive decode");
    assert_eq!((img.w, img.h), (37, 23));
}

fn fuzz_jpeg(src: &[u8]) {
    let mut seed = 0x1234_5678_u32;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for _ in 0..1500 {
        let mut b = src.to_vec();
        for _ in 0..1 + rnd() % 4 {
            let i = rnd() as usize % b.len();
            b[i] = rnd() as u8;
        }
        let _ = glintfx::jpeg::decode(&b);
    }
    for cut in [2, 20, 200, src.len() / 2, src.len() - 2] {
        let _ = glintfx::jpeg::decode(&src[..cut]);
    }
}

/// A camera-facing quad whose normal map tilts every normal 37 degrees towards +u (world +x). Lit from +x
/// it must come out much brighter than lit from -x; a flat quad would be the same both ways.
#[test]
fn normal_map_tilts_shading_towards_u() {
    let g = glintfx::geo::load_model(&data("normal_quad.gltf")).unwrap();
    assert!(g.parts[0].maps.normal.is_some(), "normalTexture decoded");
    assert_eq!(g.parts[0].maps.normal_scale, 1.0);
    let lum = |dx: f32| {
        let src = format!(
            "[render]\nao = 0\ngi = 0\nbloom = 0\ntaa = 0\nvignette = 0\nscale = 1\n\
             [environment]\nambient = 0\nsky_background = off\n\
             [camera]\neye = 0 0 3\ntarget = 0 0 0\nfov = 40\n\
             [mesh quad]\ngeometry = \"normal_quad.gltf\"\n\
             [light sun]\ntype = directional\ndirection = {dx} 0 -0.3\nintensity = 2\nshadows = off\n"
        );
        let scene = glintfx::load_preset_str(&src, &data("")).unwrap();
        let (r, _) = glintfx::render_offscreen(&scene, 40, 20, 0.0, 1);
        let c = r.out[(r.h / 2) * r.w + r.w / 2];
        c.x + c.y + c.z
    };
    let (from_right, from_left) = (lum(-1.0), lum(1.0));
    assert!(from_right > 0.2, "lit from +x: {from_right}");
    assert!(from_right > from_left * 3.0, "+x {from_right} vs -x {from_left}");
}
