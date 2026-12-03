// Node: the shared checks (checks.js), then what only Node can check:
// Buffer results and the jpeg-js call shapes, side by side with jpeg-js.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import jpegjs from "jpeg-js";
import * as api from "../index.js";
import { runChecks } from "./checks.js";

const FIX = new URL("../../tests/fixtures/", import.meta.url);
const load = async (name) => new Uint8Array(await readFile(new URL(name, FIX)));

test("calls before init() fail clearly", () => {
  assert.throws(() => api.decode(new Uint8Array(4)), { name: "OximgError", message: /await init\(\)/ });
});

test("shared checks", async () => {
  await api.init();
  const r = await runChecks(api, load);
  assert.deepEqual(r.failures, []);
  // browser.mjs compares every engine against these digests.
  if (process.env.OXIMG_NODE_DIGESTS) await writeFile(process.env.OXIMG_NODE_DIGESTS, JSON.stringify(r));
  console.log(JSON.stringify({ node: process.version, perf: r.perf }));
});

test("jpeg-js call shapes", async () => {
  await api.init();
  const src = await readFile(new URL("photo.jpg", FIX)); // a Buffer, as jpeg-js callers pass
  const ours = api.decode(src);
  const theirs = jpegjs.decode(src);
  assert.deepEqual(Object.keys(ours).sort(), ["data", "height", "width"]);
  assert.equal(ours.width, theirs.width);
  assert.equal(ours.height, theirs.height);
  assert.equal(ours.data.length, theirs.data.length);
  assert.ok(Buffer.isBuffer(ours.data) && Buffer.isBuffer(theirs.data));
  assert.ok(!Buffer.isBuffer(api.decode(src, { useTArray: true }).data));

  const enc = api.encode(theirs, 80);
  const ref = jpegjs.encode(theirs, 80);
  assert.deepEqual(Object.keys(enc).sort(), Object.keys(ref).sort());
  assert.ok(Buffer.isBuffer(enc.data));
  assert.equal(api.probe(enc.data).format, "jpeg");
  // jpeg-js can read what we write.
  const back = jpegjs.decode(enc.data);
  assert.equal(back.width, 200);
  assert.equal(back.height, 150);

  // The default export is the jpeg-js object shape.
  const def = (await import("../index.js")).default;
  assert.equal(typeof def.decode, "function");
  assert.equal(typeof def.encode, "function");
});

test("init accepts bytes and a compiled module", async () => {
  const bytes = await readFile(new URL("../dist/oximg.wasm", import.meta.url));
  const mod = await WebAssembly.compile(bytes);
  api.dispose();
  // init() is a no-op once an instance exists; dispose() leaves the
  // compiled module, so the next call re-instantiates from it.
  await api.init(mod);
  assert.equal(api.probe(await load("photo.jpg")).width, 200);
});
