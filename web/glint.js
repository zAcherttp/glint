// glint in the browser: loads glint_web.wasm (built by web/build.sh) and draws its terminal cells on a
// canvas the way a terminal would. Block glyphs (half, quadrant) are drawn as exact rectangles; braille,
// halftone dots and ASCII go through fillText with a monospace font.

const QUAD = [' ', '▘', '▝', '▀', '▖', '▌', '▞', '▛', '▗', '▚', '▐', '▜', '▄', '▙', '▟', '█'];
const QUAD_MASK = new Map(QUAD.map((c, i) => [c.codePointAt(0), i]));

// opts.mode / opts.ramp: optional <select>s whose values become `render:mode=` / `render:ramp=` overrides
// ("" keeps the preset's own); the ramp only applies in ascii mode.
export async function start(canvas, select, opts = {}) {
  const cellW = opts.cellW ?? 8;
  const cellH = opts.cellH ?? 16;
  const url = opts.wasm ?? new URL('./glint_web.wasm', import.meta.url);
  const { instance } = await WebAssembly.instantiateStreaming(fetch(url), {});
  const x = instance.exports;
  const names = [];
  for (let i = 0; i < x.glint_count(); i++) {
    const bytes = new Uint8Array(x.memory.buffer, x.glint_name(i), x.glint_name_len(i));
    names.push(new TextDecoder().decode(bytes));
  }
  select.replaceChildren(...names.map((n, i) => new Option(n, i)));

  const ctx = canvas.getContext('2d', { alpha: false });
  let cols = 0, rows = 0, t0 = 0, last = 0, preset = 0;
  const hex = (v) => '#' + v.toString(16).padStart(6, '0');

  function load(i) {
    preset = i;
    const r = canvas.getBoundingClientRect();
    cols = Math.max(8, Math.floor(r.width / cellW));
    rows = Math.max(4, Math.floor(r.height / cellH));
    canvas.width = cols * cellW;
    canvas.height = rows * cellH;
    ctx.font = `${cellH - 2}px ui-monospace, Menlo, Consolas, monospace`;
    ctx.textBaseline = 'top';
    const sets = [];
    const mode = opts.mode?.value;
    if (mode) sets.push(`render:mode=${mode}`);
    if (opts.ramp) {
      opts.ramp.disabled = mode !== 'ascii';
      if (mode === 'ascii' && opts.ramp.value) sets.push(`render:ramp=${opts.ramp.value}`);
    }
    const bytes = new TextEncoder().encode(sets.join('\n'));
    const p = x.glint_input(bytes.length);
    new Uint8Array(x.memory.buffer, p, bytes.length).set(bytes);
    x.glint_load_set(i, cols, rows, bytes.length);
    t0 = performance.now();
    last = t0;
  }

  function frame(now) {
    const dt = Math.min(0.25, (now - last) / 1000);
    last = now;
    const p = x.glint_frame((now - t0) / 1000, dt);
    if (p) {
      const cells = new Uint32Array(x.memory.buffer, p, cols * rows * 3);
      const hw = cellW / 2, hh = cellH / 2;
      for (let cy = 0; cy < rows; cy++) {
        for (let cx = 0; cx < cols; cx++) {
          const k = (cy * cols + cx) * 3;
          const ch = cells[k], fg = hex(cells[k + 1]), bg = hex(cells[k + 2]);
          const px = cx * cellW, py = cy * cellH;
          ctx.fillStyle = bg;
          ctx.fillRect(px, py, cellW, cellH);
          if (ch === 32) continue;
          ctx.fillStyle = fg;
          const m = QUAD_MASK.get(ch);
          if (m !== undefined) {
            if (m & 1) ctx.fillRect(px, py, hw, hh);
            if (m & 2) ctx.fillRect(px + hw, py, hw, hh);
            if (m & 4) ctx.fillRect(px, py + hh, hw, hh);
            if (m & 8) ctx.fillRect(px + hw, py + hh, hw, hh);
          } else {
            ctx.fillText(String.fromCodePoint(ch), px, py + 1);
          }
        }
      }
    }
    requestAnimationFrame(frame);
  }

  select.addEventListener('change', () => load(+select.value));
  for (const s of [opts.mode, opts.ramp]) s?.addEventListener('change', () => load(preset));
  let resizeTimer = 0;
  window.addEventListener('resize', () => {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => load(preset), 150);
  });
  load(0);
  requestAnimationFrame(frame);
}
