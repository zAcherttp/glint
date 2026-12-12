# `.glint` preset format

A preset is a folder:

```
katana/
  katana.glint     scene description (required)
  thumb.ppm        optional thumbnail (made by `glint snap`)
  *.obj / *.glb    optional models
```

## Why a custom format
A new language needs a parser on day one. TOML, YAML and JSON are bigger than this whole format.
This is an INI subset that parses in ~150 lines with no allocation tricks.

## Grammar

```
file     = { line }
line     = blank | comment | section | pair
comment  = "#" ...                      (also allowed after a value)
section  = "[" kind [ " " name ] "]"     e.g. [mesh blade], [light key], [render]
pair     = key "=" value
value    = number | vec | string | bool | ident | call
number   = 1, -0.5, 3e2
vec      = 2 to 4 numbers separated by spaces:   0.1 0.2 0.3
color    = vec, or "#rrggbb", or "#rrggbb" "*" number   (linear after decoding sRGB hex)
string   = "quoted"
bool     = on | off
ident    = bare word: half, aces, orbit
call     = ident "(" args ")"          e.g. torus(1.0, 0.25)   sine(0.2, 10)
```

Rules: keys are lower_snake_case. Unknown keys are a warning, not an error (forward compatible).
Later sections may reference earlier ones by name (`parent = blade`, `material = steel`).

## Sections

### `[preset]`
`name`, `author`, `description`, `version`.

### `[render]`
`mode` (half|quad|braille|halftone|ascii|shape|sixel|kitty; `sixel` / `kitty` send real pixels through
those graphics protocols at 2x4 pixels per cell; `shape` is ASCII chosen by glyph shape: each cell is sampled
in six staggered circles and gets the printable character whose own ink coverage in those circles is nearest, so
edges come out as `_ / | ' -` rather than a blur; `shape_contrast` (default 2, 1 = off) crushes a cell's darker
circles towards its brightest one, and `shape_edges` (default 2, 1 = off) first crushes a circle that has
brighter light just outside the cell next to it, so glyphs hug edges. Cells whose circles differ by less than
`shape_flat` (default 0.25, a fraction of the brightest; 0 = never) are flat light and take a `ramp` character
instead, so smooth shading reads as a gradient and shape matching is kept for edges. After https://alexharri.com/blog/ascii-rendering), `ramp` (ascii mode's characters, darkest first: `standard`
` .,:;i1tfLCG08@`, `short` ` .:-=+*#%@`, `long` (the classic 70-step ramp), `blocks` ` ░▒▓█` (needs a UTF-8
terminal), or any quoted string such as `" .oO@"`), `color` (truecolor|256|16), `fps`, `scale` (auto or number),
`exposure`, `tonemap` (agx|aces|none), `bloom` (strength), `bloom_threshold`, `ao` (strength, 0=off), `levels` (half mode: brightness dither steps, 0=off; gives the print texture),
`ao_radius`, `gi` (strength, 0=off), `ssr` (screen-space reflection strength, 0=off; surfaces with
roughness under ~0.6 reflect what is on screen), `ssr_dist` (max reflection ray length), `contact_shadows` (screen-space contact shadow ray length in world units, 0 = off; adds the small crevice and seating shadows the shadow map blurs away), `taa` (on|off), `motion_blur` (shutter as a fraction of a frame: 0 = off, 0.5 = film-like, 1+ = streaky;
camera and mesh motion), `streaks` (anamorphic lens streaks: bright highlights smear horizontally, blue-tinted; 0 = off, 0.3 = subtle), `flare` (lens ghosts mirrored through the frame centre; 0 = off), `chroma` (chromatic aberration at the frame edge, in source pixels; 0 = off, 0..8), `vignette`, `grain`, `contrast`, `saturation`,
`lift`, `gain`, `tint_shadows` / `tint_mids` / `tint_highlights` (split-tone colour grade: colours that multiply the image, weighted by display brightness; white = neutral, e.g. teal shadows `#7fb0c8` with warm highlights `#ffe6c8`), `dither` (bayer|halftone|none: the threshold pattern for `levels` and the ASCII ramp), `halftone_angle`, `halftone_cell` (the halftone screen, also used by `halftone` mode).

### `[environment]`
`background` (colour), `sky_top`, `sky_horizon`, `ground` (colours for the SH ambient),
`ambient` (strength), `fog` (colour), `fog_density`.
`sky_background` (on|off: draw the sky gradient and sun discs behind the scene instead of `background`).
Volumetric light (god rays through the shadow maps): `volume_density` (0=off), `volume_color`,
`volume_anisotropy` (-1..1, forward scattering above 0), `volume_height` and `volume_falloff` (height fog),
`volume_far`, `volume_steps`.

### `[camera]`
`fov`, `eye`, `target`, `up`, `near`, `far`, `aperture` (depth of field: blur radius in pixels per 100 px of
image height for objects at infinity, 0=off), `focus` (focus distance; default: distance to `target`), plus animation keys (below).

### `[material <name>]`
`base`, `metallic`, `roughness`, `emissive`, `emissive_strength`, `pattern` (procedural detail, see below),
`transmission` (0..1: thin glass; the surface is composited over what is behind it, tinted by `base`).

### `[mesh <name>]`
`geometry` = builder call or a model path: `"file.obj"`, `"file.glb"` or `"file.gltf"` (glTF: every
triangle mesh of the default scene, node transforms applied, merged into one mesh; when the section sets no `material`, each primitive keeps its glTF material as PBR factors: base colour, metallic, roughness, emissive with `KHR_materials_emissive_strength`, and the base-colour, metallic-roughness, emissive and normal textures (PNG or JPEG) through the UV set they name (normal-map tangents come from the UVs per triangle; `TANGENT` is ignored); occlusion maps and samplers are ignored (textures repeat). Only the first part's emissive drives a proxy light), `material`, `parent`, `position`, `rotation` (degrees xyz),
`scale`, `cast_shadow`, `visible`, plus animation keys.

### `[light <name>]`
`type` (directional|point|spot|softbox), `position`, `direction`, `color`, `intensity`, `range`, `size`
(softbox w h), `target` (softbox/spot aim point), `axis` (softbox long-side direction), `angle` (spot cone), `shadow` (on|off), plus animation keys.
`range` fades a point, spot or softbox light smoothly to zero at that distance.

### `[sdf <name>]`
Ray-marched implicit surfaces, merged into the G-buffer so they get the same lighting, shadows, AO and GI.
`shape` = `metaballs(count, radius, speed)`, `material`, `position` (+ animation keys), `bounds` (half extents
of the box the balls wander in), `smooth` (blend distance), `pools` (on|off: blobs rest at the bottom and top),
`seed`. Emissive materials light the scene through one proxy light per ball.

### `[fire <name>]`
A simulated fire: fuel, temperature, soot and velocity on a 3-D grid (see ENGINE.md 3.8d), drawn as glowing gas
and lighting the scene. The box's open side faces +z (a fireplace opening toward the camera); its floor, back and
sides are solid, its top and front let gas out.
`position` (centre of the box floor, + animation keys), `size` (full extents, m), `resolution` (cells along the
height, default 56; the other axes follow), `sources` = `[x0 y0 z0 x1 y1 z1 radius, ...]` (fuel lines relative to
`position`, e.g. along log tops), `fuel` (supply per second), `burn` (fraction of hot fuel burnt per second),
`heat` (temperature per unit fuel; 1 is about 2000 K), `expansion` (how hard burning gas pushes outward),
`buoyancy` (m/s² per unit temperature), `vorticity` (curl confinement: small swirls), `cooling` (radiative T⁴
and mixing losses: higher = shorter flames), `smoke`, `smoke_fade`, `soot` (soot made, how fast it thins, how dark
it is), `turbulence` (swirl in hot gas), `wind` (m/s²), `intensity` (brightness of the gas), `blue` (blue base
where fuel burns), `light` (strength of the light it throws, 0 = none), `haze` (heat shimmer).

### `[particles <name>]`
`emitter` (point|box|mesh name), `rate`, `life`, `velocity`, `spread`, `gravity`, `drag`, `size`,
`color_start`, `color_end`, `stretch` (seconds of motion drawn as a streak, e.g. rain; 0 = dots).

## Animation keys
Any numeric or vector key can be followed by a modifier key with the same prefix:

```
rotation        = 0 0 -32
rotation.anim   = sine(0.05, 0 8 0)        # freq Hz, amplitude per axis
position.anim   = drift(0.02, 0.1)         # slow noise wander: freq, amplitude
intensity.anim  = pulse(0.2, 0.15)         # freq, depth (multiplicative)
eye.anim        = orbit(0.01, 0 1 0)       # rev/s, axis, around target
```

Functions: `sine(freq, amp)`, `pulse(freq, depth)`, `drift(freq, amp)`, `flicker(rate, depth)`,
`orbit(revs_per_sec, axis)`, `spin(revs_per_sec, axis)`, `keys(t0 v0, t1 v1, ...)` with linear interpolation.

## Procedural patterns (material `pattern`)
Cheap per-pixel functions on object-space position, so presets get detail without textures:
`checker(scale)`, `stripes(scale, axis)`, `noise(scale, amount)`, `diamonds(scale, color2)`,
`bands(axis, scale, color2, turbulence)` (colour bands along x/y/z or `r` = radius in XZ, wobbled by noise:
gas giants, planetary rings, wood),
`bricks(w, h, mortar_color)` (running bond: courses along y, joints along x + z so they wrap around corners, per-brick tint),
`embers(scale, speed, color)` (glowing cracks in charred wood: ridged noise emits `color`, breathing),
`caustics(scale, speed, color)` (animated water caustics on the object XZ plane, added as light and dimmed
in the shadow of the first shadowed directional light), `spots(scale, cover, color2)` (noise blotches),
`puddles(scale, cover)` (wet patches: smooth and darker where noise exceeds 1-cover; pair with `ssr`),
`wave_line(axis, freq, amp, width, color2, offset)` (the hamon line on a blade; the band turns frosty: less metallic, rougher).

One image pattern: `image("file.png", axis, scale)` projects a PNG or JPEG along `axis` (x, y or z; default z, so it
faces the camera on an unrotated mesh; y lays it on a floor) onto the object, repeating every `scale` units,
and multiplies `base` (set `base = #ffffff` for the image's own colours). PNGs must not be interlaced (JPEGs may be
baseline or progressive); the path is relative to the preset file.

One emission pattern: `curtain(scale, speed, height)` modulates `emissive` only, for aurora sheets. Along local x it
draws thin drifting rays (period about `scale`/6) over slow folds; up local z it fades in over the bottom 5% and
dies out by `height`. Build the sheet so its local z points up (e.g. a thin `sweep` rotated by -90 about x).

## Geometry builders
`box(w,h,d)`, `sphere(r,seg)`, `torus(R,r,seg,sides)`, `cylinder(r,h,seg)`, `cone(r,h,seg)`, `plane(w,d)`,
`capsule(r,h,seg)`, `lathe(profile, seg)`, `extrude(profile, depth)`, `sweep(profile, curve, twist, taper)`,
`gear(teeth, radius, depth, tooth, hole, spokes)` (spur gear in the XY plane; equal `tooth` and a constant
teeth/radius ratio make gears mesh; `spokes` > 1 cuts the web into arms).
Profiles and curves are inline lists: `[0 0, 0.02 0, 0.015 0.3]`.
`curve` accepts `arc(length, sag)` for a gently curved blade, or `line(length)`. `taper` is the fraction of
length at the -X end that narrows to a point. Sweep profiles are (z, y) points.
