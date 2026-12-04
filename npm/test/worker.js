// The Worker half of page.html: the same checks off the main thread.
import * as api from "../index.js";
import { runChecks } from "./checks.js";

const load = async (name) => new Uint8Array(await (await fetch(`/fixtures/${name}`)).arrayBuffer());
api
  .init()
  .then(() => runChecks(api, load))
  .then(
    (r) => postMessage(r),
    (e) => postMessage({ failures: [`threw: ${e?.stack ?? e}`] }),
  );
