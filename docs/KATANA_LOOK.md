# Katana look spec

Reference: user's example art (katana on black, red glowing collar, halftone texture).
Preset file: [../presets/katana/katana.glint](../presets/katana/katana.glint).

## What the reference shows

| Element | Observation | Engine feature |
|---|---|---|
| Background | near-black, slightly cool (#0b0c0d), faint darker corners | `background`, `vignette` |
| Composition | sword on a diagonal ~32 degrees, tip bottom-left fading out, handle top-right, cropped at frame edge | camera + mesh rotation |
| Blade | polished steel, dark body, one long bright streak along the edge | metallic 1, roughness ~0.18, softbox key light |
| Hamon | bright wavy line near the collar end | `wave_line` pattern |
| Tip falloff | blade fades into darkness toward the tip | light range + fog, exposure |
| Habaki (collar) | saturated red, glowing, soft halo | emissive + bloom |
| Red spill | red tint on the blade next to the collar | emissive proxy light |
| Embers | a few tiny red sparks above the collar | particles, additive |
| Tsuba (guard) | dark iron disc, rough, catches a little rim light | roughness 0.6, rim light |
| Tsuka (handle) | black wrap with diamond pattern | `diamonds` pattern |
| Texture | visible fine dot screen over midtones | `halftone` glyph mode |

## Lighting rig
- **Key:** softbox 5 x 0.25, above and right of the blade, raking along it. Makes the long edge streak.
- **Rim:** cool white directional from behind-left, low intensity, outlines tsuba and handle.
- **No fill.** Ambient 0.02. Darkness is the point.
- **Collar:** emissive red, strength 4, emissive proxy lights the blade root and tsuba front.

## Motion (screensaver loop, about 40 s)
- Sword rolls slowly around its long axis (sine, ±8 degrees, 0.05 Hz), so the streak slides along the blade.
- Slight drift of the whole sword (noise, 0.02 Hz) so it never sits fully still.
- Collar glow pulses gently (0.2 Hz, ±15 %).
- Embers: ~3 per second, rise and curl, live 1.5 s, red to dark.
- Camera fixed. A fixed camera keeps TAA converged, which keeps the image clean and the terminal diff small.

## Render settings
`half` mode with `levels = 6` (brightness-only ordered dither = the print texture), truecolor, AgX, bloom 0.18
above threshold 2.0, contrast 1.15, saturation 1.1, vignette 0.35, grain off. `halftone` mode is the sparser
braille-dot alternative (`--mode halftone`).

## Acceptance check
`glint snap katana out.ppm --t 0` next to the reference: diagonal pose, dark frame, single bright edge streak,
red collar with halo, halftone texture visible in midtones, tip fading out. Then run live and confirm the
streak slides and the glow pulses with no flicker.
