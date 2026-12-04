// Smoke for runtimes without node:test (Deno, Bun): load the package the
// default way, decode, encode and transform one fixture, print JSON.
//   deno run --allow-read test/runtime-smoke.mjs | bun test/runtime-smoke.mjs
import { readFile } from "node:fs/promises";
import { init, decode, encode, transform, probe } from "../index.js";

const photo = new Uint8Array(await readFile(new URL("../../tests/fixtures/photo.jpg", import.meta.url)));
await init();
const raw = decode(photo, { useTArray: true });
const jpg = encode(raw, 80).data;
const webp = transform(photo, { width: 100, height: 100, format: "webp" });
const out = {
  runtime: globalThis.Deno ? `deno ${Deno.version.deno}` : globalThis.Bun ? `bun ${Bun.version}` : `node ${process.version}`,
  decode: [raw.width, raw.height, raw.data.length],
  encode: probe(jpg),
  transform: probe(webp.data),
};
out.ok = out.decode.join() === "200,150,120000" && out.encode.format === "jpeg" && out.transform.width === 100;
console.log(JSON.stringify(out));
if (!out.ok) throw new Error("smoke failed");
