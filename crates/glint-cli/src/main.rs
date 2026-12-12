//! `glint`: run, snapshot and benchmark glintfx screensavers.

use glintfx::scene::{ColorDepth, Mode, Scene};
use glintfx::{PresetSaver, RunOptions, Saver};
use std::path::{Path, PathBuf};

const BUILTIN: &[(&str, &str)] = &[
    ("katana", include_str!("../../../presets/katana/katana.glint")),
    ("orbs", include_str!("../../../presets/orbs/orbs.glint")),
    ("lava", include_str!("../../../presets/lava/lava.glint")),
    ("monolith", include_str!("../../../presets/monolith/monolith.glint")),
    ("clockwork", include_str!("../../../presets/clockwork/clockwork.glint")),
    ("neon", include_str!("../../../presets/neon/neon.glint")),
    ("koi", include_str!("../../../presets/koi/koi.glint")),
    ("planet", include_str!("../../../presets/planet/planet.glint")),
    ("aurora", include_str!("../../../presets/aurora/aurora.glint")),
    ("fireplace", include_str!("../../../presets/fireplace/fireplace.glint")),
];

const HELP: &str = "\
glint - terminal screensavers (glintfx engine)

USAGE:
  glint [run] [PRESET...]          run presets; any key exits; preset files hot-reload on save
                                   several presets take turns (--cycle, default 60 s); `all` = every built-in
  glint list                       list presets
  glint new NAME [FROM]            scaffold ./presets/NAME/NAME.glint from a built-in (katana)
  glint snap PRESET OUT [--t T]    one frame: OUT.png (+ OUT-raw.png) or OUT.ans
  glint record PRESET OUT.gif      animated GIF of the terminal output [--seconds 6 --fps 15 --cell 6]
  glint record PRESET OUT.cast     asciinema recording of the escape stream
  glint bench PRESET [--frames N]  time the pipeline offscreen

PRESET is a built-in name, a folder, or a .glint file.

FLAGS:
  --mode half|quad|braille|halftone|ascii|shape|sixel|kitty   --color truecolor|256|16
  --fps N   --scale auto|0.3..1   --size COLSxROWS   --stats
  --cycle SECONDS   --time-scale X
  --mouse   exit on mouse movement or clicks too, not only on keys
  --set SECTION:KEY=VALUE   override any preset key, repeatable: --set render:ssr=1
                            --set \"material steel:roughness=0.3\"
";

#[derive(Default, Clone)]
struct Overrides {
    mode: Option<Mode>,
    color: Option<ColorDepth>,
    fps: Option<f32>,
    scale: Option<Option<f32>>,
    /// `--set SECTION:KEY=VALUE`, in order
    sets: Vec<String>,
}

impl Overrides {
    fn apply(&self, s: &mut Scene) {
        if let Some(m) = self.mode {
            s.render.mode = m;
        }
        if let Some(c) = self.color {
            s.render.color = c;
        }
        if let Some(f) = self.fps {
            s.render.fps = f;
        }
        if let Some(sc) = self.scale {
            s.render.scale = sc;
        }
    }
}

struct Args {
    pos: Vec<String>,
    ov: Overrides,
    run: RunOptions,
    t: f32,
    frames: usize,
    seconds: f32,
    cell: usize,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        pos: Vec::new(),
        ov: Overrides::default(),
        run: RunOptions::default(),
        t: 0.0,
        frames: 120,
        seconds: 6.0,
        cell: 6,
    };
    let mut i = 0;
    let val = |i: &mut usize| -> Result<String, String> {
        *i += 1;
        args.get(*i).cloned().ok_or_else(|| format!("{} needs a value", args[*i - 1]))
    };
    let num = |s: String| s.parse::<f32>().map_err(|_| format!("bad number `{s}`"));
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => {
                a.ov.mode = Some(match val(&mut i)?.as_str() {
                    "half" => Mode::Half,
                    "quad" => Mode::Quad,
                    "braille" => Mode::Braille,
                    "halftone" => Mode::Halftone,
                    "ascii" => Mode::Ascii,
                    "shape" => Mode::Shape,
                    "sixel" => Mode::Sixel,
                    "kitty" => Mode::Kitty,
                    m => return Err(format!("unknown mode `{m}`")),
                })
            }
            "--color" => {
                a.ov.color = Some(match val(&mut i)?.as_str() {
                    "truecolor" | "24" => ColorDepth::True,
                    "256" => ColorDepth::C256,
                    "16" => ColorDepth::C16,
                    c => return Err(format!("unknown color depth `{c}`")),
                })
            }
            "--fps" => a.ov.fps = Some(num(val(&mut i)?)?.clamp(1.0, 240.0)),
            "--scale" => {
                let v = val(&mut i)?;
                a.ov.scale = Some(if v == "auto" { None } else { Some(num(v)?.clamp(0.1, 2.0)) });
            }
            "--size" => {
                let v = val(&mut i)?;
                let (c, r) = v.split_once('x').ok_or("size is COLSxROWS")?;
                a.run.size = Some((c.parse().map_err(|_| "bad cols")?, r.parse().map_err(|_| "bad rows")?));
            }
            "--stats" => a.run.stats = true,
            "--mouse" => a.run.mouse = true,
            "--set" => a.ov.sets.push(val(&mut i)?.to_string()),
            "--cycle" => a.run.cycle = Some(num(val(&mut i)?)?.max(1.0)),
            "--time-scale" => a.run.time_scale = num(val(&mut i)?)?,
            "--t" => a.t = num(val(&mut i)?)?,
            "--frames" => a.frames = num(val(&mut i)?)? as usize,
            "--seconds" => a.seconds = num(val(&mut i)?)?.clamp(0.1, 120.0),
            "--cell" => a.cell = (num(val(&mut i)?)? as usize).clamp(2, 16),
            "-h" | "--help" => {
                print!("{HELP}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("glint {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            f if f.starts_with("--") => return Err(format!("unknown flag `{f}`")),
            p => a.pos.push(p.to_string()),
        }
        i += 1;
    }
    Ok(a)
}

// ---------- preset lookup ----------

fn search_dirs() -> Vec<PathBuf> {
    let mut d = vec![PathBuf::from("presets")];
    if let Some(e) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        d.push(e.join("presets"));
        d.push(e.join("../../presets")); // target/release -> repo root
    }
    if let Ok(h) = std::env::var("APPDATA") {
        d.push(Path::new(&h).join("glint/presets"));
    }
    if let Ok(h) = std::env::var("HOME") {
        d.push(Path::new(&h).join(".config/glint/presets"));
    }
    d
}

fn find_file(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_file() {
        return Some(p.to_path_buf());
    }
    if p.is_dir() {
        let stem = p.file_name()?.to_string_lossy().to_string();
        let f = p.join(format!("{stem}.glint"));
        if f.is_file() {
            return Some(f);
        }
        return std::fs::read_dir(p)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .find(|e| e.extension().is_some_and(|x| x == "glint"));
    }
    search_dirs().into_iter().map(|d| d.join(name).join(format!("{name}.glint"))).find(|f| f.is_file())
}

fn open(name: &str, ov: &Overrides) -> Result<Box<dyn Saver>, String> {
    let ov2 = ov.clone();
    if let Some(f) = find_file(name) {
        let s = PresetSaver::open_with(&f, ov.sets.clone())?.with_tweak(move |s| ov2.apply(s));
        for w in &s.scene.warnings {
            eprintln!("warning [{}]: {w}", s.scene.name);
        }
        return Ok(Box::new(s));
    }
    let (_, src) = BUILTIN
        .iter()
        .find(|(n, _)| *n == name)
        .ok_or_else(|| format!("preset `{name}` not found (try `glint list`)"))?;
    let mut s = glintfx::load_preset_str_with(src, Path::new("."), &ov.sets)?;
    for w in &s.warnings {
        eprintln!("warning [{}]: {w}", s.name);
    }
    ov.apply(&mut s);
    Ok(Box::new(s))
}

fn list() {
    let mut seen: Vec<String> = Vec::new();
    for d in search_dirs() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let file = e.path().join(format!("{name}.glint"));
            if file.is_file() && !seen.contains(&name) {
                let desc =
                    glintfx::load_preset_file(&file).map(|s| s.description).unwrap_or_else(|e| format!("(error: {e})"));
                println!("{name:<11} {desc:<62} {}", d.display());
                seen.push(name);
            }
        }
    }
    for (n, src) in BUILTIN {
        if !seen.iter().any(|m| m == n) {
            let desc = glintfx::load_preset_str(src, Path::new(".")).map(|s| s.description).unwrap_or_default();
            println!("{n:<11} {desc:<62} built-in");
        }
    }
}

fn new_preset(name: &str, from: Option<&str>) -> Result<(), String> {
    let dir = Path::new("presets").join(name);
    let file = dir.join(format!("{name}.glint"));
    if file.exists() {
        return Err(format!("{} already exists", file.display()));
    }
    let base = from.unwrap_or("katana");
    let (_, tpl) = BUILTIN.iter().find(|(n, _)| *n == base).ok_or_else(|| {
        format!("no built-in preset `{base}` (have: {})", BUILTIN.iter().map(|b| b.0).collect::<Vec<_>>().join(", "))
    })?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let src = tpl.replacen(&format!("name        = \"{base}\""), &format!("name        = \"{name}\""), 1);
    std::fs::write(&file, src).map_err(|e| e.to_string())?;
    println!(
        "created {}\nrun it with `glint {}` and edit the file: changes appear live",
        file.display(),
        dir.display()
    );
    Ok(())
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse_args(&raw) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n\n{HELP}");
            std::process::exit(2);
        }
    };
    let res = match a.pos.first().map(String::as_str) {
        Some("list") => {
            list();
            Ok(())
        }
        Some("new") => a
            .pos
            .get(1)
            .ok_or_else(|| "usage: glint new NAME [FROM]".to_string())
            .and_then(|n| new_preset(n, a.pos.get(2).map(String::as_str))),
        Some("snap") => match (a.pos.get(1), a.pos.get(2)) {
            (Some(p), Some(o)) => open(p, &a.ov).and_then(|s| {
                let (c, r) = a.run.size.unwrap_or((120, 40));
                glintfx::snap(s.scene(), c, r, a.t, Path::new(o)).map(|m| println!("{m}"))
            }),
            _ => Err("usage: glint snap PRESET OUT.png".into()),
        },
        Some("record") => match (a.pos.get(1), a.pos.get(2)) {
            (Some(p), Some(o)) => open(p, &a.ov).and_then(|s| {
                let (c, r) = a.run.size.unwrap_or((96, 30));
                let fps = a.ov.fps.unwrap_or(15.0);
                glintfx::record(s.scene(), c, r, a.seconds, fps, a.cell, Path::new(o)).map(|m| println!("{m}"))
            }),
            _ => Err("usage: glint record PRESET OUT.gif [--seconds 6] [--fps 15] [--cell 6]".into()),
        },
        Some("bench") => open(a.pos.get(1).map(String::as_str).unwrap_or("katana"), &a.ov).map(|s| {
            let (c, r) = a.run.size.unwrap_or((200, 60));
            println!("{} {}", s.scene().name, glintfx::bench(s.scene(), c, r, a.frames));
        }),
        first => {
            let names: Vec<String> = match first {
                Some("run") => a.pos[1..].to_vec(),
                _ => a.pos.clone(),
            };
            let names = if names.is_empty() { vec!["katana".to_string()] } else { names };
            // `all` = every built-in, unless a preset of that name exists on disk
            let names: Vec<String> = names
                .into_iter()
                .flat_map(|n| match n.as_str() {
                    "all" if find_file("all").is_none() => BUILTIN.iter().map(|b| b.0.to_string()).collect(),
                    _ => vec![n],
                })
                .collect();
            let mut run = a.run.clone();
            if names.len() > 1 && run.cycle.is_none() {
                run.cycle = Some(60.0); // several presets: a show, one minute each
            }
            names
                .iter()
                .map(|n| open(n, &a.ov))
                .collect::<Result<Vec<_>, _>>()
                .and_then(|savers| glintfx::run(savers, run))
        }
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
