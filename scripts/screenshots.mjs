#!/usr/bin/env node
// Takes the screenshots in docs/images/ from a running Induction, so they
// don't have to be retaken by hand when the page changes.
//
//   node scripts/screenshots.mjs [--config FILE] [--only NAME[,NAME...]] [--out DIR]
//
// It needs Node 22 or later, a Chromium or Chrome, a built `induction`, and a
// database of activities. Nothing is installed from npm.
//
// What to show comes from a config file (default: screenshots.local.json at
// the top of the repository, which git ignores, as it says where your
// activities are). scripts/screenshots.example.json shows its shape.
//
// The database's saved layers are REPLACED by the ones in the config, so use
// a database made for this, not the one you care about.
//
// The basemap is fetched from the map tile servers the page normally uses.
// Nothing else leaves this computer.

import { spawn, spawnSync } from "node:child_process";
import { createReadStream, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { homedir, tmpdir } from "node:os";
import { extname, join, resolve } from "node:path";

const ROOT = resolve(new URL("..", import.meta.url).pathname);
const args = process.argv.slice(2);
const option = (name, fallback) => {
  const at = args.indexOf(name);
  return at >= 0 ? args[at + 1] : fallback;
};
const configPath = resolve(ROOT, option("--config", "screenshots.local.json"));
if (!existsSync(configPath)) {
  console.error(`No config at ${configPath}. Copy scripts/screenshots.example.json there and edit it.`);
  process.exit(2);
}
const config = JSON.parse(readFileSync(configPath, "utf8"));
const OUT = resolve(ROOT, option("--out", config.out ?? "docs/images"));
const only = option("--only", null)?.split(",") ?? null;
const BINARY = resolve(ROOT, config.binary ?? "target/release/induction");
const DB = resolve(ROOT, config.db);
const PORT = config.port ?? 8163;
const BASE = `http://127.0.0.1:${PORT}/`;
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

for (const [what, path] of [["induction binary", BINARY], ["database", DB]]) {
  if (!existsSync(path)) {
    console.error(`The ${what} isn't at ${path}.`);
    process.exit(2);
  }
}
mkdirSync(OUT, { recursive: true });

// ---------- the browser

function findBrowser() {
  const named = [process.env.CHROME, config.chromium].filter(Boolean);
  const onPath = ["chromium", "chromium-browser", "google-chrome", "google-chrome-stable", "chrome-headless-shell"];
  const fixed = [
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
  ];
  for (const path of [...named, ...fixed]) if (existsSync(path)) return path;
  for (const name of onPath) {
    const found = spawnSync("which", [name], { encoding: "utf8" });
    if (found.status === 0) return found.stdout.trim();
  }
  // A browser that Playwright downloaded
  const cache = join(homedir(), ".cache/ms-playwright");
  const shell = spawnSync("sh", ["-c", `ls -d ${cache}/chromium_headless_shell*/chrome-headless-shell-*/chrome-headless-shell 2>/dev/null | tail -1`], { encoding: "utf8" });
  if (shell.stdout.trim()) return shell.stdout.trim();
  console.error("No Chromium or Chrome found. Set CHROME to its path, or \"chromium\" in the config.");
  process.exit(2);
}

const scratch = mkdtempSync(join(tmpdir(), "induction-shots-"));
const children = [];
function cleanUp() {
  for (const child of children) child.kill();
  rmSync(scratch, { recursive: true, force: true });
}
process.on("exit", cleanUp);
process.on("SIGINT", () => process.exit(130));

async function launch() {
  const port = PORT + 1;
  const proc = spawn(
    findBrowser(),
    [
      "--headless=new",
      `--remote-debugging-port=${port}`,
      `--user-data-dir=${join(scratch, "profile")}`,
      "--no-first-run",
      "--hide-scrollbars",
      "--enable-unsafe-swiftshader",
      "--use-gl=angle",
      "--use-angle=swiftshader",
      "about:blank",
    ],
    { stdio: "ignore" },
  );
  children.push(proc);
  let targets;
  for (let i = 0; i < 75 && !targets; i++) {
    try {
      targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
    } catch {
      await sleep(200);
    }
  }
  if (!targets) throw new Error("the browser didn't start");
  const ws = new WebSocket(targets.find((t) => t.type === "page").webSocketDebuggerUrl);
  await new Promise((opened, failed) => {
    ws.onopen = opened;
    ws.onerror = failed;
  });

  let nextId = 1;
  const pending = new Map();
  const listeners = [];
  let lastTraffic = Date.now();
  ws.onmessage = (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.id) {
      const { done, failed } = pending.get(msg.id);
      pending.delete(msg.id);
      msg.error ? failed(new Error(JSON.stringify(msg.error))) : done(msg.result);
      return;
    }
    if (msg.method?.startsWith("Network.")) lastTraffic = Date.now();
    listeners.forEach((fn) => fn(msg));
  };
  const send = (method, params = {}) =>
    new Promise((done, failed) => {
      const id = nextId++;
      pending.set(id, { done, failed });
      ws.send(JSON.stringify({ id, method, params }));
    });

  const page = {
    send,
    async goto(url) {
      const loaded = new Promise((done) => {
        const fn = (msg) => {
          if (msg.method !== "Page.loadEventFired") return;
          listeners.splice(listeners.indexOf(fn), 1);
          done();
        };
        listeners.push(fn);
      });
      await send("Page.navigate", { url });
      await loaded;
    },
    // An expression, or a function with arguments that JSON can carry
    async eval(expr, ...fnArgs) {
      const expression = typeof expr === "function" ? `(${expr})(...${JSON.stringify(fnArgs)})` : expr;
      const res = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
      if (res.exceptionDetails) throw new Error(res.exceptionDetails.exception?.description ?? res.exceptionDetails.text);
      return res.result.value;
    },
    async waitFor(expr, timeout = 20000) {
      const start = Date.now();
      while (Date.now() - start < timeout) {
        if (await page.eval(expr)) return;
        await sleep(100);
      }
      throw new Error(`timed out waiting for ${expr}`);
    },
    // The map is drawn when nothing has been fetched for a while. (Requests
    // still open aren't counted: the page keeps some open for a long time.)
    async settle(quiet = 2000, timeout = 60000) {
      const start = Date.now();
      await sleep(300);
      while (Date.now() - start < timeout) {
        if (Date.now() - lastTraffic > quiet) return;
        await sleep(100);
      }
      console.warn("  (still loading after a minute; taking the picture anyway)");
    },
    viewport: (width, height, scale = 1) =>
      send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: scale, mobile: false }),
    colorScheme: (value) => send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value }] }),
    async click(x, y) {
      await send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
      for (const type of ["mousePressed", "mouseReleased"]) {
        await send("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
      }
    },
    // `clip` is in CSS pixels. The format follows the file's extension.
    async shot(name, clip) {
      const jpeg = /\.jpe?g$/.test(name);
      const res = await send("Page.captureScreenshot", {
        format: jpeg ? "jpeg" : "png",
        ...(jpeg ? { quality: 88 } : {}),
        ...(clip ? { clip: { ...clip, scale: 1 } } : {}),
      });
      writeFileSync(join(OUT, name), Buffer.from(res.data, "base64"));
      console.log(`  ${name}`);
    },
  };
  await send("Page.enable");
  await send("Runtime.enable");
  await send("Network.enable");
  return page;
}

// ---------- helpers for the map page

const run = (cmdArgs, input) => {
  const res = spawnSync(BINARY, ["--db", DB, ...cmdArgs], { encoding: "utf8", input });
  if (res.status !== 0) throw new Error(`induction ${cmdArgs.join(" ")} failed:\n${res.stderr}`);
  return res.stdout;
};

// The middle of the first visible element matching `selector` (whose text
// starts with `text`, if given)
const middle = (page, selector, text) =>
  page.eval(
    (selector, text) => {
      const el = [...document.querySelectorAll(selector)]
        .filter((el) => el.getClientRects().length)
        .find((el) => !text || el.textContent.trim().startsWith(text));
      if (!el) return null;
      el.scrollIntoView({ block: "nearest" });
      const r = el.getBoundingClientRect();
      return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
    },
    selector,
    text ?? null,
  );
async function click(page, selector, text) {
  const at = await middle(page, selector, text);
  if (!at) throw new Error(`nothing to click for ${selector}${text ? ` "${text}"` : ""}`);
  await page.click(at.x, at.y);
  await sleep(450);
}
const box = (page, selector, pad = 0) =>
  page.eval(
    (selector, pad) => {
      const r = document.querySelector(selector).getBoundingClientRect();
      const x = Math.max(0, r.x - pad);
      const y = Math.max(0, r.y - pad);
      return {
        x,
        y,
        width: Math.min(window.innerWidth, r.right + pad) - x,
        height: Math.min(window.innerHeight, r.bottom + pad) - y,
      };
    },
    selector,
    pad,
  );
const closeWindows = async (page) => {
  await page.eval(() => document.querySelectorAll("dialog[open]").forEach((d) => d.close()));
  await sleep(200);
};
const select = (page, id, value) =>
  page.eval(
    (id, value) => {
      const el = document.getElementById(id);
      el.value = value;
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
    },
    id,
    value,
  );
async function panel(page, open) {
  const isOpen = await page.eval(`document.getElementById("panel-toggle").ariaExpanded === "true"`);
  if (isOpen === open) return;
  await page.eval(() => {
    const toggle = document.getElementById("panel-toggle");
    toggle.click();
    toggle.blur();
  });
  await sleep(500);
}

// Opens the page fresh at a place, with `layers` as the saved layers, those
// in `shown` shown, and the rest hidden. `place` is
// "zoom/latitude/longitude", as in a copied link.
async function openMap(page, { theme = "dark", width, height, scale = 1, place, shown, basemap, panelOpen = false, layers = config.layers }) {
  run(["layers", "import", "-"], JSON.stringify({ layers }));
  await page.viewport(width, height, scale);
  await page.colorScheme(theme);
  await page.goto("about:blank");
  await page.goto(BASE);
  await page.eval(() => localStorage.clear());
  await page.goto("about:blank");
  await page.goto(`${BASE}#map=${place}`);
  await page.waitFor(`document.querySelectorAll("#layer-list [data-layer-control^='name-']").length > 0`);
  if (basemap) await select(page, "basemap-select", basemap);
  // A layer's name is a button which shows or hides it
  await page.eval((shown) => {
    for (const name of document.querySelectorAll("#layer-list [data-layer-control^='name-']")) {
      const id = name.dataset.layerControl.slice(5);
      if ((name.getAttribute("aria-pressed") === "true") !== shown.includes(id)) name.click();
    }
  }, shown);
  await panel(page, panelOpen);
  await page.eval(() => document.activeElement?.blur());
  await page.settle();
}

// ---------- the pictures

const shots = {
  // The README's first picture: the layers in the config, panel open
  async hero(page) {
    await openMap(page, { width: 1800, height: 813, place: config.hero.place, shown: config.hero.shown, panelOpen: true });
    await page.shot("hero.jpg");
  },

  async "light-theme"(page) {
    const c = config.light;
    await openMap(page, { theme: "light", width: 1600, height: 906, place: c.place, shown: c.shown, basemap: c.basemap ?? "positron" });
    await page.shot("light-theme.jpg");
  },

  async "add-layer"(page) {
    await openMap(page, { width: 1280, height: 1000, scale: 2, place: config.hero.place, shown: config.hero.shown, panelOpen: true });
    await click(page, "#add-layer");
    await sleep(800);
    await page.shot("add-layer.png", await box(page, "dialog[open] .__panel", 8));
    await closeWindows(page);
  },

  async "edit-layer"(page) {
    const c = config.editLayer;
    await openMap(page, { width: 1280, height: 1000, scale: 2, place: config.hero.place, shown: c.shown, layers: c.layers, panelOpen: true });
    await click(page, `#layer-list [data-layer-control="edit-${c.layer}"]`);
    await sleep(800);
    await page.eval(() => document.activeElement?.blur());
    await page.shot("edit-layer.png", await box(page, "dialog[open] .__panel", 8));
    await closeWindows(page);
  },

  async settings(page) {
    await openMap(page, { width: 1280, height: 1000, scale: 2, place: config.hero.place, shown: config.hero.shown, panelOpen: true });
    await click(page, "#settings-button");
    await page.eval(() => document.activeElement?.blur());
    await page.shot("settings.png", await box(page, "dialog[open] .__panel", 8));
    await closeWindows(page);
  },

  async "export-image-bar"(page) {
    await openMap(page, { width: 1280, height: 800, scale: 2, place: config.hero.place, shown: config.hero.shown, panelOpen: true });
    await click(page, "#map-overlay .share > button");
    await click(page, "#map-overlay .share .__menu button", "Export");
    await page.eval(() => document.activeElement?.blur());
    await page.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 5, y: 795 });
    await sleep(300);
    await page.shot("export-image-bar.png", await box(page, ".select-hint", 10));
  },

  // The list of activities at a clicked point (the middle of the map), with
  // their tracks drawn
  async inspect(page) {
    const c = config.inspect;
    const [width, height] = [1000, 1100];
    await openMap(page, { width, height, scale: 2, place: c.place, shown: c.shown });
    await page.click(width / 2, height / 2);
    await page.waitFor(`!!document.querySelector(".activity-popup")`);
    await page.settle(1000);
    // The list, and some of the map on the side its pointer is
    const list = await box(page, ".activity-popup", 0);
    const above = list.y + list.height / 2 < height / 2;
    const y = above ? list.y - 12 : height / 2 - 170;
    await page.shot("inspect.png", { x: list.x - 15, y, width: list.width + 30, height: (above ? height / 2 + 170 : list.y + list.height + 12) - y });
  },

  // The page `induction export --viewer` writes, with its basemap menu open
  async viewer(page) {
    const c = config.viewer;
    const dir = join(scratch, "viewer");
    mkdirSync(dir, { recursive: true });
    const options = ["--viewer", "--bounds", c.bounds, "--name", c.name];
    if (c.description) options.push("--description", c.description);
    if (c.attribution) options.push("--attribution", c.attribution);
    if (c.layer) options.push("--layer", c.layer);
    run(["export", join(dir, "heatmap.pmtiles"), ...options]);
    const port = PORT + 2;
    const server = serveFiles(dir, port);
    await page.viewport(1600, 800);
    await page.colorScheme("dark");
    await page.goto("about:blank");
    await page.goto(`http://127.0.0.1:${port}/${c.place ? `#map=${c.place}` : ""}`);
    await page.waitFor(`!!document.querySelector(".basemap-control button")`);
    await page.settle();
    await click(page, ".basemap-control button");
    await page.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 5, y: 795 });
    await sleep(300);
    await page.shot("viewer.jpg");
    server.close();
  },

  // A privacy mask. The mask is whatever the database already has (see
  // `induction mask`). Not taken unless asked for with --only mask: look at
  // the picture before publishing it, as it shows where the mask is.
  async mask(page) {
    const c = config.mask;
    await openMap(page, { width: 1600, height: 906, place: c.place, shown: c.shown });
    await page.shot("mask.jpg");
  },
};
const optional = ["mask"];

// Static files, with the range requests PMTiles needs
function serveFiles(dir, port) {
  const types = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".json": "application/json", ".woff2": "font/woff2", ".pbf": "application/x-protobuf" };
  const server = createServer((req, res) => {
    const path = join(dir, decodeURIComponent(new URL(req.url, "http://x").pathname).replace(/\/$/, "/index.html"));
    if (!path.startsWith(dir) || !existsSync(path) || !statSync(path).isFile()) return void res.writeHead(404).end();
    const size = statSync(path).size;
    const headers = { "Content-Type": types[extname(path)] ?? "application/octet-stream", "Accept-Ranges": "bytes" };
    const range = /^bytes=(\d+)-(\d*)$/.exec(req.headers.range ?? "");
    if (!range) {
      res.writeHead(200, { ...headers, "Content-Length": size });
      return void createReadStream(path).pipe(res);
    }
    const start = Number(range[1]);
    const end = Math.min(range[2] ? Number(range[2]) : size - 1, size - 1);
    res.writeHead(206, { ...headers, "Content-Range": `bytes ${start}-${end}/${size}`, "Content-Length": end - start + 1 });
    createReadStream(path, { start, end }).pipe(res);
  });
  server.listen(port, "127.0.0.1");
  return server;
}

// ---------- run

const wanted = only ?? Object.keys(shots).filter((name) => !optional.includes(name));
const unknown = wanted.filter((name) => !shots[name]);
if (unknown.length) {
  console.error(`No such picture: ${unknown.join(", ")}. There are: ${Object.keys(shots).join(", ")}.`);
  process.exit(2);
}

const server = spawn(BINARY, ["--db", DB, "serve", "--host", "127.0.0.1", "--port", String(PORT), "--render", "--inspect", "--upload"], { stdio: "ignore" });
children.push(server);
for (let i = 0; ; i++) {
  try {
    await fetch(`${BASE}api/server`);
    break;
  } catch {
    if (i > 50) throw new Error("the server didn't start");
    await sleep(200);
  }
}

const page = await launch();
console.log(`Writing to ${OUT}`);
let failed = 0;
for (const name of wanted) {
  try {
    await shots[name](page);
  } catch (err) {
    failed++;
    console.error(`  ${name}: ${err.message}`);
  }
}
process.exit(failed ? 1 : 0);
