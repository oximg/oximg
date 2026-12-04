// The checks every runtime runs: Node (node.test.js) and each browser,
// on the main thread and in a Worker (browser.mjs). They return digests
// of every output, so the runner can require byte-identical results
// across engines, plus failures and timings.
//
//   runChecks(api, load) -> { digests, failures, perf }
//   api: the package's exports; load(name): fixture bytes from tests/fixtures.

export const JPEGS = ["photo.jpg", "tiny.jpg", "cmyk_prog.jpg", "cmyk_sub.jpg", "cmyk_ycck.jpg"];

async function sha256(u8) {
  const d = await crypto.subtle.digest("SHA-256", u8);
  return Array.from(new Uint8Array(d), (b) => b.toString(16).padStart(2, "0")).join("");
}

// Deterministic photo-like pixels (gradients plus noise), so timing runs
// on a 3 MP frame without a large committed fixture.
function synthetic(w, h) {
  const px = new Uint8Array(w * h * 4);
  let s = 0x9e3779b9;
  for (let y = 0, i = 0; y < h; y++) {
    for (let x = 0; x < w; x++, i += 4) {
      s ^= s << 13; s ^= s >>> 17; s ^= s << 5;
      const n = (s >>> 24) & 31;
      px[i] = ((x * 255) / w + n) & 255;
      px[i + 1] = ((y * 255) / h + n) & 255;
      px[i + 2] = (((x + y) * 127) / (w + h) + n) & 255;
      px[i + 3] = 255;
    }
  }
  return px;
}

const median = (xs) => [...xs].sort((a, b) => a - b)[xs.length >> 1];
function time(f, n = 5) {
  f();
  const t = [];
  for (let i = 0; i < n; i++) {
    const t0 = performance.now();
    f();
    t.push(performance.now() - t0);
  }
  return median(t);
}

export async function runChecks(api, load) {
  const digests = {};
  const failures = [];
  const check = (ok, what) => ok || failures.push(what);
  const throws = (f, pattern, what) => {
    try {
      f();
      failures.push(`${what}: did not throw`);
    } catch (e) {
      check(e instanceof api.OximgError && pattern.test(e.message), `${what}: threw ${e?.name}: ${e?.message}`);
    }
  };

  for (const name of JPEGS) {
    const src = await load(name);
    const rgba = api.decode(src, { useTArray: true });
    const rgb = api.decode(src, { formatAsRGBA: false, useTArray: true });
    digests[`decode:${name}`] = await sha256(rgba.data);
    check(rgba.data.length === rgba.width * rgba.height * 4, `${name}: RGBA length`);
    let same = rgb.data.length === rgba.width * rgba.height * 3;
    for (let i = 0, j = 0; same && i < rgb.data.length; i += 3, j += 4) {
      same = rgb.data[i] === rgba.data[j] && rgb.data[i + 1] === rgba.data[j + 1] &&
        rgb.data[i + 2] === rgba.data[j + 2] && rgba.data[j + 3] === 255;
    }
    check(same, `${name}: RGB and RGBA decodes disagree`);
  }

  const photo = api.decode(await load("photo.jpg"), { useTArray: true });
  check(photo.width === 200 && photo.height === 150, `photo.jpg is ${photo.width}x${photo.height}`);
  const rgbOnly = new Uint8Array(photo.width * photo.height * 3);
  for (let i = 0, j = 0; j < photo.data.length; i += 3, j += 4) rgbOnly.set(photo.data.subarray(j, j + 3), i);
  for (const encoder of ["jpegli", "mozfast", "mozsmall"]) {
    const jpg = api.encode(photo, 80, { encoder });
    digests[`encode:${encoder}`] = await sha256(jpg.data);
    const fromRgb = api.encode({ data: rgbOnly, width: photo.width, height: photo.height }, 80, { encoder });
    check((await sha256(fromRgb.data)) === digests[`encode:${encoder}`], `${encoder}: RGB and RGBA input encode differently`);
    const back = api.decode(jpg.data);
    check(back.width === 200 && back.height === 150, `${encoder}: round trip is ${back.width}x${back.height}`);
  }
  digests["encode:default-quality"] = await sha256(api.encode(photo).data);
  // jpeg-js's quality rules: 0 is 50, the rest clamps to 1..100.
  const q = async (v) => sha256(api.encode(photo, v).data);
  check((await q(0)) === digests["encode:default-quality"], "quality 0 is not 50");
  check((await q(-5)) === (await q(1)), "quality -5 is not clamped to 1");
  check((await q(150)) === (await q(100)), "quality 150 is not clamped to 100");

  for (const [name, opts, want] of [
    ["photo.jpg", { width: 100, height: 100, format: "webp" }, ["webp", 100, 75]],
    ["rgba.png", { format: "jpeg" }, ["jpeg"]],
    ["photo.webp", { width: 64, height: 64, format: "png" }, ["png", 64]],
    ["still.gif", {}, ["webp"]],
    ["anim.gif", { width: 50, height: 50 }, ["webp"]],
  ]) {
    const out = api.transform(await load(name), opts);
    digests[`transform:${name}`] = await sha256(out.data);
    const p = api.probe(out.data);
    check(out.format === want[0] && p.format === want[0], `${name}: transform gave ${out.format}, probe ${p.format}`);
    if (want[1]) check(p.width === want[1], `${name}: transform width ${p.width}, want ${want[1]}`);
    if (want[2]) check(p.height === want[2], `${name}: transform height ${p.height}, want ${want[2]}`);
  }

  // Errors are OximgErrors, and a trap resets the instance: the next
  // call works and gives the same bytes.
  const [bogus, png, jpeg] = [await load("bogus_huffman.jpg"), await load("rgba.png"), await load("photo.jpg")];
  throws(() => api.decode(bogus), /could not process|Undecodable/, "bogus_huffman.jpg");
  check((await sha256(api.decode(jpeg, { useTArray: true }).data)) === digests["decode:photo.jpg"], "decode after a trap differs");
  throws(() => api.decode(png), /not a JPEG/, "decode(png)");
  throws(() => api.decode(jpeg, { maxResolutionInMP: 0.01 }), /maxResolutionInMP/, "maxResolutionInMP");
  throws(() => api.decode(jpeg, { maxMemoryUsageInMB: 0.01 }), /maxMemoryUsageInMB/, "maxMemoryUsageInMB");
  // The estimate follows the frame header. cmyk_prog.jpg (64x48,
  // progressive CMYK) is 20 B/px as RGBA, 0.059 MB; the flat 11 B/px a
  // baseline photo needs would have let it through at 0.045.
  const cmykProg = await load("cmyk_prog.jpg");
  throws(() => api.decode(cmykProg, { maxMemoryUsageInMB: 0.045 }), /maxMemoryUsageInMB/, "progressive CMYK estimate");
  check(api.decode(cmykProg, { maxMemoryUsageInMB: 0.06 }).width === 64, "progressive CMYK under its estimate");
  check(api.decode(jpeg, { maxMemoryUsageInMB: 0.33 }).width === 200, "baseline photo under its 11 B/px estimate");
  // The decoder's 64 MP ceiling holds whatever maxResolutionInMP says:
  // photo.jpg with its frame header claiming 8192x8192.
  const huge = jpeg.slice();
  for (let i = 2; ; i += 2 + ((huge[i + 2] << 8) | huge[i + 3])) {
    if (huge[i + 1] >= 0xc0 && huge[i + 1] <= 0xc2) {
      huge.set([0x20, 0x00, 0x20, 0x00], i + 5);
      break;
    }
  }
  throws(() => api.decode(huge, { maxResolutionInMP: 1000 }), /at most 64MP/, "64 MP ceiling");
  throws(() => api.encode({ data: new Uint8Array(10), width: 4, height: 4 }), /want 4x4x4/, "encode(short buffer)");
  throws(() => api.encode(photo, 80, { encoder: "nope" }), /unknown encoder/, "encode(unknown encoder)");
  throws(() => api.encode({ data: new Uint8Array(65501 * 4), width: 65501, height: 1 }), /65500/, "encode(65501 px)");
  throws(() => api.transform(jpeg, { format: "gif" }), /unknown format/, "transform(gif)");

  // Timing on a synthetic 2000x1500 frame. Its digests are checked too.
  const [w, h] = [2000, 1500];
  const synth = { data: synthetic(w, h), width: w, height: h };
  const jpg = api.encode(synth, 80).data;
  digests["encode:synthetic"] = await sha256(jpg);
  digests["decode:synthetic"] = await sha256(api.decode(jpg, { useTArray: true }).data);
  const mp = (w * h) / 1e6;
  const perf = {
    decode_mp_s: +(mp / (time(() => api.decode(jpg)) / 1000)).toFixed(1),
    encode_jpegli_mp_s: +(mp / (time(() => api.encode(synth, 80)) / 1000)).toFixed(1),
    encode_mozfast_mp_s: +(mp / (time(() => api.encode(synth, 80, { encoder: "mozfast" })) / 1000)).toFixed(1),
    memory_mb: api.memoryUsage() / 2 ** 20,
  };
  api.dispose();
  check(api.memoryUsage() === 0, "dispose() kept the instance");
  return { digests, failures, perf };
}
