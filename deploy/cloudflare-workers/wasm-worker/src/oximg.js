// oximg's wasip1 reactor behind a small JS API, shared by the Worker
// (index.js) and the node benches in bench/platforms/ (wasm_simd_ab.mjs,
// jpegjs_ab.mjs).

const ENOSYS = 52, EBADF = 8;

// The handful of WASI calls wasi-libc and Rust std make here: stdio to
// the console, a clock, randomness for HashMap seeds; no files, env,
// or argv. Anything else answers ENOSYS.
function wasiImports(memory) {
  const dv = () => new DataView(memory().buffer);
  const u8 = () => new Uint8Array(memory().buffer);
  const impl = {
    fd_write(fd, iovs, n, nwritten) {
      const v = dv();
      let total = 0, text = "";
      for (let i = 0; i < n; i++) {
        const p = v.getUint32(iovs + i * 8, true), l = v.getUint32(iovs + i * 8 + 4, true);
        text += new TextDecoder().decode(u8().subarray(p, p + l));
        total += l;
      }
      v.setUint32(nwritten, total, true);
      if (fd !== 1 && fd !== 2) return EBADF;
      console.log(`[wasm fd${fd}] ${text.trimEnd()}`);
      return 0;
    },
    environ_sizes_get(c, s) { dv().setUint32(c, 0, true); dv().setUint32(s, 0, true); return 0; },
    environ_get() { return 0; },
    args_sizes_get(c, s) { dv().setUint32(c, 0, true); dv().setUint32(s, 0, true); return 0; },
    args_get() { return 0; },
    clock_time_get(_id, _prec, out) {
      // Workers freezes timers during execution; good enough for logs.
      dv().setBigUint64(out, BigInt(Date.now()) * 1000000n, true);
      return 0;
    },
    random_get(p, l) { crypto.getRandomValues(u8().subarray(p, p + l)); return 0; },
    proc_exit(code) { throw new Error(`wasm called exit(${code})`); },
    fd_prestat_get() { return EBADF; },
    fd_close() { return EBADF; },
    sched_yield() { return 0; },
  };
  return new Proxy(impl, { get: (t, k) => t[k] ?? (() => ENOSYS) });
}

export const FORMATS = { jpg: 1, jpeg: 1, png: 2, webp: 3 };
export const TYPES = { 1: "image/jpeg", 2: "image/png", 3: "image/webp", 4: "image/avif", 5: "image/gif" };
export const ENCODERS = { jpegli: 0, mozfast: 1, mozsmall: 2 };

const imports = (memory) => ({ wasi_snapshot_preview1: wasiImports(memory) });

export class Oximg {
  /**
   * Synchronous: `new WebAssembly.Instance`. Browsers may refuse that
   * on the main thread for a module this size; use `Oximg.create`.
   * @param {WebAssembly.Module | WebAssembly.Instance} moduleOrInstance
   */
  constructor(moduleOrInstance) {
    let inst = moduleOrInstance;
    if (!(inst instanceof WebAssembly.Instance)) {
      inst = new WebAssembly.Instance(moduleOrInstance, imports(() => inst.exports.memory));
    }
    inst.exports._initialize?.();
    this.x = inst.exports;
  }

  /** @param {WebAssembly.Module} module */
  static async create(module) {
    let inst;
    inst = await WebAssembly.instantiate(module, imports(() => inst.exports.memory));
    return new Oximg(inst);
  }

  /** Linear memory never shrinks: this is the high-water mark. */
  get memoryBytes() {
    return this.x.memory.buffer.byteLength;
  }

  /**
   * Copies `input` into linear memory, runs `fn(ptr, len, ...args)`, and
   * reads back the Out it returns (seven u32 words, see lib.rs).
   * Throws WebAssembly.RuntimeError on a trap (panic=abort: libjpeg's
   * fatal errors, OOM), after which this instance must be dropped.
   * @returns {{status: number, format: number, bytes: Uint8Array, width: number, height: number}}
   */
  call(fn, input, ...args) {
    const x = this.x;
    const p = x.oximg_alloc(input.length);
    new Uint8Array(x.memory.buffer, p, input.length).set(input);
    try {
      const r = fn(p, input.length, ...args);
      const v = new DataView(x.memory.buffer);
      const [status, format, ptr, len, , width, height] = [0, 4, 8, 12, 16, 20, 24].map((o) => v.getUint32(r + o, true));
      const bytes = new Uint8Array(x.memory.buffer, ptr, len).slice();
      x.oximg_out_free(r);
      return { status, format, bytes, width, height };
    } finally {
      x.oximg_free(p, input.length);
    }
  }

  /** Any image to a resized JPEG/PNG/WebP: the server pipeline. */
  process(src, w, h, fmt, q) {
    return this.call(this.x.oximg_process, src, w, h, fmt, q);
  }

  /** Format code (see TYPES) and stored width/height, from the header. */
  probe(src) {
    return this.call(this.x.oximg_probe, src);
  }

  /** A JPEG to packed pixels at full size: RGB8, or RGBA8 for channels 4. */
  decode(src, channels = 3) {
    return this.call(this.x.oximg_decode, src, channels);
  }

  /** Packed RGB8 (or RGBA8, channels 4) to JPEG; `encoder` is one of ENCODERS. */
  encode(px, w, h, q, encoder = ENCODERS.jpegli, channels = 3) {
    return this.call(this.x.oximg_encode, px, w, h, channels, q, encoder);
  }
}
