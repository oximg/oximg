// oximg's wasm build against jpeg-js (pure JS) on V8, the JPEG
// decode/encode jpeg-js offers. Rules: bench/METHODOLOGY.md.
//
//   node jpegjs_ab.mjs speed oximg.wasm JPEGJS_DIR [ROUNDS] a.jpg ...
//   node jpegjs_ab.mjs sweep oximg.wasm JPEGJS_DIR OUT_DIR a.ppm ...
//
// speed: per image, interleaved rounds (the order rotates each round)
// of decode with both, then q80 encode with jpeg-js and oximg's three
// encoders from the same pixels; prints one JSON object of summed
// per-image medians. oximg's decode is the reference pixels: it is
// pixel-identical to libjpeg-turbo. sweep: encodes each binary PPM at
// several qualities with all four, for jpegjs_rd.sh to score.
// JPEGJS_DIR is an installed jpeg-js (npm i --prefix DIR jpeg-js@0.4.4,
// then DIR/node_modules/jpeg-js).
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { basename, resolve } from "node:path";
import { Oximg, ENCODERS } from "../../deploy/cloudflare-workers/wasm-worker/src/oximg.js";

const [mode, wasm, jpegjsDir, ...rest] = process.argv.slice(2);
const jpeg = (await import(resolve(jpegjsDir, "index.js"))).default;
const ox = new Oximg(new WebAssembly.Module(readFileSync(wasm)));

const jsDecode = (buf) =>
  jpeg.decode(buf, { useTArray: true, formatAsRGBA: false, maxMemoryUsageInMB: 4096 });
// jpeg-js encodes RGBA only.
const jsEncode = (rgba, w, h, q) => jpeg.encode({ data: rgba, width: w, height: h }, q).data;
const oxEncode = (rgb, w, h, q, e) => {
  const r = ox.encode(rgb, w, h, q, e);
  if (r.status) throw new Error(new TextDecoder().decode(r.bytes));
  return r.bytes;
};
const oxDecode = (buf) => {
  const r = ox.decode(buf);
  if (r.status) throw new Error(new TextDecoder().decode(r.bytes));
  return r;
};
function toRGBA(rgb) {
  const o = new Uint8Array((rgb.length / 3) * 4).fill(255);
  for (let i = 0, j = 0; i < rgb.length; i += 3, j += 4) o.set(rgb.subarray(i, i + 3), j);
  return o;
}
const median = (xs) => [...xs].sort((a, b) => a - b)[xs.length >> 1];

// Medians of `rounds` timed runs per candidate, after one warm-up each.
// Round r starts at candidate r mod n, so over n rounds every candidate
// runs in every position. (Reversing odd rounds on top of that undoes
// the rotation for n = 2: jpeg-js would always run first.)
function interleave(fns, rounds) {
  for (const f of fns) f();
  const t = fns.map(() => []);
  for (let r = 0; r < rounds; r++) {
    const order = fns.map((_, i) => (i + r) % fns.length);
    for (const i of order) {
      const t0 = performance.now();
      fns[i]();
      t[i].push(performance.now() - t0);
    }
  }
  return t.map(median);
}

if (mode === "speed") {
  const [rounds, ...files] = /^\d+$/.test(rest[0]) ? [+rest[0], ...rest.slice(1)] : [7, ...rest];
  const ms = { dec_jpegjs: 0, dec_oximg: 0, enc_jpegjs: 0, enc_jpegli: 0, enc_mozfast: 0, enc_mozsmall: 0 };
  let mp = 0;
  for (const f of files) {
    const buf = new Uint8Array(readFileSync(f));
    const [a, b] = interleave([() => jsDecode(buf), () => oxDecode(buf)], rounds);
    ms.dec_jpegjs += a;
    ms.dec_oximg += b;
    const { bytes: rgb, width: w, height: h } = oxDecode(buf);
    const rgba = toRGBA(rgb);
    mp += (w * h) / 1e6;
    const t = interleave(
      [
        () => jsEncode(rgba, w, h, 80),
        () => oxEncode(rgb, w, h, 80, ENCODERS.jpegli),
        () => oxEncode(rgb, w, h, 80, ENCODERS.mozfast),
        () => oxEncode(rgb, w, h, 80, ENCODERS.mozsmall),
      ],
      rounds,
    );
    ["enc_jpegjs", "enc_jpegli", "enc_mozfast", "enc_mozsmall"].forEach((k, i) => (ms[k] += t[i]));
  }
  const map = (f) => Object.fromEntries(Object.entries(ms).map(([k, v]) => [k, f(v)]));
  console.log(
    JSON.stringify({
      images: files.length,
      megapixels: +mp.toFixed(2),
      rounds,
      node: process.version,
      ms: map((v) => +v.toFixed(1)),
      mp_per_s: map((v) => +(mp / (v / 1000)).toFixed(1)),
      wasm_memory_mb: ox.memoryBytes / 1048576,
    }),
  );
} else if (mode === "sweep") {
  const [out, ...ppms] = rest;
  mkdirSync(out, { recursive: true });
  for (const f of ppms) {
    const { w, h, rgb } = readPPM(f);
    const rgba = toRGBA(rgb);
    const base = basename(f, ".ppm");
    for (const q of [30, 40, 50, 60, 70, 80, 85, 90, 95]) {
      writeFileSync(`${out}/${base}__jpegjs__${q}.jpg`, jsEncode(rgba, w, h, q));
      for (const [tag, e] of Object.entries(ENCODERS))
        writeFileSync(`${out}/${base}__${tag}__${q}.jpg`, oxEncode(rgb, w, h, q, e));
    }
  }
} else {
  console.error("usage: jpegjs_ab.mjs speed|sweep oximg.wasm JPEGJS_DIR ...");
  process.exit(2);
}

// Binary P6 with maxval 255, as `magick IN ppm:OUT` writes it.
function readPPM(path) {
  const b = readFileSync(path);
  const fields = [];
  let i = 0;
  while (fields.length < 4) {
    while (b[i] <= 32) i++;
    const s = i;
    while (b[i] > 32) i++;
    fields.push(b.subarray(s, i).toString());
  }
  const [magic, w, h, max] = fields;
  if (magic !== "P6" || max !== "255") throw new Error(`${path}: not an 8-bit P6`);
  return { w: +w, h: +h, rgb: new Uint8Array(b.subarray(i + 1, i + 1 + w * h * 3)) };
}
