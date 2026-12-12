//! # glintfx
//!
//! Tiny CPU rendering engine for terminal screensavers.
//!
//! Two ways to make a screensaver:
//!
//! 1. **Preset file** (no code): write a `.glint` file and load it with [`load_preset_file`].
//! 2. **Code**: build a [`Scene`] with the builder API and implement [`Saver`] to animate it.
//!
//! ```no_run
//! use glintfx::prelude::*;
//!
//! struct Ring { scene: Scene, ring: usize }
//!
//! impl Saver for Ring {
//!     fn scene(&self) -> &Scene { &self.scene }
//!     fn update(&mut self, t: f32, _dt: f32) {
//!         self.scene.nodes[self.ring].rot.base = v3(70.0, t * 20.0, 0.0);
//!     }
//! }
//!
//! let mut scene = Scene::new("ring");
//! let gold = scene.add_material(Material::new(rgb(0.9, 0.7, 0.35)).metallic(1.0).roughness(0.25));
//! let ring = scene.add_mesh("ring", geo::torus(1.0, 0.25, 64, 16), gold);
//! scene.add_light(Light::softbox(v3(2.0, 3.0, 2.0), V3::ZERO, (3.0, 0.3), V3::ONE, 6.0));
//! glintfx::run(vec![Box::new(Ring { scene, ring })], RunOptions::default()).unwrap();
//! ```

pub mod bvh;
pub mod deflate;
pub mod fire;
pub mod font;
pub mod geo;
pub mod gif;
pub mod glintfile;
pub mod gltf;
pub mod glyph;
pub mod inflate;
pub mod jpeg;
pub mod math;
pub mod pixels;
pub mod png;
pub mod pool;
pub mod present;
pub mod render;
pub mod scene;
pub mod shapes;

mod app;

#[cfg(feature = "term")]
pub use app::run;
pub use app::{bench, record, render_offscreen, snap, BenchReport, RunOptions};

use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub mod prelude {
    pub use crate::geo::{self, Geo};
    pub use crate::math::{v3, Mat4, V3};
    pub use crate::scene::{
        Anim, Camera, ColorDepth, Light, LightKind, Material, Mode, Pattern, Scene, Tonemap, Track,
    };
    pub use crate::{rgb, RunOptions, Saver};
}

/// sRGB hex-style colour (0..1 components) to linear.
pub fn rgb(r: f32, g: f32, b: f32) -> math::V3 {
    use math::srgb_to_linear as l;
    math::v3(l(r), l(g), l(b))
}

/// Something the engine can show. Implement `update` to animate from code.
pub trait Saver {
    fn scene(&self) -> &scene::Scene;
    /// Called once per frame before rendering.
    fn update(&mut self, _t: f32, _dt: f32) {}
    /// Return `Some(warnings)` when the scene was replaced (hot reload); the renderer resets history.
    fn poll_reload(&mut self) -> Option<Vec<String>> {
        None
    }
}

impl Saver for scene::Scene {
    fn scene(&self) -> &scene::Scene {
        self
    }
}

/// Parse a `.glint` source string. `dir` resolves relative model paths.
pub fn load_preset_str(src: &str, dir: &Path) -> Result<scene::Scene, String> {
    load_preset_str_with(src, dir, &[])
}

/// Like [`load_preset_str`], with key overrides `SECTION:KEY=VALUE` (e.g. `render:ssr=1`,
/// `material steel:roughness=0.3`, `mesh sword:rotation.anim=sine(0.1, 0 0 20)`). Each one is appended to
/// its section (the last value of a key wins); a section the file lacks is added.
pub fn load_preset_str_with(src: &str, dir: &Path, sets: &[String]) -> Result<scene::Scene, String> {
    let mut doc = glintfile::parse(src)?;
    for spec in sets {
        let bad = || format!("--set `{spec}`: expected SECTION:KEY=VALUE, e.g. render:ssr=1");
        let (sec, kv) = spec.split_once(':').ok_or_else(bad)?;
        let (key, val) = kv.split_once('=').ok_or_else(bad)?;
        let one = glintfile::parse(&format!("[{}]\n{} = {}\n", sec.trim(), key.trim(), val.trim()))
            .map_err(|e| format!("--set `{spec}`: {e}"))?;
        let mut new = one.sections.into_iter().next().ok_or_else(bad)?;
        let pair = new.pairs.pop().ok_or_else(bad)?;
        match doc.sections.iter_mut().find(|s| s.kind == new.kind && s.name == new.name) {
            Some(s) => s.pairs.push(pair),
            None => {
                new.pairs = vec![pair];
                doc.sections.push(new);
            }
        }
    }
    Ok(scene::build(&doc, dir))
}

/// Load a `.glint` file.
pub fn load_preset_file(path: &Path) -> Result<scene::Scene, String> {
    load_preset_file_with(path, &[])
}

/// Load a `.glint` file with key overrides (see [`load_preset_str_with`]).
pub fn load_preset_file_with(path: &Path, sets: &[String]) -> Result<scene::Scene, String> {
    let src = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    load_preset_str_with(&src, path.parent().unwrap_or(Path::new(".")), sets)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// A scene edit re-applied after every reload.
pub type Tweak = Box<dyn Fn(&mut scene::Scene)>;

/// A preset file that reloads itself when it changes on disk: edit the file, see it live.
pub struct PresetSaver {
    pub scene: scene::Scene,
    path: PathBuf,
    mtime: Option<SystemTime>,
    checked: std::time::Instant,
    /// applied after every (re)load, e.g. CLI overrides
    pub tweak: Option<Tweak>,
    /// `SECTION:KEY=VALUE` overrides re-applied on every reload
    sets: Vec<String>,
}

impl PresetSaver {
    pub fn open(path: &Path) -> Result<PresetSaver, String> {
        PresetSaver::open_with(path, Vec::new())
    }
    /// Open with key overrides (see [`load_preset_str_with`]); they survive hot reloads.
    pub fn open_with(path: &Path, sets: Vec<String>) -> Result<PresetSaver, String> {
        let scene = load_preset_file_with(path, &sets)?;
        Ok(PresetSaver {
            scene,
            path: path.to_path_buf(),
            mtime: std::fs::metadata(path).and_then(|m| m.modified()).ok(),
            checked: std::time::Instant::now(),
            tweak: None,
            sets,
        })
    }
    pub fn with_tweak(mut self, f: impl Fn(&mut scene::Scene) + 'static) -> Self {
        f(&mut self.scene);
        self.tweak = Some(Box::new(f));
        self
    }
}

impl Saver for PresetSaver {
    fn scene(&self) -> &scene::Scene {
        &self.scene
    }
    fn poll_reload(&mut self) -> Option<Vec<String>> {
        if self.checked.elapsed().as_millis() < 500 {
            return None;
        }
        self.checked = std::time::Instant::now();
        let m = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if m == self.mtime {
            return None;
        }
        self.mtime = m;
        match load_preset_file_with(&self.path, &self.sets) {
            Ok(mut s) => {
                if let Some(t) = &self.tweak {
                    t(&mut s);
                }
                let w = s.warnings.clone();
                self.scene = s;
                Some(w)
            }
            // keep showing the old scene; report the error
            Err(e) => Some(vec![e]),
        }
    }
}

#[cfg(test)]
mod set_tests {
    use super::*;

    #[test]
    fn set_overrides_keys_and_adds_sections() {
        let src = "[render]\nssr = 0\n[material steel]\nroughness = 0.5\n";
        let sets =
            ["render:ssr=0.7".to_string(), "material steel: roughness = 0.2".to_string(), "camera:fov=20".to_string()];
        let s = load_preset_str_with(src, Path::new("."), &sets).unwrap();
        assert_eq!(s.render.ssr, 0.7);
        let m = s.materials.iter().find(|m| m.name == "steel").unwrap();
        assert_eq!(m.roughness, 0.2);
        assert_eq!(s.camera.fov, 20.0);
        assert!(load_preset_str_with(src, Path::new("."), &["nonsense".to_string()]).is_err());
    }
}
