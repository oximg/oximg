// @oximg/oximg: oximg's image pipeline as one WebAssembly module, for
// browsers, Web Workers, Node, Deno, Bun and Cloudflare Workers.
//
// decode() and encode() take and return what jpeg-js does, so code
// written for jpeg-js changes its import and adds `await init()`.
// transform() is the oximg server's resize pipeline.
import { Oximg, ENCODERS, FORMATS, TYPES } from "./dist/oximg.js";

const NAMES = { 1: "jpeg", 2: "png", 3: "webp", 4: "avif", 5: "gif" };
// The decoder's own ceiling: OXIMG_MAX_SRC_PIXELS defaults to 64 000 000
// (src/config.rs), and the WASI shim passes no environment to raise it.
const MAX_SOURCE_MP = 64;

// Upper bound on a full-size decode's linear-memory high-water mark, in
// bytes per pixel, from the JPEG's frame header. The measured high-water
// marks for 12 MP sources (RGB / RGBA output), against what this
// function estimates:
//   baseline 4:2:0 or 4:4:4  6.2-6.3 / 10.2-10.3   estimate  7 / 11
//   progressive 4:2:0        6.2 / 10.2             estimate 10 / 14
//   progressive 4:4:4        9.3 / 13.3             estimate 13 / 17
//   CMYK baseline            7.7 / 11.7             estimate  8 / 12
//   CMYK progressive        12.7 / 12.7             estimate 16 / 20
// That is a frame of 4-channel or 3-channel samples, plus RGBA output,
// plus the 16-bit coefficients a progressive scan keeps for each
// component at its sampled resolution.
function decodeBytesPerPx(layout, channels) {
  let n = (layout.components === 4 ? 8 : 7) + (channels === 4 ? 4 : 0);
  if (layout.progressive) n += 2 * layout.samplesPerPx;
  return n;
}

// The JPEG frame header (SOFn): component count, sampling, progressive.
// Without one, assume the costliest layout probe can still read.
function jpegLayout(b) {
  for (let i = 2; i + 4 <= b.length; ) {
    if (b[i] !== 0xff) return null;
    const m = b[i + 1];
    if (m === 0xff) {
      i++;
      continue;
    }
    const len = (b[i + 2] << 8) | b[i + 3];
    const sof = m >= 0xc0 && m <= 0xcf && m !== 0xc4 && m !== 0xc8 && m !== 0xcc;
    if (sof && i + 10 <= b.length) {
      const nf = b[i + 9];
      const comps = [];
      for (let c = 0; c < nf && i + 13 + 3 * c <= b.length; c++) {
        const hv = b[i + 11 + 3 * c];
        comps.push([hv >> 4, hv & 15]);
      }
      const hmax = Math.max(...comps.map((c) => c[0]), 1);
      const vmax = Math.max(...comps.map((c) => c[1]), 1);
      return {
        components: nf,
        progressive: (m & 3) === 2, // SOF2, SOF6, SOF10, SOF14
        samplesPerPx: comps.reduce((s, [h, v]) => s + (h * v) / (hmax * vmax), 0),
      };
    }
    if (m === 0xda) return null; // a scan before any frame header
    i += 2 + len;
  }
  return null;
}
const WORST_LAYOUT = { components: 4, progressive: true, samplesPerPx: 4 };

// jpeg-js's quality rules: unset or 0 means 50, then clamp to 1..100.
function jpegjsQuality(q) {
  const n = Number(q);
  if (!n) return 50;
  return Math.min(100, Math.max(1, n));
}

let compiled = null; // WebAssembly.Module, kept across instance resets
let current = null; // Oximg

export class OximgError extends Error {
  constructor(message, options) {
    super(message, options);
    this.name = "OximgError";
  }
}

async function compile(source) {
  if (source instanceof WebAssembly.Module) return source;
  if (source === undefined) source = new URL("./dist/oximg.wasm", import.meta.url);
  if (typeof source === "string") source = new URL(source, globalThis.location?.href ?? import.meta.url);
  if (source instanceof URL && source.protocol === "file:") {
    // A variable specifier, so bundlers targeting browsers leave it be.
    const fs = "node:fs/promises";
    const { readFile } = await import(/* @vite-ignore */ /* webpackIgnore: true */ fs);
    return WebAssembly.compile(await readFile(source));
  }
  if (source instanceof URL) source = await fetch(source);
  if (typeof Response !== "undefined" && source instanceof Response) {
    if (!source.ok) throw new OximgError(`fetching oximg.wasm: HTTP ${source.status}`);
    // compileStreaming insists on the wasm MIME type; plenty of static
    // servers send another.
    if (WebAssembly.compileStreaming && source.headers.get("content-type")?.startsWith("application/wasm")) {
      return WebAssembly.compileStreaming(source);
    }
    return WebAssembly.compile(await source.arrayBuffer());
  }
  return WebAssembly.compile(source);
}

/**
 * Loads the module. With no argument, it fetches `dist/oximg.wasm` next
 * to this file (or reads it, under Node). Also takes a URL, a Response,
 * the bytes, or a compiled WebAssembly.Module: Cloudflare Workers
 * cannot compile at runtime, so import the .wasm there and pass it.
 * Calling it again is a no-op.
 */
export async function init(source) {
  if (current) return;
  compiled = await compile(source);
  current = await Oximg.create(compiled);
}

/** init() without the await: takes a WebAssembly.Module or the bytes. */
export function initSync(source) {
  if (current) return;
  compiled = source instanceof WebAssembly.Module ? source : new WebAssembly.Module(source);
  current = new Oximg(compiled);
}

function instance() {
  if (current) return current;
  if (!compiled) throw new OximgError("call `await init()` before using @oximg/oximg");
  // After a trap or dispose(): a fresh instance of the same module.
  current = new Oximg(compiled);
  return current;
}

// A trap (libjpeg's fatal errors unwind, and the module is built
// panic=abort) leaves the instance unusable: drop it, so the next call
// starts clean, and report a normal error.
function run(f) {
  const ox = instance();
  let r;
  try {
    r = f(ox);
  } catch (e) {
    if (e instanceof WebAssembly.RuntimeError) {
      current = null;
      throw new OximgError("oximg could not process this input", { cause: e });
    }
    throw e;
  }
  if (r.status) throw new OximgError(new TextDecoder().decode(r.bytes));
  return r;
}

function bytes(input, what) {
  if (input instanceof Uint8Array) return input;
  if (input instanceof ArrayBuffer) return new Uint8Array(input);
  if (ArrayBuffer.isView(input)) return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
  throw new TypeError(`${what} must be a Uint8Array, an ArrayBuffer or a typed array view`);
}

// jpeg-js hands Node callers a Buffer; a Buffer over the same memory
// costs nothing.
const asBuffer = (u8) =>
  globalThis.Buffer ? globalThis.Buffer.from(u8.buffer, u8.byteOffset, u8.byteLength) : u8;

/** Format and stored dimensions from the header, without decoding. */
export function probe(src) {
  const r = run((ox) => ox.probe(bytes(src, "src")));
  return { format: NAMES[r.format], width: r.width, height: r.height };
}

/**
 * A JPEG to pixels at full size, jpeg-js's `decode`. Unlike jpeg-js,
 * EXIF orientation is applied, so width and height are as displayed.
 */
export function decode(jpegData, opts = {}) {
  const { formatAsRGBA = true, useTArray = false, maxResolutionInMP = 100, maxMemoryUsageInMB = 512 } = opts;
  const src = bytes(jpegData, "jpegData");
  const head = run((ox) => ox.probe(src));
  if (head.format !== FORMATS.jpeg) throw new OximgError(`not a JPEG (${NAMES[head.format] ?? "unknown format"})`);
  const channels = formatAsRGBA ? 4 : 3;
  const mp = (head.width * head.height) / 1e6;
  if (mp > maxResolutionInMP) {
    throw new OximgError(`maxResolutionInMP limit exceeded by ${(mp - maxResolutionInMP).toFixed(2)}MP`);
  }
  // jpeg-js's default is 100 MP; the decoder stops at 64 whatever the
  // option says, so say that here instead of surfacing its error.
  if (mp > MAX_SOURCE_MP) {
    throw new OximgError(`source is ${mp.toFixed(2)}MP; @oximg/oximg decodes at most ${MAX_SOURCE_MP}MP`);
  }
  const perPx = decodeBytesPerPx(jpegLayout(src) ?? WORST_LAYOUT, channels);
  const mb = (head.width * head.height * perPx) / 2 ** 20;
  if (mb > maxMemoryUsageInMB) {
    throw new OximgError(`maxMemoryUsageInMB limit exceeded by at least ${Math.ceil(mb - maxMemoryUsageInMB)}MB`);
  }
  const r = run((ox) => ox.decode(src, channels));
  return { width: r.width, height: r.height, data: useTArray ? r.bytes : asBuffer(r.bytes) };
}

/**
 * RGBA (or RGB) pixels to a JPEG, jpeg-js's `encode`. Alpha is dropped,
 * as in jpeg-js. `encoder` is "jpegli" (smallest files at a given
 * quality), "mozfast" (fastest) or "mozsmall". The quality scale is the
 * encoder's own, so q50 here is not jpeg-js's q50 in bytes or looks.
 * Out-of-range values follow jpeg-js: 0 or unset is 50, and the rest
 * clamps to 1..100.
 */
export function encode(imgData, quality = 50, { encoder = "jpegli" } = {}) {
  const { data, width, height } = imgData;
  const px = bytes(data, "imgData.data");
  const channels = px.length === width * height * 4 ? 4 : px.length === width * height * 3 ? 3 : 0;
  if (!channels) throw new OximgError(`imgData.data is ${px.length} bytes, want ${width}x${height}x4 (or x3)`);
  const enc = ENCODERS[encoder];
  if (enc === undefined) throw new OximgError(`unknown encoder ${encoder}; use ${Object.keys(ENCODERS).join(", ")}`);
  const r = run((ox) => ox.encode(px, width, height, jpegjsQuality(quality), enc, channels));
  return { data: asBuffer(r.bytes), width, height };
}

/**
 * The oximg server's pipeline: any JPEG, PNG, WebP or GIF in, fitted
 * inside width x height (0 = unbounded; never enlarged) and encoded as
 * `format` ("jpeg", "png" or "webp"; default: the source's, GIF to WebP).
 */
export function transform(src, { width = 0, height = 0, format, quality = 0 } = {}) {
  const fmt = format === undefined ? 0 : FORMATS[format];
  if (fmt === undefined) throw new OximgError(`unknown format ${format}; use jpeg, png or webp`);
  const r = run((ox) => ox.process(bytes(src, "src"), width, height, fmt, quality));
  return { data: r.bytes, format: NAMES[r.format], type: TYPES[r.format] };
}

/**
 * Drops the instance: linear memory never shrinks, so this is how a
 * long-lived page gets it back after a large image. The next call makes
 * a fresh instance.
 */
export function dispose() {
  current = null;
}

/** Bytes of linear memory the instance holds now (its high-water mark). */
export function memoryUsage() {
  return current ? current.memoryBytes : 0;
}

export default { init, initSync, decode, encode, transform, probe, dispose, memoryUsage, OximgError };
