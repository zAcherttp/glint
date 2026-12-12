#!/bin/sh
# Build the browser gallery: compiles crates/glint-web to wasm32 and copies it next to index.html.
# Then serve this folder over http, e.g. `python3 -m http.server -d web 8000`, and open http://localhost:8000.
set -e
cd "$(dirname "$0")/.."
rustup target add wasm32-unknown-unknown >/dev/null 2>&1 || true
cargo build --release -p glint-web --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/glint_web.wasm web/glint_web.wasm
echo "web/glint_web.wasm: $(wc -c < web/glint_web.wasm) bytes"
