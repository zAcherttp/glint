//! ASCII ramps: named and literal ramps reach the output, and only their characters appear.

use std::path::Path;

fn chars(ramp: &str) -> Vec<char> {
    let src = format!(
        "[render]\nmode = ascii\nramp = {ramp}\nscale = 1\n\
         [environment]\nambient = 0.6\n\
         [camera]\neye = 0 0 3\ntarget = 0 0 0\n\
         [mesh ball]\ngeometry = sphere(1, 24)\n\
         [light key]\ntype = directional\ndirection = -1 -1 -1\nintensity = 3\n"
    );
    let scene = glintfx::load_preset_str(&src, Path::new(".")).unwrap();
    let (_, cells) = glintfx::render_offscreen(&scene, 40, 20, 0.0, 4);
    cells.iter().map(|c| c.ch).collect()
}

#[test]
fn ramps_use_only_their_characters() {
    for (spec, set) in [
        ("standard", glintfx::glyph::RAMP_STANDARD),
        ("short", glintfx::glyph::RAMP_SHORT),
        ("long", glintfx::glyph::RAMP_LONG),
        ("blocks", glintfx::glyph::RAMP_BLOCKS),
        ("\" .oO@\"", " .oO@"),
    ] {
        let got = chars(spec);
        assert!(got.iter().all(|c| set.contains(*c)), "{spec}: stray character");
        let distinct = set.chars().filter(|c| *c != ' ' && got.contains(c)).count();
        assert!(distinct >= 3, "{spec}: only {distinct} ramp steps used");
    }
}

#[test]
fn bad_ramp_falls_back_to_standard() {
    assert_eq!(glintfx::glyph::ramp("x"), glintfx::glyph::RAMP_STANDARD.chars().collect::<Vec<_>>());
    assert_eq!(glintfx::glyph::ramp("block"), glintfx::glyph::ramp("standard"), "unknown names are not literals");
    assert!(glintfx::glyph::ramp_literal("x").is_none());
}

/// Shape mode picks glyphs by where the light is in the cell, not only how much there is.
#[test]
fn shape_match_follows_where_the_light_is() {
    use glintfx::glyph::shape_match;
    // circles: 0 top-left, 1 top-right, 2 mid-left, 3 mid-right, 4 bottom-left, 5 bottom-right
    assert_eq!(shape_match(&[0.0; 6]), ' ');
    let bottom = shape_match(&[0.0, 0.0, 0.0, 0.0, 0.5, 0.5]);
    let middle = shape_match(&[0.0, 0.0, 0.5, 0.5, 0.0, 0.0]);
    assert!("_.,".contains(bottom), "light along the bottom: {bottom:?}");
    assert!("-~=".contains(middle), "light across the middle: {middle:?}");
    assert!("@#%$&BMWNQ8".contains(shape_match(&[1.0; 6])), "full cell: {:?}", shape_match(&[1.0; 6]));
}

#[test]
fn shape_mode_renders_glyphs() {
    let src = "[render]\nmode = shape\nscale = 1\n[environment]\nambient = 0.6\n\
               [camera]\neye = 0 0 3\ntarget = 0 0 0\n[mesh ball]\ngeometry = sphere(1, 24)\n\
               [light key]\ntype = directional\ndirection = -1 -1 -1\nintensity = 3\n";
    let scene = glintfx::load_preset_str(src, Path::new(".")).unwrap();
    let (_, cells) = glintfx::render_offscreen(&scene, 40, 20, 0.0, 4);
    let distinct: std::collections::HashSet<char> = cells.iter().map(|c| c.ch).collect();
    assert!(cells.iter().all(|c| c.ch.is_ascii() && !c.ch.is_ascii_control()));
    assert!(distinct.len() >= 8, "only {} glyphs", distinct.len());
}
