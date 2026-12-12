# Contributing

## Make a preset
1. `glint new myname` creates `presets/myname/myname.glint`.
2. `glint presets/myname --stats` and edit the file: the screen updates on save.
3. `glint snap presets/myname shots/myname.png --t 3` for a still to put in your PR.

Format reference: [docs/PRESET_FORMAT.md](docs/PRESET_FORMAT.md).

## Engine changes
- `cargo fmt --all`, `cargo clippy --release --workspace --all-targets -- -D warnings`, `cargo test --release --workspace`.
- A visual change fails `tests/golden`. If the change is intended, run `GLINT_BLESS=1 cargo test --release`
  and include the before/after snaps in the PR.
- Keep the engine dependency-free and plain (no async, no macros-heavy code): it will be ported to Blood.
  OS-touching code lives only behind the `term` feature in `app.rs`.

## Layout
```
crates/glint       engine library (glintfx): math, glintfile, geo, scene, render, glyph, present, png, app
crates/glint-cli   the `glint` binary
presets/           built-in presets (also embedded in the binary)
tests/golden/      conformance frames
docs/              design docs and roadmap
```
