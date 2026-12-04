// Runs checks.js in Chromium, Firefox and WebKit, on the main thread
// and in a module Worker, and requires every digest to match Node's:
// the same wasm must give the same bytes in every engine. Prints one
// JSON object (failures, mismatches, per-engine MP/s); exits 1 on any.
//
//   npx playwright install chromium firefox webkit   # once
//   npm run test:browser [-- chromium firefox webkit]
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { extname } from "node:path";
import { fileURLToPath } from "node:url";
import * as playwright from "playwright";
import * as api from "../index.js";
import { runChecks } from "./checks.js";

const PKG = fileURLToPath(new URL("..", import.meta.url));
const FIX = fileURLToPath(new URL("../../tests/fixtures/", import.meta.url));
const TYPES = { ".html": "text/html", ".js": "text/javascript", ".wasm": "application/wasm" };

await api.init();
const node = await runChecks(api, async (n) => new Uint8Array(await readFile(FIX + n)));

// /npm/... is the package, /fixtures/... the repo's test fixtures.
const server = createServer(async (req, res) => {
  const path = decodeURIComponent(new URL(req.url, "http://x").pathname);
  const file = path.startsWith("/npm/") ? PKG + path.slice(5) : path.startsWith("/fixtures/") ? FIX + path.slice(10) : null;
  try {
    if (!file || file.includes("..")) throw new Error("not served");
    const body = await readFile(file);
    res.writeHead(200, { "content-type": TYPES[extname(file)] ?? "application/octet-stream" });
    res.end(body);
  } catch {
    res.writeHead(404).end();
  }
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${server.address().port}`;

const engines = process.argv.slice(2).length ? process.argv.slice(2) : ["chromium", "firefox", "webkit"];
const out = { node: { version: process.version, failures: node.failures, perf: node.perf }, digests_compared: Object.keys(node.digests).length, engines: {} };
let bad = node.failures.length > 0;
for (const name of engines) {
  const browser = await playwright[name].launch();
  try {
    const page = await browser.newPage();
    const errors = [];
    page.on("pageerror", (e) => errors.push(String(e)));
    await page.goto(`${base}/npm/test/page.html`);
    await page.waitForFunction(() => window.__result, null, { timeout: 180_000 });
    const r = await page.evaluate(() => window.__result);
    const entry = { version: browser.version(), pageErrors: errors };
    for (const where of ["main", "worker"]) {
      const res = r[where];
      const mismatched = Object.keys(node.digests).filter((k) => res.digests?.[k] !== node.digests[k]);
      entry[where] = { failures: res.failures, mismatched, perf: res.perf };
      bad ||= res.failures.length > 0 || mismatched.length > 0;
    }
    bad ||= errors.length > 0;
    out.engines[name] = entry;
  } finally {
    await browser.close();
  }
}
server.close();
out.ok = !bad;
console.log(JSON.stringify(out, null, 2));
process.exit(bad ? 1 : 0);
