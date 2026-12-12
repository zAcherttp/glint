//! A screensaver written in code instead of a preset file.
//! Run: cargo run --release --example ring

use glintfx::prelude::*;

struct Ring {
    scene: Scene,
    ring: usize,
    orb: usize,
}

impl Saver for Ring {
    fn scene(&self) -> &Scene {
        &self.scene
    }
    fn update(&mut self, t: f32, _dt: f32) {
        self.scene.nodes[self.ring].rot.base = v3(70.0 + 10.0 * (t * 0.3).sin(), t * 25.0, 0.0);
        self.scene.nodes[self.orb].pos.base = v3((t * 0.7).cos() * 1.6, 0.4, (t * 0.7).sin() * 1.6);
    }
}

fn main() {
    let mut scene = Scene::new("ring");
    scene.camera.eye = Track::fixed(v3(0.0, 1.2, 4.5));
    scene.camera.target = Track::fixed(v3(0.0, 0.2, 0.0));
    scene.env.ambient = 0.2;

    let gold = scene.add_material(Material::new(rgb(0.95, 0.75, 0.4)).metallic(1.0).roughness(0.22));
    let floor = scene.add_material(Material::new(rgb(0.3, 0.3, 0.32)).roughness(0.8));
    let glow = scene.add_material(Material::new(V3::ZERO).emissive(rgb(0.4, 0.8, 1.0), 6.0));

    let ring = scene.add_mesh("ring", geo::torus(0.9, 0.22, 64, 20), gold);
    scene.nodes[ring].pos.base = v3(0.0, 0.5, 0.0);
    let f = scene.add_mesh("floor", geo::plane(20.0, 20.0), floor);
    scene.nodes[f].pos.base = v3(0.0, -0.6, 0.0);
    let orb = scene.add_mesh("orb", geo::sphere(0.12, 20), glow);
    scene.nodes[orb].cast_shadow = false;

    scene.add_light(Light::softbox(v3(2.0, 3.0, 2.0), V3::ZERO, (3.0, 0.3), V3::ONE, 5.0));

    let saver = Ring { scene, ring, orb };
    if let Err(e) = glintfx::run(vec![Box::new(saver)], RunOptions::default()) {
        eprintln!("{e}");
    }
}
