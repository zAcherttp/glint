//! Motion vectors: a fast-moving sphere blurs with `motion_blur`, the static floor around it does not.

use std::path::Path;

fn frame(blur: f32) -> (usize, usize, Vec<glintfx::math::V3>) {
    let src = format!(
        "[render]\nmotion_blur = {blur}\nao = 0\ngi = 0\nbloom = 0\nscale = 1\n\
         [environment]\nbackground = #20242c\nambient = 0.5\n\
         [camera]\neye = 0 1.5 4\ntarget = 0 0 0\n\
         [mesh floor]\ngeometry = plane(10, 10)\n\
         [mesh ball]\ngeometry = sphere(0.35, 20)\nposition = 0 0.4 1.2\nposition.anim = sine(1.5, 1.6 0 0)\n\
         [light key]\ntype = directional\ndirection = -0.5 -1 -0.6\nintensity = 2.5\nshadows = off\n"
    );
    let scene = glintfx::load_preset_str(&src, Path::new(".")).unwrap();
    let (r, _) = glintfx::render_offscreen(&scene, 80, 25, 2.1, 8);
    (r.w, r.h, r.out)
}

#[test]
fn moving_sphere_blurs_static_floor_stays() {
    let (w, h, sharp) = frame(0.0);
    let (_, _, blurred) = frame(1.0);
    let diff = |i: usize| (sharp[i] - blurred[i]).len();
    let changed = (0..w * h).filter(|&i| diff(i) > 0.05).count();
    assert!(changed > 40, "blur changed only {changed} pixels");
    // the bottom-left corner is floor far from the ball: identical
    for y in h - 6..h {
        for x in 0..10 {
            assert!(diff(y * w + x) < 1e-4, "static pixel ({x},{y}) changed");
        }
    }
}
