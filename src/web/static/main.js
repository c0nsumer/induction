// Schedule microtask (wait until all synchrounous work is done)
const deferOnce = (obj, fn) => {
  obj.$$defer =
    obj.$$defer ||
    Promise.resolve()
      .then(() => fn())
      .finally(() => delete obj.$$defer);
};

const debounce = (fn, timeoutMs = 500) => {
  let id;
  return () => {
    if (id) window.clearTimeout(id);
    id = window.setTimeout(() => fn(), timeoutMs);
  };
};

const darkModeQuery = window.matchMedia("(prefers-color-scheme: dark)");

// "light" or "dark" when picked in settings, "auto" follows the OS setting
let themePreference = "auto";

// Read the choice from storage. Another tab may have changed it since.
function loadThemePreference() {
  themePreference = "auto";
  try {
    const stored = window.localStorage.getItem("theme");
    if (stored === "light" || stored === "dark") themePreference = stored;
  } catch (_err) {
    // Storage is unavailable, so the choice only lasts for this page load
  }
}
loadThemePreference();

function setThemePreference(theme) {
  themePreference = theme;
  try {
    if (theme === "auto") window.localStorage.removeItem("theme");
    else window.localStorage.setItem("theme", theme);
  } catch (_err) {}
  applyTheme();
}

function currentTheme() {
  if (themePreference !== "auto") return themePreference;
  return darkModeQuery.matches ? "dark" : "light";
}

function applyTheme() {
  document.documentElement.dataset.theme = currentTheme();
}

// This script loads from <head>, so the theme is set before first paint
applyTheme();
darkModeQuery.addEventListener("change", () => applyTheme());

// Preferences for this browser, kept in localStorage. They describe the
// device and how the page behaves on it, not what the map shows.
class Preferences {
  static STORAGE_KEY = "preferences";

  static DEFAULTS = {
    // The + and - buttons on the map
    zoom: true,
    // Tilting and rotating the map
    rotate: true,
    // Where the map starts: "last" is where it was left, "all" fits every
    // activity
    start: "last",
    // What distances and elevations are shown in. US English starts with
    // miles and feet.
    units: /^en-US$/i.test(navigator.language) ? "imperial" : "metric",
    // The "Use this layer" button on each layer, for OpenStreetMap editors
    editors: false,
    // Whether the map's panel was left open. "auto" until it's opened or
    // closed by hand: open if there's room for it.
    panel: "auto",
  };
  static CHOICES = {
    start: ["last", "all"],
    units: ["metric", "imperial"],
    panel: ["auto", "open", "closed"],
  };
  // What `start` was before, as `open`, and what each of its values is now
  static OLD_OPEN = { last: "last", overview: "all" };

  constructor() {
    this.values = { ...Preferences.DEFAULTS };
    this.load();
  }

  // Read the preferences from storage. Another tab may have changed them
  // since. Anything missing, or not of the kind expected, is the default.
  // If storage can't be read, the preferences stay as they are, and this
  // gives false.
  load() {
    const values = { ...Preferences.DEFAULTS };
    try {
      const stored = JSON.parse(
        window.localStorage.getItem(Preferences.STORAGE_KEY) ?? "{}",
      );
      for (const [key, fallback] of Object.entries(Preferences.DEFAULTS)) {
        const value = Object.hasOwn(stored ?? {}, key) ? stored[key] : null;
        const choices = Preferences.CHOICES[key];
        if (typeof value !== typeof fallback) continue;
        if (choices && !choices.includes(value)) continue;
        values[key] = value;
      }
      if (!Object.hasOwn(stored ?? {}, "start")) {
        const old = Object.hasOwn(stored ?? {}, "open") ? stored.open : null;
        if (Object.hasOwn(Preferences.OLD_OPEN, old)) {
          values.start = Preferences.OLD_OPEN[old];
        }
      }
    } catch (_err) {
      // Storage is unavailable or doesn't hold JSON
      return false;
    }
    this.values = values;
    return true;
  }

  get(key) {
    return this.values[key];
  }

  // If the value can't be stored it still holds until the page is closed
  set(key, value) {
    // What another tab stored since, unless storage holds less than this
    // page does: once a value couldn't be stored, the ones here are the
    // ones to keep
    if (!this.unstored) this.load();
    this.values[key] = value;
    try {
      window.localStorage.setItem(
        Preferences.STORAGE_KEY,
        JSON.stringify(this.values),
      );
      this.unstored = false;
    } catch (_err) {
      this.unstored = true;
    }
  }
}

const preferences = new Preferences();

// The view as it was last left, kept in this browser: where the map was,
// the layers, the dates, and the basemap. It is one JSON object with a
// version number. What is read back is checked piece by piece by the page,
// as it would check anything else it was handed.
const VIEW_STORAGE_KEY = "view";
const VIEW_VERSION = 1;

function loadStoredView() {
  try {
    // What an older version of the page kept: views as page addresses
    window.localStorage.removeItem("views");

    const view = JSON.parse(window.localStorage.getItem(VIEW_STORAGE_KEY));
    const plain = view && typeof view === "object" && !Array.isArray(view);
    return plain && view.v === VIEW_VERSION ? view : null;
  } catch (_err) {
    // Storage is unavailable or doesn't hold JSON
    return null;
  }
}

// If the view can't be stored it still holds until the page is closed
function storeView(view) {
  try {
    window.localStorage.setItem(
      VIEW_STORAGE_KEY,
      JSON.stringify({ v: VIEW_VERSION, ...view }),
    );
  } catch (_err) {}
}

// Whether the server is there, and whether it is the one which gave this
// page. `GET /api/server` answers with a value which changes each time the
// server is started, and the page was given the same one (SERVER_STARTED).
//
//   - No answer: "Can't reach the server", asking again after 2 s, then
//     4 s, up to 30 s, until it answers. Then `onBack` runs.
//   - Another value: the server was started again. What this page was
//     given (masks, settings, the properties) may be old, so it offers to
//     reload. It never reloads by itself: a window may be open, or GPX
//     files on the map. This stays until the page is reloaded.
//
//   - The database changed (the answer's `data` is another number than
//     the last time): activities were added some other way than by this
//     page (eg: `induction import`, a fetch, another tab), so `onChange`
//     runs to draw the map again. No more often than once in 30 s, as an
//     import changes the database many times a second for minutes.
//     `expectChange()`, which this returns, is for a change this page
//     made itself and has already drawn: the next number is taken as is.
//
// It asks when something suggests a look (`suspect`, the browser coming
// back online, the tab being shown again), and once a minute while the tab
// is shown.
function watchServer({ status, onBack, onChange, suspect }) {
  const started = globalThis.SERVER_STARTED;
  // A page which was given nothing to compare (eg: it's a saved file)
  if (typeof started !== "string" || !status) return { expectChange() {}, setNote() {} };
  const text = status.querySelector(".__text");
  const reload = status.querySelector(".__reload");
  reload.addEventListener("click", () => location.reload());

  const QUIET = 60_000;
  let away = false;
  let restarted = false;
  // Something else to say, when there is nothing about the server
  let note = "";
  let wait = 2000;
  let timer = null;
  let asking = false;
  // The database's number as of what the map shows. Undefined until the
  // first answer, which is taken as it is.
  let data;
  let expected = false;
  // A change was expected while a look was out: its answer may be from
  // before the change
  let early = false;
  let drawn = 0;
  const CHANGE_GAP = 30_000;

  const show = () => {
    const words = away
      ? "Can't reach the server. Trying again..."
      : restarted
        ? "The server restarted. This page may be out of date."
        : note;
    // Only a change is written: a screen reader may say it again otherwise
    if (text.textContent !== words) text.textContent = words;
    if (reload.hidden !== (away || !restarted)) reload.hidden = away || !restarted;
    if (status.hidden !== !words) status.hidden = !words;
  };

  const again = (ms) => {
    clearTimeout(timer);
    timer = setTimeout(look, ms);
  };

  async function look() {
    if (asking) return;
    if (document.hidden && !away) return;
    asking = true;
    let answer = null;
    let now;
    try {
      const response = await fetch("/api/server", { cache: "no-store", signal: AbortSignal.timeout(10_000) });
      // Anything but its own answer (eg: a proxy's error page) is not it
      if (response.ok) {
        const body = await response.json();
        answer = body?.started;
        now = body?.data;
      }
    } catch (_err) {}
    asking = false;
    const wasEarly = early;
    early = false;

    if (typeof answer !== "string") {
      away = true;
      show();
      again(wait);
      wait = Math.min(wait * 2, 30_000);
      return;
    }
    const wasAway = away;
    away = false;
    wait = 2000;
    if (answer !== started) restarted = true;
    show();
    // A server started again counts from the start, so its number says
    // nothing against the old one's. `onBack` draws the map again anyway.
    const known = typeof now === "number" && !restarted;
    if (wasAway) {
      if (known) data = now;
      expected = false;
      drawn = Date.now();
      try {
        onBack?.();
      } catch (err) {
        console.error(err);
      }
    } else if (known && now !== data) {
      if (data === undefined || expected) {
        data = now;
        expected = false;
      } else if (Date.now() - drawn >= CHANGE_GAP) {
        data = now;
        drawn = Date.now();
        try {
          onChange?.();
        } catch (err) {
          console.error(err);
        }
      } else {
        // Too soon after the last time: `data` stays, so a later look
        // still finds the change
        again(CHANGE_GAP - (Date.now() - drawn) + 100);
        return;
      }
    } else if (wasEarly) {
      // This answer may be older than the change: look once more for it
      again(300);
      return;
    } else {
      // Nothing came of what was expected: the next change isn't it
      expected = false;
    }
    again(QUIET);
  }

  // Several tiles fail at once: one look is enough
  let soon = null;
  const lookSoon = () => {
    if (soon || away) return;
    soon = setTimeout(() => {
      soon = null;
      look();
    }, 300);
  };

  suspect?.(lookSoon);
  window.addEventListener("online", lookSoon);
  window.addEventListener("offline", lookSoon);
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) lookSoon();
  });
  again(QUIET);
  // The first number, to compare the later ones with
  lookSoon();
  return {
    expectChange() {
      expected = true;
      if (asking) early = true;
      lookSoon();
    },
    setNote(words) {
      note = words;
      show();
    },
  };
}

// A map position from text like `12.5/45.1/-93.2`: zoom, latitude, and
// longitude, then optionally bearing and pitch. This is what a copied link
// carries after `#map=`. Returns null for anything which isn't a place.
function parseMapPosition(text) {
  if (typeof text !== "string") return null;
  const numbers = text.split("/").map(Number);
  if (numbers.length < 3 || numbers.length > 5) return null;
  if (!numbers.every(Number.isFinite)) return null;
  const [zoom, lat, lon, bearing = 0, pitch = 0] = numbers;
  if (zoom < 0 || zoom > 24 || Math.abs(lat) > 90 || Math.abs(lon) > 180) return null;
  if (Math.abs(bearing) > 360 || pitch < 0 || pitch > 85) return null;
  return { zoom, lat, lon, bearing, pitch };
}

function formatMapPosition({ zoom, lat, lon, bearing = 0, pitch = 0 }) {
  const round = (value, digits) => String(+value.toFixed(digits));
  const parts = [round(zoom, 2), round(lat, 5), round(lon, 5)];
  if (bearing || pitch) parts.push(round(bearing, 1), round(pitch, 0));
  return parts.join("/");
}

const livewire = (props) => {
  const live = Object.entries(props).filter(([k, _fn]) => k.startsWith("$"));
  const state = { ...props };
  const watchers = [];

  const derive = () => live.forEach(([key, fn]) => (state[key] = fn(state)));

  // Populate initial live values
  derive();

  return new Proxy(state, {
    set(target, _key, _value) {
      Reflect.set(...arguments);
      derive();

      deferOnce(this, () => watchers.forEach((fn) => fn(target)));
      return true;
    },

    get(target, key, proxy) {
      if (key === "watch") {
        return (...args) => {
          let fn = args[0];

          // Only watch for changes in specific properties
          if (args.length === 2) {
            const [watchedKeys, wrappedFn] = args;

            fn = (obj) => {
              const cur = JSON.stringify(
                Object.entries(obj).filter(([k, _]) => watchedKeys.includes(k)),
              );

              if (cur === wrappedFn.$$cache) return;
              wrappedFn.$$cache = cur;
              wrappedFn(obj);
            };
          }

          // invoke the function once with current state
          deferOnce(fn, () => fn(target));
          watchers.push(fn);

          return proxy;
        };
      }
      return Reflect.get(...arguments);
    },
  });
};

// Text that acts as a button (`role="button"`) takes Enter and Space the
// way a <button> does
document.addEventListener("keydown", (ev) => {
  if (ev.key !== "Enter" && ev.key !== " ") return;
  if (ev.target.getAttribute?.("role") !== "button") return;
  ev.preventDefault();
  ev.target.click();
});

function _createElement(tag, attrs, children) {
  attrs = attrs || {};
  let el = document.createElement(tag);

  for (const [k, v] of Object.entries(attrs)) {
    if (typeof v === "function") {
      el.addEventListener(k, v.bind(this));
    } else if (k === "style" && typeof v === "object") {
      Object.entries(v).forEach(([k, v]) => el.style.setProperty(k, v));
    } else {
      el.setAttribute(k, v);
    }
  }

  const nodes = [children]
    .flat(Infinity)
    .filter((it) => it != null)
    .map((it) =>
      it instanceof Node ? it : document.createTextNode(it.toString()),
    );

  el.append(...nodes);
  return el;
}

// magic curry sauce
const createElement = new Proxy(_createElement, {
  get: (_target, prop, receiver) => (attrs, children) =>
    receiver(prop, attrs, children),
});

// {a: "foo", b: null, c: " "} => "a=foo&c=%20"
function encodeQueryString(obj) {
  return Object.entries(obj)
    .filter(([_k, v]) => v != null && v !== "")
    .map((kv) => kv.map(encodeURIComponent))
    .map(([k, v]) => `${k}=${v}`)
    .join("&");
}

// `onAdded` is called after a batch of files in which at least one new
// activity was added.
// Writing through the web: uploads, and saving layers to the database.
// The server says which way it is set up (`WRITE_ACCESS`): "open" takes
// writes as they come, "passphrase" wants one with each write, and "off"
// takes none. A passphrase which the server took is kept until the tab is
// closed, and nowhere else.
const PASSPHRASE_KEY = "passphrase";

const LOCK_ICON = `<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="3.5" y="7" width="9" height="6.5" rx="1" /><path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2" /></svg>`;
// The same lock with its shackle swung open
const UNLOCK_ICON = `<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="3.5" y="7" width="9" height="6.5" rx="1" /><path d="M5.5 7V4.5a2.5 2.5 0 0 1 4.6-1.35" /></svg>`;

// A header value is bytes. The passphrase goes as UTF-8, which is what
// the server has.
const bearerHeader = (passphrase) =>
  "Bearer " + String.fromCharCode(...new TextEncoder().encode(passphrase));

const writeAccess = {
  listeners: new Set(),
  // If the tab's storage can't be used, for as long as the page is open
  held: null,

  get mode() {
    const mode = globalThis.WRITE_ACCESS;
    return ["passphrase", "open", "off"].includes(mode) ? mode : "off";
  },

  get passphrase() {
    try {
      return window.sessionStorage.getItem(PASSPHRASE_KEY) || this.held;
    } catch (_err) {
      return this.held;
    }
  },

  get unlocked() {
    return this.mode === "passphrase" && !!this.passphrase;
  },

  get canWrite() {
    return this.mode === "open" || this.unlocked;
  },

  // What a write is sent with
  headers() {
    return this.unlocked ? { Authorization: bearerHeader(this.passphrase) } : {};
  },

  keep(passphrase) {
    this.held = passphrase;
    try {
      if (passphrase) window.sessionStorage.setItem(PASSPHRASE_KEY, passphrase);
      else window.sessionStorage.removeItem(PASSPHRASE_KEY);
    } catch (_err) {}
    for (const listener of this.listeners) listener();
  },

  lock() {
    if (this.passphrase) this.keep(null);
  },

  // What to say about a write the server refused. `text` is its answer.
  refusal(res, text = "") {
    const wait = parseInt(res.headers.get("Retry-After"), 10);
    switch (res.status) {
      case 401:
        return "Wrong passphrase.";
      case 429:
        return wait > 0
          ? `Too many wrong passphrases. Try again in ${formatWait(wait)}.`
          : "Too many wrong passphrases. Try again later.";
      case 403:
        return text.trim().slice(0, 300) || "The server doesn't take writes.";
      default:
        return `The server returned an error (${res.status}).`;
    }
  },

  // Ask the server about a passphrase, and keep it if it's the one.
  // Gives null, or what is wrong.
  async unlock(passphrase) {
    let res;
    try {
      res = await fetch("/api/unlock", {
        method: "POST",
        headers: { Authorization: bearerHeader(passphrase) },
      });
    } catch (_err) {
      return "Couldn't reach the server.";
    }
    if (res.status !== 204) return this.refusal(res, await res.text().catch(() => ""));
    this.keep(passphrase);
    return null;
  },
};

function formatWait(seconds) {
  if (seconds < 90) return `${seconds} s`;
  return `${Math.ceil(seconds / 60)} min`;
}

// The window the passphrase is typed into. `onUnlocked` is called once the
// server has taken it, after the window has closed.
function createUnlockModal(onUnlocked = null) {
  const { div, form, label, input, button } = createElement;

  const field = input({
    id: "unlock-passphrase",
    type: "password",
    autocomplete: "current-password",
    spellcheck: "false",
    autocapitalize: "off",
  });
  const status = div({ class: "__warning", role: "status" });
  const unlockButton = button({ type: "submit", class: "__button --primary" }, "Unlock");
  unlockButton.disabled = true;
  field.addEventListener("input", () => {
    unlockButton.disabled = field.value === "";
    status.textContent = "";
  });

  let asking = false;
  const body = form(
    {
      class: "unlock settings",
      submit: async (ev) => {
        ev.preventDefault();
        if (asking || field.value === "") return;
        asking = true;
        unlockButton.disabled = true;
        const problem = await writeAccess.unlock(field.value);
        asking = false;
        if (problem) {
          status.textContent = problem;
          unlockButton.disabled = field.value === "";
          field.select();
          return;
        }
        // Not left in the page
        field.value = "";
        modal.close();
        onUnlocked?.();
      },
    },
    [
      div({ class: "form-row" }, [label({ for: "unlock-passphrase" }, "Passphrase"), field]),
      status,
    ],
  );
  // The button is in the window's footer, outside the form
  unlockButton.setAttribute("form", "unlock-form");
  body.id = "unlock-form";

  const modal = createModal("Unlock", body, [], { primary: unlockButton, closeLabel: "Cancel" });
  modal.classList.add("--narrow");
  field.focus();
  return modal;
}

// Do `action` if this page may write. If a passphrase is what it takes,
// ask for it first.
function withWriteAccess(action) {
  if (writeAccess.canWrite) return action();
  if (writeAccess.mode === "passphrase") createUnlockModal(action);
}

// The layers saved in the database, as the server gives them: a list, null
// if none was ever saved, or undefined if the server couldn't be asked.
//
// Gives `{ layers, version }`, or undefined if the server couldn't be
// asked. `layers` is a list, or null if none was ever saved. `version` is
// the number the server counts saves with, or null from a server which
// doesn't.
async function fetchSavedLayers() {
  try {
    const res = await fetch("/api/layers", { cache: "no-store" });
    if (!res.ok) return undefined;
    return readSavedLayers(await res.json());
  } catch (_err) {
    return undefined;
  }
}

function readSavedLayers(answer) {
  const layers = answer?.layers;
  if (!Array.isArray(layers) && layers !== null) return undefined;
  return { layers, version: Number.isSafeInteger(answer.version) ? answer.version : null };
}

// Replace the shared layers. `version` is the one this list was made from:
// the server stores nothing if it has saved another since. Gives
// `{ layers, version }` as the server stored them, `{ conflict }` with
// what the server has instead, or `{ problem, status }`.
async function putSavedLayers(layers, version) {
  let res;
  try {
    res = await fetch("/api/layers", {
      method: "PUT",
      // Sent even if the page is being left
      keepalive: true,
      headers: { "Content-Type": "application/json", ...writeAccess.headers() },
      body: JSON.stringify(version == null ? { layers } : { layers, version }),
    });
  } catch (_err) {
    return { problem: "Couldn't reach the server.", status: 0 };
  }
  const text = await res.text().catch(() => "");
  if (res.status === 200 || res.status === 409) {
    let answer;
    try {
      answer = readSavedLayers(JSON.parse(text));
    } catch (_err) {}
    if (answer && res.status === 409) return { conflict: answer };
    if (answer?.layers) return answer;
    return { problem: "The server's answer couldn't be read.", status: res.status };
  }
  // The server says what is wrong with a list it won't store
  const problem =
    res.status === 400 || res.status === 413
      ? text.trim().slice(0, 300) || "The server wouldn't store the layers."
      : writeAccess.refusal(res, text);
  return { problem, status: res.status };
}

function createUploadModal(onAdded) {
  const { div, form, input, label, p, code, br } = createElement;

  const resultContainer = div({ class: "__results" });
  const progressBar = div({ class: "__progress" });
  let added = false;

  const uploader = new FileUploader({
    onProgress({ fileName, success, message, progress }) {
      resultContainer.style.display = "block";
      progressBar.style.opacity = 1;
      progressBar.style.width = `${progress}%`;
      const classes = ["__row", success ? "--success" : "--error"];
      if (success && message) classes.push("--note");
      resultContainer.prepend(
        div({ class: classes.join(" ") }, [
          div({ class: "__file", title: fileName }, fileName),
          message,
        ]),
      );
      added ||= success && !message;
    },

    onComplete() {
      progressBar.style.opacity = 0;
      if (added) onAdded?.();
      added = false;
    },
  });

  const dragHandler = (ev) => {
    ev.preventDefault();
    ev.stopPropagation();

    if (["dragenter", "dragover"].includes(ev.type)) {
      uploadForm.classList.add("--highlight");
    } else if (ev.type !== "dragleave" || ev.currentTarget === uploadForm) {
      uploadForm.classList.remove("--highlight");
    }

    if (ev.type === "drop") {
      uploader.enqueueAll(ev.dataTransfer.files);
    }
  };

  const uploadForm = form({ class: "__target" }, [
    input({
      id: "__file-input",
      type: "file",
      multiple: true,
      style: { display: "none" },
      change: (ev) => {
        uploader.enqueueAll(ev.target.files);
        // Without this, choosing the same file again is no change
        ev.target.value = "";
      },
    }),
    label({ for: "__file-input", role: "button", tabindex: 0 }, [
      progressBar,
      p({}, [
        "Drop ",
        code({}, ".gpx"),
        ", ",
        code({}, ".tcx"),
        ", and ",
        code({}, ".fit"),
        " files here, or click to choose them",
        br({}),
        "(any of them can be a ",
        code({}, ".gz"),
        ")",
      ]),
    ]),
  ]);

  // lots of redundant event logic
  ["drop", "submit", "dragenter", "dragover", "dragleave"].forEach((type) =>
    uploadForm.addEventListener(type, dragHandler),
  );

  createModal(
    "Add files",
    div({ class: "drop-area" }, [uploadForm, resultContainer]),
  ).classList.add("--medium");
}

// The window which asks the services for new activities, one service after
// another, and says what came of each. It starts asking as it opens.
//
//   sources   `{ source, name }` of each service the server has keys for
//   onAdded   called each time a service has given new activities
function createFetchModal(sources, onAdded) {
  const { div, p, button } = createElement;
  const fmt = new Intl.NumberFormat();

  const rows = sources.map(({ source, name }) => {
    const status = div({ class: "__status" });
    return { source, status, node: div({ class: "__row" }, [div({ class: "__name" }, name), status]) };
  });
  const say = (row, text, problem = false) => {
    row.status.textContent = text;
    row.node.classList.toggle("--problem", problem);
  };

  const again = button({ type: "button", class: "__button --primary" }, "Fetch again");
  const ask = async (row) => {
    let res;
    try {
      res = await fetch(`/fetch/${encodeURIComponent(row.source)}`, {
        method: "POST",
        headers: { Accept: "application/json", ...writeAccess.headers() },
      });
    } catch (_err) {
      // The server carries on with a fetch whoever asked for it is gone
      say(row, "No answer from the server.", true);
      return true;
    }
    if ([401, 403, 429].includes(res.status)) {
      // The server isn't taking writes from this page, and the other
      // services would get the same answer
      say(row, writeAccess.refusal(res, await res.text().catch(() => "")), true);
      if (res.status === 401) writeAccess.lock();
      return false;
    }
    const answer = await res.json().catch(() => null);
    const added = answer?.added;
    if (!Number.isInteger(added)) {
      say(
        row,
        res.status === 404 ? "Not set up on this server." : "Failed. See the server's log.",
        true,
      );
      return true;
    }
    const failed = Number.isInteger(answer.failed) ? answer.failed : 0;
    const got =
      added === 0 ? "Nothing new." : `${fmt.format(added)} new ${added === 1 ? "activity" : "activities"}.`;
    say(
      row,
      failed > 0
        ? `${got} ${fmt.format(failed)} failed.`
        : got,
      failed > 0,
    );
    if (added > 0) onAdded?.();
    return true;
  };

  // One at a time, as the server takes them. It goes on if the window is
  // closed meanwhile.
  let running = false;
  const run = async () => {
    if (running) return;
    running = true;
    again.disabled = true;
    rows.forEach((row) => say(row, "Waiting"));
    let refused = false;
    for (const row of rows) {
      if (refused) {
        say(row, "Not asked.");
        continue;
      }
      say(row, "Asking...");
      refused = !(await ask(row));
    }
    running = false;
    again.disabled = false;
  };

  const modal = createModal(
    "Fetch new activities",
    div({ class: "fetch-services" }, [
      p(
        {},
        "New activities from the last 30 days. Continues if this window is closed.",
      ),
      div({ class: "__rows", role: "status" }, rows.map((row) => row.node)),
    ]),
    [],
    { primary: again },
  );
  modal.classList.add("--medium");
  again.addEventListener("click", run);
  run();
  return modal;
}

class FileUploader {
  constructor(hooks) {
    this.queue = [];
    // Files in the batch being uploaded, with those added to it on the way
    this.total = 0;
    this.onProgress = hooks.onProgress || (() => {});
    this.onComplete = hooks.onComplete || (() => {});
  }

  enqueueAll(fileList) {
    [...fileList].forEach((f) => this.enqueue(f));
  }

  enqueue(file) {
    this.queue.push(file);
    this.total++;
    deferOnce(this, () => this._consumeQueue());
  }

  async _consumeQueue() {
    let numProcessed = 0;

    while (this.queue.length !== 0) {
      const file = this.queue.shift();
      const { success, message } = await this._uploadFile(file);

      this.onProgress({
        success,
        message,
        progress: (++numProcessed / this.total) * 100,
        fileName: file.name,
      });
    }

    this.total = 0;
    this.onComplete();
  }

  static STATUS_TO_ERROR_MESSAGE = {
    400: "bad HTTP request (bug?)",
    404: "uploads not enabled",
    413: "file is too large (the limit is 15 MiB)",
    415: "unsupported media type",
    422: "failed to read activity data",
  };

  async _uploadFile(file) {
    let res;
    try {
      const formData = new FormData();
      formData.append("file", file);
      res = await fetch("/upload", {
        method: "POST",
        body: formData,
        headers: writeAccess.headers(),
      });
    } catch (err) {
      // NOTE: Can be triggered by backend returning an error before consuming
      // the entire request body (as in the case of invalid file type)
      // https://github.com/hyperium/hyper/issues/2384
      console.error("Network error", err);
      return { success: false, message: err.toString() };
    }

    if (res.status === 200) {
      // The server also answers 200 for a file whose activity it already
      // has, and says so in the body
      const text = await res.text().catch(() => "");
      return {
        success: true,
        message: text.startsWith("duplicate") ? "already imported" : null,
      };
    } else if ([401, 403, 429].includes(res.status)) {
      // The server isn't taking writes from this page. The rest of the
      // files would get the same answer, and each wrong passphrase makes
      // the wait longer.
      this.queue = [];
      const text = await res.text().catch(() => "");
      const message = writeAccess.refusal(res, text);
      if (res.status === 401) writeAccess.lock();
      return { success: false, message };
    }

    return {
      success: false,
      message:
        FileUploader.STATUS_TO_ERROR_MESSAGE[res.status] ||
        "(bug) bad server response",
    };
  }
}

// `actions` are buttons for the footer, shown at the other end from Close.
// `primary` is a button shown past Close, at the very end (eg: Save), and
// `closeLabel` is what Close says when there is one (eg: Cancel).
// `keepOnBackdrop()`, if given, says whether a click outside the window
// should leave it open (eg: there are edits which a stray click would lose).
function createModal(
  header,
  body,
  actions = [],
  { primary = null, closeLabel = "Close", keepOnBackdrop = null } = {},
) {
  const { dialog, div, button } = createElement;

  const closeBtn = button({ type: "button", class: "__button" }, closeLabel);
  const node = dialog({ class: "modal" }, [
    div({ class: "__panel" }, [
      div({ class: "__header" }, header),
      div({ class: "__body" }, body),
      // Laid out from the far end: the first is the last on the row
      div({ class: "__footer" }, [primary, closeBtn, ...actions]),
    ]),
  ]);

  // backdrop click or Escape (native <dialog>) closes; close event cleans up.
  // The second click of a double click on the link that opened the dialog
  // lands on the backdrop, and must not close what the first one opened.
  node.addEventListener("click", (ev) => {
    if (ev.target === node && ev.detail <= 1 && !keepOnBackdrop?.()) node.close();
  });
  node.addEventListener("close", () => node.remove());
  closeBtn.addEventListener("click", () => node.close());

  // Shown as a modal, the browser keeps focus inside the dialog, closes it
  // on Escape, and puts focus back where it was afterwards
  document.body.appendChild(node);
  node.showModal();
  return node;
}

// Ask before something is removed. `detail` is one more sentence, where
// there is a fact to add. Cancel has focus to begin with, and Escape or a
// click beside the window cancels too. `onRemove` is called once Remove is
// chosen, after the window has closed.
function createConfirmModal(name, detail, onRemove) {
  const { p, button } = createElement;
  const remove = button({ type: "button", class: "__button --danger --confirm" }, "Remove");
  const modal = createModal(
    `Remove “${name}”?`,
    detail ? p({ class: "__detail" }, detail) : [],
    [],
    { primary: remove, closeLabel: "Cancel" },
  );
  modal.classList.add("--confirm");
  remove.addEventListener("click", () => {
    modal.close();
    onRemove();
  });
  modal.querySelector(".__footer .__button:not(.--danger)").focus();
  return modal;
}

// The window a GPX file being viewed is changed in: its name and its color.
//
//   file       { name, points, color, ownColor } (see `GpxOverlay.files`)
//   onSave({ name, color })   `color` is null for a file drawn in the
//              color every file without one of its own has
//   onZoom()   move the map to the file
//   onRemove() take it off the map (asked about first)
function createGpxEditor(file, { onSave, onZoom, onRemove }) {
  const { div, p, span, label, input, button } = createElement;
  const draft = { name: file.name, color: file.ownColor ? file.color : null };
  const original = JSON.stringify(draft);
  const dirty = () => JSON.stringify(draft) !== original;

  const saveButton = button({ type: "submit", class: "__button --primary" }, "Save");
  const removeButton = button({ type: "button", class: "__button --danger" }, "Remove layer");
  const warning = div({ class: "__warning", role: "alert" });
  const changed = () => {
    saveButton.disabled = !dirty();
    ownBox.checked = draft.color != null;
    warning.textContent = "";
  };

  const nameInput = input({ id: "gpx-name", maxlength: 200, autocomplete: "off" });
  nameInput.value = draft.name;
  nameInput.addEventListener("input", () => {
    draft.name = nameInput.value.trim();
    changed();
  });

  const colorInput = input({ id: "gpx-color", type: "color", class: "__color" });
  colorInput.value = file.color;
  colorInput.addEventListener("input", () => {
    draft.color = colorInput.value;
    changed();
  });
  // Without a color of its own, a file is drawn to stand out from the
  // basemap, whichever that is
  const ownBox = input({ id: "gpx-own-color", type: "checkbox" });
  ownBox.addEventListener("change", () => {
    draft.color = ownBox.checked ? colorInput.value : null;
    if (!ownBox.checked) colorInput.value = file.ownColor ? colorInput.value : file.color;
    changed();
  });

  const body = createElement.form(
    {
      class: "layer-editor settings",
      id: "gpx-form",
      submit: (ev) => {
        ev.preventDefault();
        if (saveButton.disabled) return;
        if (!draft.name) {
          warning.textContent = "Give the layer a name.";
          return nameInput.focus();
        }
        modal.close();
        onSave({ name: draft.name, color: draft.color });
      },
    },
    [
      p({ class: "__about" }, [
        `A GPX file with ${new Intl.NumberFormat().format(file.points)} points. Shown until the page is reloaded, and not sent to the server. `,
        span({ class: "modal-link", role: "button", tabindex: 0, id: "gpx-zoom", click: () => onZoom() }, "Zoom to it"),
      ]),
      div({ class: "form-row" }, [label({ for: "gpx-name" }, "Name"), nameInput]),
      div({ class: "form-row" }, [
        label({ for: "gpx-color" }, "Color"),
        div({ class: "__color-row" }, [
          colorInput,
          label({ class: "__check" }, [ownBox, span({}, "A color of its own")]),
        ]),
      ]),
      warning,
    ],
  );
  saveButton.setAttribute("form", "gpx-form");
  changed();

  const modal = createModal("Edit layer", body, [removeButton], {
    primary: saveButton,
    closeLabel: "Cancel",
    keepOnBackdrop: () => dirty(),
  });
  nameInput.focus();
  removeButton.addEventListener("click", () =>
    createConfirmModal(file.name, null, () => {
      modal.close();
      onRemove();
    }),
  );
  return modal;
}

// The window a raster basemap of the user's own is written in.
//
//   basemap    { name, url }, or null for a new one
//   validate({ name, url })   a message about what is wrong, or null
//   onSave({ name, url })     false if it couldn't be kept
//   onRemove() for one which is saved (asked about first), else null
function createBasemapEditor(basemap, { validate, onSave, onRemove = null }) {
  const { div, p, label, input, button, code } = createElement;
  const draft = { name: basemap?.name ?? "", url: basemap?.url ?? "" };
  const original = JSON.stringify(draft);
  const dirty = () => JSON.stringify(draft) !== original;

  const saveButton = button({ type: "submit", class: "__button --primary" }, "Save");
  const removeButton = onRemove
    ? button({ type: "button", class: "__button --danger" }, "Remove basemap")
    : null;
  const warning = div({ class: "__warning", role: "alert" });
  const changed = () => {
    saveButton.disabled = !dirty();
    warning.textContent = "";
  };

  const nameInput = input({ id: "basemap-name", maxlength: 60, autocomplete: "off" });
  nameInput.value = draft.name;
  const urlInput = input({
    id: "basemap-url",
    autocomplete: "off",
    spellcheck: "false",
    placeholder: "https://tile.example.com/{z}/{x}/{y}.png",
  });
  urlInput.value = draft.url;
  for (const [node, key] of [[nameInput, "name"], [urlInput, "url"]]) {
    node.addEventListener("input", () => {
      draft[key] = node.value.trim();
      changed();
    });
  }

  const body = createElement.form(
    {
      class: "layer-editor settings",
      id: "basemap-form",
      submit: (ev) => {
        ev.preventDefault();
        if (saveButton.disabled) return;
        const problem = validate(draft);
        if (problem) {
          warning.textContent = problem;
          return (draft.name ? urlInput : nameInput).focus();
        }
        if (onSave({ ...draft }) === false) {
          warning.textContent = "Couldn't save. This browser's storage is full or turned off.";
          return;
        }
        modal.close();
      },
    },
    [
      div({ class: "form-row" }, [label({ for: "basemap-name" }, "Name"), nameInput]),
      div({ class: "form-row --top" }, [
        label({ for: "basemap-url" }, "URL"),
        urlInput,
        p({ class: "__hint" }, [
          "Raster tiles, eg: ",
          code({}, "https://tile.example.com/{z}/{x}/{y}.png"),
          ". ",
          code({}, "{z}"), ", ", code({}, "{x}"), ", and ", code({}, "{y}"),
          " are needed. ",
          code({}, "{r}"), " becomes ", code({}, "@2x"), " and ",
          code({}, "{ext}"), " becomes ", code({}, "png"), ".",
        ]),
      ]),
      warning,
    ],
  );
  saveButton.setAttribute("form", "basemap-form");
  changed();

  const modal = createModal(basemap ? "Edit basemap" : "Add basemap", body, removeButton ? [removeButton] : [], {
    primary: saveButton,
    closeLabel: "Cancel",
    keepOnBackdrop: () => dirty(),
  });
  removeButton?.addEventListener("click", () =>
    createConfirmModal(basemap.name, null, () => {
      modal.close();
      onRemove();
    }),
  );
  return modal;
}

// Picks an area of the map and makes an image of the heatmap there.
// `shownQueries()` gives the tile query string of each layer which is
// shown, from the bottom one up. `cancel` is set while an area is being
// picked, and `onPicking(picking)` is told when that starts and ends.
class ImageExport {
  constructor(shownQueries, onPicking) {
    this.shownQueries = shownQueries;
    this.onPicking = onPicking;
    this.cancel = null;
  }

  start(map) {
    const canvas = map.getCanvas();
    const container = map.getCanvasContainer();
    const original = {
      cursor: canvas.style.cursor,
      touchAction: canvas.style.touchAction,
    };

    map.dragPan.disable();
    map.touchZoomRotate.disable();
    canvas.style.cursor = "crosshair";
    canvas.style.touchAction = "none";

    const { div, span, button } = createElement;
    const hint = div({ class: "select-hint", role: "status" }, [
      span({}, "Drag on the map to select an area"),
      button(
        {
          type: "button",
          title: "Make the image from the current view",
          click: () => {
            cleanup();
            this.renderVisible(map);
          },
        },
        "Use visible area",
      ),
      button({ type: "button", click: () => cleanup() }, "Cancel"),
    ]);
    map.getContainer().appendChild(hint);

    const keydown = (ev) => {
      if (ev.key === "Escape") cleanup();
    };
    document.addEventListener("keydown", keydown);

    const toPoint = (ev) => {
      const rect = container.getBoundingClientRect();
      return new maplibregl.Point(
        ev.clientX - rect.left,
        ev.clientY - rect.top,
      );
    };

    const geojson = {
      type: "FeatureCollection",
      features: [
        { type: "Feature", geometry: { type: "Polygon", coordinates: [] } },
      ],
    };

    let start = null;

    const down = (ev) => {
      if (start || (ev.pointerType === "mouse" && ev.button !== 0)) return;
      ev.preventDefault();
      ev.stopPropagation();
      container.setPointerCapture(ev.pointerId);

      const point = toPoint(ev);
      start = { pointerId: ev.pointerId, point, lngLat: map.unproject(point) };
      hint.hidden = true;

      map.addSource("bbox", { type: "geojson", data: geojson }).addLayer({
        id: "bbox",
        source: "bbox",
        type: "fill",
        paint: {
          "fill-outline-color": "white",
          "fill-color": "#00000099",
        },
      });
    };

    const move = (ev) => {
      if (!start || ev.pointerId !== start.pointerId) return;
      ev.preventDefault();
      const bounds = new maplibregl.LngLatBounds(
        start.lngLat,
        map.unproject(toPoint(ev)),
      );
      geojson.features[0].geometry.coordinates = [
        [
          bounds.getNorthEast().toArray(),
          bounds.getNorthWest().toArray(),
          bounds.getSouthWest().toArray(),
          bounds.getSouthEast().toArray(),
          bounds.getNorthEast().toArray(),
        ],
      ];
      map.getSource("bbox")?.setData(geojson);
    };

    const removeBox = () => {
      if (map.getLayer("bbox")) map.removeLayer("bbox");
      if (map.getSource("bbox")) map.removeSource("bbox");
      geojson.features[0].geometry.coordinates = [];
    };

    const cleanup = () => {
      removeBox();
      hint.remove();
      document.removeEventListener("keydown", keydown);
      this.cancel = null;
      this.onPicking(false);
      container.removeEventListener("pointerdown", down, true);
      container.removeEventListener("pointermove", move, true);
      container.removeEventListener("pointerup", up, true);
      container.removeEventListener("pointercancel", cleanup, true);
      map.dragPan.enable();
      map.touchZoomRotate.enable();
      canvas.style.cursor = original.cursor;
      canvas.style.touchAction = original.touchAction;
    };

    const up = (ev) => {
      if (!start || ev.pointerId !== start.pointerId) return;
      ev.preventDefault();
      const endPoint = toPoint(ev);
      const end = map.unproject(endPoint);
      const dx = Math.abs(endPoint.x - start.point.x);
      const dy = Math.abs(endPoint.y - start.point.y);

      if (dx < 5 || dy < 5) {
        removeBox();
        start = null;
        hint.hidden = false;
        return;
      }

      cleanup();

      this.render(
        Math.min(start.lngLat.lng, end.lng),
        Math.min(start.lngLat.lat, end.lat),
        Math.max(start.lngLat.lng, end.lng),
        Math.max(start.lngLat.lat, end.lat),
      );
    };

    container.addEventListener("pointerdown", down, true);
    container.addEventListener("pointermove", move, true);
    container.addEventListener("pointerup", up, true);
    container.addEventListener("pointercancel", cleanup, true);
    this.cancel = cleanup;
    this.onPicking(true);
    hint.querySelector("button").focus();
  }

  // Everything on the screen. Turned or tilted, it's the box around that.
  renderVisible(map) {
    const bounds = map.getBounds();
    const [west, east] = [bounds.getWest(), bounds.getEast()];
    // Zoomed out, the map can show the world more than once
    const whole = east - west >= 360;
    this.render(
      whole ? -180 : west,
      Math.max(bounds.getSouth(), -85.05),
      whole ? 180 : east,
      Math.min(bounds.getNorth(), 85.05),
    );
  }

  render(west, south, east, north) {
    // The map repeats sideways, and the box may be on one of the copies
    const copy = Math.floor((west + 180) / 360) * 360;
    west -= copy;
    east -= copy;
    if (east > 180) {
      window.alert(
        "An image can't cross the 180° meridian. Select an area on one side of it.",
      );
      return;
    }
    const bbox = [west, south, east, north].join(",");

    // From the area and not the drag, whose sides are other ones when the
    // map is turned or tilted
    const nw = maplibregl.MercatorCoordinate.fromLngLat([west, north]);
    const se = maplibregl.MercatorCoordinate.fromLngLat([east, south]);
    const aspectRatio = (se.y - nw.y) / (se.x - nw.x);

    // Ensure the largest side doesn't exceed limits
    const [width, height] =
      aspectRatio <= 1
        ? [2000, Math.max(1, Math.round(aspectRatio * 2000))]
        : [Math.max(1, Math.round(2000 / aspectRatio)), 2000];

    const qs = encodeQueryString({ bounds: bbox, width, height });
    const urls = this.shownQueries().map((query) => `/render?${qs}&${query}`);
    if (urls.length > 0) this.save(urls, width, height);
  }

  // The server renders one layer to an image. Each is rendered, and they are
  // laid over one another here, in order, and saved as one file.
  async save(urls, width, height) {
    const canvas = createElement.canvas({ width, height });
    const context = canvas.getContext("2d");
    try {
      const images = await Promise.all(
        urls.map(async (url) => {
          const res = await fetch(url);
          // A layer with nothing in the area
          if (res.status === 204) return null;
          if (!res.ok) throw { refused: (await res.text().catch(() => "")).trim() };
          return createImageBitmap(await res.blob());
        }),
      );
      for (const image of images) {
        if (image) context.drawImage(image, 0, 0, width, height);
      }

      const blob = await new Promise((resolve) => canvas.toBlob(resolve, "image/png"));
      const link = createElement.a({
        href: URL.createObjectURL(blob),
        download: "induction.png",
      });
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 60_000);
    } catch (err) {
      console.error("Image export failed", err);
      // The server answered, and said no (eg: a layer's filter it can't
      // read), or it couldn't be reached at all
      window.alert(
        err?.refused != null
          ? `The image couldn't be made. The server refused one of the layers: ${err.refused.slice(0, 300) || "no reason given"}`
          : "The image couldn't be made. Check that the server is running, then try again.",
      );
    }
  }
}

// The panel's button for a link to this part of the map, or an image of it:
// `element`. With `imageExport` null it only copies the link, so it does
// that with no menu in between.
class ShareButton {
  constructor(map, { copyLink, imageExport }) {
    this.copyLink = copyLink;

    const { div, button } = createElement;
    const words = imageExport ? "Share" : "Copy link";

    this.button = button({ type: "button", class: "icon-button", title: words, "aria-label": words });
    this.button.innerHTML = SHARE_ICON;
    this.said = div({ class: "__said", role: "status" });

    const item = (id, label, title, act) =>
      button(
        { type: "button", id, title, role: "menuitem", tabindex: -1, click: act },
        label,
      );
    this.menu = div({ class: "__menu", role: "menu", "aria-label": words, hidden: true }, [
      item(
        "copy-view-link",
        "Copy link",
        "Copy a link to this view",
        () => this.copy(),
      ),
      item(
        "export-image",
        "Export heatmap image",
        "Save the heatmap as an image, from a selected area or the current view",
        () => {
          this.close();
          imageExport.start(map);
        },
      ),
    ]);
    if (imageExport) {
      this.button.setAttribute("aria-haspopup", "menu");
      this.button.setAttribute("aria-expanded", "false");
    }

    this.button.addEventListener("click", () => {
      if (!imageExport) return this.copy();
      this.menu.hidden ? this.open() : this.close();
    });

    this.element = div(
      {
        class: "share",
        keydown: (ev) => this.keydown(ev),
        focusout: (ev) => {
          if (ev.relatedTarget && !this.element.contains(ev.relatedTarget)) this.close();
        },
      },
      [this.button, imageExport ? this.menu : null, this.said].filter(Boolean),
    );
    this.outside = (ev) => {
      if (!this.element.contains(ev.target)) this.close();
    };
  }

  open() {
    this.said.textContent = "";
    this.menu.hidden = false;
    this.button.setAttribute("aria-expanded", "true");
    this.menu.firstElementChild.focus();
    document.addEventListener("pointerdown", this.outside, true);
  }

  close({ focus = false } = {}) {
    if (this.menu.hidden) return;
    this.menu.hidden = true;
    this.button.setAttribute("aria-expanded", "false");
    document.removeEventListener("pointerdown", this.outside, true);
    if (focus) this.button.focus();
  }

  keydown(ev) {
    if (this.menu.hidden) return;
    if (ev.key === "Escape") {
      ev.preventDefault();
      ev.stopPropagation();
      return this.close({ focus: true });
    }
    const items = [...this.menu.children];
    const at = items.indexOf(document.activeElement);
    const to = {
      ArrowDown: (at + 1) % items.length,
      ArrowUp: (at <= 0 ? items.length : at) - 1,
      Home: 0,
      End: items.length - 1,
    }[ev.key];
    if (to === undefined) return;
    ev.preventDefault();
    items[to].focus();
  }

  async copy() {
    this.close({ focus: true });
    if (!(await this.copyLink())) return;
    this.said.textContent = "Link copied";
    // From the last click, if there were several
    clearTimeout(this.timer);
    this.timer = setTimeout(() => (this.said.textContent = ""), 1500);
  }
}

const EMPTY_COLLECTION = { type: "FeatureCollection", features: [] };

const DATE_FORMAT = new Intl.DateTimeFormat(undefined, { dateStyle: "medium" });
const NUMBER_FORMAT = new Intl.NumberFormat(undefined, {
  maximumFractionDigits: 1,
});

// The server's numbers are in km and meters
function activityStats(props) {
  const num = (v, unit) => `${NUMBER_FORMAT.format(v)} ${unit}`;
  const imperial = preferences.get("units") === "imperial";
  return [
    [
      "Distance",
      props.total_distance,
      (v) => (imperial ? num(v / 1.609344, "mi") : num(v, "km")),
    ],
    [
      "Elevation gain",
      props.elevation_gain,
      (v) => `+${imperial ? num(Math.round(v / 0.3048), "ft") : num(Math.round(v), "m")}`,
    ],
  ]
    .filter(([_label, value]) => value != null)
    .map(([label, value, fmt]) => [label, fmt(value)]);
}

// How far from the pointer, in pixels, a click on the map finds activities
const CLICK_REACH = 8;

// Makes the pointer a pointing finger where a click would find activities:
// within CLICK_REACH of something drawn on the heatmap. The heatmap is
// images, so this looks at their pixels. `tileUrls()` gives the tile address
// of each heatmap layer which is shown, with {z}, {x}, {y}, and {ratio} in
// it. Nothing is changed while `busy()`.
class HeatmapPointer {
  static MAX_TILES = 32;

  constructor(map, { tileUrls, busy }) {
    this.map = map;
    this.tileUrls = tileUrls;
    this.busy = busy;
    // By address, the one used last at the end: what is drawn on a tile,
    // null if that's nothing, or undefined while it's on its way
    this.tiles = new Map();
    this.point = null;

    const leave = () => {
      this.point = null;
      this.update();
    };
    map.on("mousemove", (ev) => {
      if (ev.originalEvent.buttons) return leave();
      this.point = ev.point;
      this.update();
    });
    map.on("mouseout", leave);
    // The map has its own pointer for while it's dragged
    for (const start of ["dragstart", "rotatestart", "pitchstart"]) map.on(start, leave);
    map.on("mouseup", (ev) => {
      this.point = ev.point;
      this.update();
    });
    // The map moved, or other layers are shown, under a still pointer
    map.on("idle", () => this.update());
  }

  update() {
    if (this.busy()) return;
    this.map.getCanvas().style.cursor =
      this.point && this.isOnHeatmap(this.point) ? "pointer" : "";
  }

  isOnHeatmap(point) {
    const { MercatorCoordinate } = maplibregl;
    const at = MercatorCoordinate.fromLngLat(this.map.unproject(point));
    const side = MercatorCoordinate.fromLngLat(
      this.map.unproject([point.x + CLICK_REACH, point.y]),
    );

    // The same tiles the map shows. From here on, in widths of a tile.
    const zoom = Math.min(Math.max(Math.round(this.map.getZoom()), 0), globalThis.MAX_ZOOM);
    const across = 2 ** zoom;
    const [x, y] = [at.x * across, at.y * across];
    const reach = Math.hypot(side.x - at.x, side.y - at.y) * across;

    let found = false;
    for (const template of this.tileUrls()) {
      for (let ty = Math.floor(y - reach); ty <= Math.floor(y + reach); ty++) {
        if (ty < 0 || ty >= across) continue;
        for (let tx = Math.floor(x - reach); tx <= Math.floor(x + reach); tx++) {
          const url = template
            .replace("{z}", zoom)
            .replace("{x}", ((tx % across) + across) % across)
            .replace("{y}", ty)
            .replace("{ratio}", window.devicePixelRatio > 1 ? "@2x" : "");
          const tile = this.tile(url);
          // Every tile is asked for, even once one has answered
          if (tile && !found) found = isDrawnNear(tile, x - tx, y - ty, reach);
        }
      }
    }
    return found;
  }

  tile(url) {
    const known = this.tiles.has(url);
    const tile = this.tiles.get(url);
    this.tiles.delete(url);
    this.tiles.set(url, tile);
    if (!known) {
      this.load(url);
      if (this.tiles.size > HeatmapPointer.MAX_TILES) {
        this.tiles.delete(this.tiles.keys().next().value);
      }
    }
    return tile;
  }

  async load(url) {
    let tile = null;
    try {
      // The map has just fetched it, so this takes the browser's copy
      const res = await fetch(url, { cache: "force-cache" });
      if (res.status === 200) {
        const image = await createImageBitmap(await res.blob());
        const { width, height } = image;
        const canvas = createElement.canvas({ width, height });
        const context = canvas.getContext("2d", { willReadFrequently: true });
        context.drawImage(image, 0, 0);
        image.close();
        const { data } = context.getImageData(0, 0, width, height);
        const alpha = new Uint8Array(width * height);
        for (let i = 0; i < alpha.length; i++) alpha[i] = data[i * 4 + 3];
        tile = { width, height, alpha };
      }
    } catch (_err) {
      // Without it, the pointer stays as it is elsewhere
    }
    // Dropped since, for tiles used after it
    if (!this.tiles.has(url)) return;
    this.tiles.set(url, tile);
    this.update();
  }
}

// Whether a tile has something drawn within `reach` of a place on it. All
// of them are in widths of a tile, from its top left corner.
function isDrawnNear({ width, height, alpha }, x, y, reach) {
  const [cx, cy, r] = [x * width, y * height, reach * width];
  const [top, bottom] = [Math.max(0, Math.floor(cy - r)), Math.min(height - 1, Math.floor(cy + r))];
  const [left, right] = [Math.max(0, Math.floor(cx - r)), Math.min(width - 1, Math.floor(cx + r))];
  for (let py = top; py <= bottom; py++) {
    for (let px = left; px <= right; px++) {
      // Fainter than this can't be seen, and may be noise a browser adds
      // against fingerprinting
      if (alpha[py * width + px] < 8) continue;
      if (Math.hypot(px + 0.5 - cx, py + 0.5 - cy) <= r) return true;
    }
  }
  return false;
}

class ActivityInspector {
  // From the bottom up: every activity found, then the one picked out of
  // them, each over an outline
  static LAYERS = [
    "selection-outline",
    "selection",
    "selection-highlight-outline",
    "selection-highlight",
  ];

  // How many activities are listed, and how many more each time. The server
  // gives no more than this many tracks at once (MAX_FEATURES in inspect.rs).
  static PAGE = 25;

  // `outlineColor()` gives a color which stands out from the basemap.
  // `fit(box)` moves the map to hold `{ west, south, east, north }`.
  // `onChoose(chosen)` is told whether an activity in the list is chosen.
  // `onDone()` is called once a click has been looked up.
  constructor(map, options, { outlineColor, fit, onChoose, onDone }) {
    this.map = map;
    this.options = options;
    this.outlineColor = outlineColor;
    this.fit = fit;
    this.onChoose = onChoose;
    this.onDone = onDone;
    this.busy = false;
    this.data = EMPTY_COLLECTION;
    this.popup = null;
    // What the last click found. See `inspect`.
    this.found = [];
    this.loaded = new Map();
    this.lookups = [];
    this.type = undefined;
    this.limit = ActivityInspector.PAGE;
    this.turn = 0;
    this.hovered = null;
    this.selected = null;
    this.rows = new Map();
    this.request = null;

    map.on("click", (ev) => this.inspect(ev.lngLat, ev.point));
    options.watch(["$layers"], () => this.clear());
  }

  // `before` is the map layer to stay under, if there is one
  addLayers(before) {
    for (const id of ActivityInspector.LAYERS) {
      if (this.map.getLayer(id)) {
        this.map.removeLayer(id);
      }
    }

    if (this.map.getSource("selection")) {
      this.map.removeSource("selection");
    }

    this.map.addSource("selection", { type: "geojson", data: this.data });
    for (const id of ActivityInspector.LAYERS) {
      this.map.addLayer(
        {
          id,
          type: "line",
          source: "selection",
          layout: { "line-cap": "round", "line-join": "round" },
          paint: {
            "line-color": "#6b8fff",
            "line-width": id.endsWith("-outline") ? 5 : 3,
          },
        },
        before,
      );
    }

    this.updateHighlight();
  }

  setData(data, selected = null) {
    this.data = data;
    this.hovered = null;
    this.selected = selected;
    this.rows.clear();
    this.map.getSource("selection")?.setData(data);
    this.updateHighlight();
  }

  setHovered(id) {
    this.hovered = id;
    this.updateHighlight();
  }

  setSelected(id) {
    this.selected = id;
    this.updateHighlight();
  }

  updateHighlight() {
    const activeId = this.hovered ?? this.selected;
    // Not for the one the pointer is over: the whole map would flash as it
    // moves down the list
    this.onChoose(this.selected != null);

    if (this.map.getLayer("selection-highlight")) {
      for (const id of ["selection-highlight-outline", "selection-highlight"]) {
        this.map.setFilter(id, ["==", ["id"], activeId ?? -1]);
      }
      for (const id of ["selection-outline", "selection-highlight-outline"]) {
        this.map.setPaintProperty(id, "line-color", this.outlineColor());
      }
      // The others step back, so only the one picked out keeps an outline
      this.map.setPaintProperty(
        "selection-outline",
        "line-opacity",
        activeId == null ? 1 : 0,
      );
      this.map.setPaintProperty(
        "selection",
        "line-color",
        activeId == null ? "#6b8fff" : "#5f636b",
      );
      this.map.setPaintProperty(
        "selection",
        "line-width",
        activeId == null ? 3 : 1.5,
      );
    }

    this.rows.forEach((row, rowId) => {
      row.classList.toggle("--active", rowId === activeId);
      // The one which was chosen stays marked while the pointer is on
      // another
      row.classList.toggle("--selected", rowId === this.selected);
      row.setAttribute("aria-pressed", String(rowId === this.selected));
    });
  }

  clear() {
    this.request?.abort();
    this.popup?.remove();
  }

  async inspect(lngLat, point) {
    this.clear();
    const request = new AbortController();
    this.request = request;

    const canvasStyle = this.map.getCanvas().style;
    canvasStyle.cursor = "progress";
    this.busy = true;

    this.place = encodeQueryString({
      lon: lngLat.lng,
      lat: lngLat.lat,

      // Add pixel buffer to click point so we can convert to meters
      // consistently
      radius: lngLat.distanceTo(this.map.unproject([point.x + CLICK_REACH, point.y])),
      zoom: Math.ceil(this.map.getZoom()),
    });

    // One lookup per layer that is shown, topmost first. Layers with the
    // same filter share a lookup, and a layer with no filter holds what
    // every other layer does, so it is the only lookup needed.
    const shown = this.options.$layers.filter((layer) => layer.shown);
    const everything = shown.find((layer) => !layer.filter);
    const queries = new Set(
      (everything ? [everything] : shown).map((layer) => layer.lookup),
    );

    // Each activity found, as `{ id, activity_type, start_time }`, and the
    // tracks of those which have been listed. An activity can be in more
    // than one layer.
    const found = new Map();
    const loaded = new Map();
    const lookups = [];
    try {
      const results = await Promise.all(
        [...queries].map((query) => this.lookUp(query, request.signal)),
      );
      for (const [i, query] of [...queries].entries()) {
        lookups.push({ query, ids: new Set(results[i].found.map(({ id }) => id)) });
        for (const activity of results[i].found) found.set(activity.id, activity);
        for (const feature of results[i].features) loaded.set(feature.id, feature);
      }
      // One with too little track left to draw (eg: by a mask) isn't listed,
      // so it isn't counted either
      for (const { found: all } of results) {
        for (const { id } of all.slice(0, ActivityInspector.PAGE)) {
          if (!loaded.has(id)) found.delete(id);
        }
      }
    } catch (err) {
      if (request.signal.aborted) {
        return;
      }

      console.error("Activity lookup failed", err);
    } finally {
      if (this.request === request) {
        canvasStyle.cursor = "";
        this.busy = false;
        this.onDone();
      }
    }

    // Newest first, as each layer's are. Those with no date come last.
    const time = ({ start_time }) => Date.parse(start_time ?? "") || -Infinity;
    this.found = [...found.values()].sort((a, b) => {
      const [ta, tb] = [time(a), time(b)];
      return ta === tb ? b.id - a.id : tb > ta ? 1 : -1;
    });
    this.loaded = loaded;
    this.lookups = lookups;
    this.type = undefined;
    this.limit = ActivityInspector.PAGE;
    if (this.found.length === 0) return;

    const content = this.renderFound();
    this.fillList();
    this.popup = new maplibregl.Popup({
      className: "activity-popup",
      closeButton: false,
      // It would be the first activity, which would then be highlighted
      focusAfterOpen: false,
      maxWidth: "none",
    })
      .setLngLat(lngLat)
      .setDOMContent(content)
      .addTo(this.map)
      .on("close", () => {
        request.abort();
        this.popup = null;
        this.setData(EMPTY_COLLECTION);
      });
  }

  // What one layer has at the place which was clicked, or with `ids`, the
  // tracks of those activities
  async lookUp(query, signal, ids = null) {
    const qs = encodeQueryString({ ids: ids?.join(",") });
    const res = await fetch(
      `/api/activities/inspect?${[this.place, query, qs].filter(Boolean).join("&")}`,
      { signal },
    );

    // A layer whose filter the server refuses has nothing to list
    if (res.status === 400) return { found: [], features: [] };

    if (!res.ok) {
      throw new Error(await res.text());
    }

    return res.json();
  }

  // The activities of one type, or with undefined, of every type. null is
  // for those which have none.
  ofType(type) {
    return type === undefined
      ? this.found
      : this.found.filter((activity) => (activity.activity_type || null) === type);
  }

  // List the first `limit` activities of a type, once their tracks are here.
  // Returns whether they are listed.
  async show(type, limit) {
    const { signal } = this.request;
    const turn = ++this.turn;
    const { more, status } = this.nodes;
    status.textContent = "";
    more.disabled = true;
    more.textContent = "Loading...";

    const missing = new Set(
      this.ofType(type)
        .slice(0, limit)
        .map(({ id }) => id)
        .filter((id) => !this.loaded.has(id)),
    );
    try {
      const asked = new Set();
      await Promise.all(
        this.lookups.map(async ({ query, ids }) => {
          const wanted = [...missing].filter((id) => ids.has(id) && !asked.has(id));
          if (wanted.length === 0) return;
          for (const id of wanted) asked.add(id);
          const { features } = await this.lookUp(query, signal, wanted);
          if (signal.aborted) return;
          for (const feature of features) this.loaded.set(feature.id, feature);
        }),
      );
    } catch (err) {
      if (signal.aborted || turn !== this.turn) return false;
      console.error("Activity lookup failed", err);
      status.textContent = "The activities couldn't be loaded.";
      this.updateMore();
      return false;
    }
    // The popup was closed, or something else was picked since
    if (signal.aborted || turn !== this.turn) return false;

    // As in `inspect`
    this.found = this.found.filter(({ id }) => !missing.has(id) || this.loaded.has(id));
    this.type = type;
    this.limit = limit;
    this.fillList();
    return true;
  }

  // The units were changed, with the list perhaps open
  refreshList() {
    if (this.popup) this.fillList();
  }

  // The popup's content. `fillList` puts the activities in it.
  renderFound() {
    const { div, button } = createElement;
    const count = (n) => new Intl.NumberFormat().format(n);
    const total = this.found.length;

    const list = div({ class: "__list" });
    const status = div({ class: "__status", role: "status" });
    const more = button({
      type: "button",
      class: "__more",
      click: async (ev) => {
        const listed = this.rows.size;
        const shown = await this.show(this.type, this.limit + ActivityInspector.PAGE);
        // The button moved down, or is gone. From the keyboard, go on with
        // the first of the new ones.
        if (shown && ev.detail === 0) [...this.rows.values()][listed]?.focus();
      },
    });

    // Types to choose between, the most common first, when the list is long
    const types = new Map();
    for (const { activity_type: type } of this.found) {
      types.set(type || null, (types.get(type || null) ?? 0) + 1);
    }
    const choices = [];
    if (total > ActivityInspector.PAGE && types.size > 1) {
      const byCount = [...types].sort(([, a], [, b]) => b - a);
      for (const [type, n] of [[undefined, null], ...byCount]) {
        const name = type === undefined ? "All" : type === null ? "No type" : valueWords(type);
        choices.push([
          type,
          button(
            {
              type: "button",
              class: "__choice",
              title: type ? `activity_type: ${type}` : name,
              click: () => this.show(type, ActivityInspector.PAGE),
            },
            n === null ? name : `${name} ${count(n)}`,
          ),
        ]);
      }
    }

    this.nodes = { list, more, status, choices };
    return div({ class: "__found" }, [
      total > 1
        ? div({ class: "__count" }, `${count(total)} activities`)
        : null,
      choices.length > 0
        ? div(
            { class: "__choices", role: "group", "aria-label": "Activity type" },
            choices.map(([, choice]) => choice),
          )
        : null,
      list,
      status,
    ]);
  }

  fillList() {
    const { list, more, choices } = this.nodes;
    const features = this.ofType(this.type)
      .slice(0, this.limit)
      .map(({ id }) => this.loaded.get(id))
      .filter(Boolean);
    const selected = this.loaded.get(this.selected);
    const kept = features.includes(selected) ? this.selected : null;
    // Further down the same list, or at the top of another
    const listed = [...this.rows.keys()];
    const same = listed.every((id, i) => features[i]?.id === id);
    const scrolled = same ? list.scrollTop : 0;

    this.setData({ type: "FeatureCollection", features }, kept);
    list.replaceChildren(...this.renderRows(features), more);
    list.scrollTop = scrolled;
    this.updateMore();
    for (const [type, choice] of choices) {
      choice.setAttribute("aria-pressed", String(type === this.type));
    }
    this.updateHighlight();
    // It may have grown past the edge of the map
    this.popup?.setLngLat(this.popup.getLngLat());
  }

  updateMore() {
    const { more } = this.nodes;
    const left = this.ofType(this.type).length - this.limit;
    more.hidden = left <= 0;
    more.disabled = false;
    more.textContent = `Show ${Math.min(left, ActivityInspector.PAGE)} more`;
  }

  renderRows(features) {
    const { div, span } = createElement;

    return features.map((feature) => {
      const { title, start_time, activity_type: type } = feature.properties;
      const name = title || "Untitled activity";
      const stats = activityStats(feature.properties);
      const choose = () => {
        if (this.selected === feature.id) {
          this.setSelected(null);
        } else {
          this.setSelected(feature.id);
          this.zoomTo(feature);
        }
      };

      const row = div(
        {
          class: "__row",
          role: "button",
          tabindex: 0,
          mouseenter: () => this.setHovered(feature.id),
          mouseleave: () => this.setHovered(null),
          focus: () => this.setHovered(feature.id),
          blur: () => this.setHovered(null),
          click: choose,
          keydown: (ev) => {
            if (ev.key !== "Enter" && ev.key !== " ") return;
            ev.preventDefault();
            choose();
          },
        },
        [
          div({ class: "__summary" }, [
            div({ class: "__title", title: name }, name),
            div(
              { class: "__date" },
              start_time && !Number.isNaN(Date.parse(start_time))
                ? DATE_FORMAT.format(new Date(start_time))
                : null,
            ),
          ]),
          type || stats.length > 0
            ? div({ class: "__stats" }, [
                // With its name as a filter has it
                type
                  ? span({ class: "__type", title: `activity_type: ${type}` }, valueWords(type))
                  : null,
                ...stats.map(([label, value]) => span({ title: label }, value)),
              ])
            : null,
        ],
      );

      this.rows.set(feature.id, row);
      return row;
    });
  }

  zoomTo(feature) {
    const bounds = new maplibregl.LngLatBounds();
    feature.geometry.coordinates.flat().forEach((pt) => bounds.extend(pt));

    if (!bounds.isEmpty()) {
      this.fit({
        west: bounds.getWest(),
        south: bounds.getSouth(),
        east: bounds.getEast(),
        north: bounds.getNorth(),
      });
    }
  }
}

// What the GPX overlay has to say (eg: about files it couldn't show), as a
// map control
class GpxList {
  constructor(overlay) {
    this.overlay = overlay;
  }

  onAdd(_map) {
    return createElement.div(
      {
        class: "maplibregl-ctrl",
        contextmenu: (ev) => ev.preventDefault(),
      },
      this.overlay.element,
    );
  }

  onRemove() {}
}

// Each property there is, with what it holds and how many activities have it
function createPropertyModal(props) {
  const { div, span } = createElement;

  // Until the server says what the values are, say what kind
  let summary = null;
  const hintFor = (key, types) => {
    if (!summary) return types.join(", ");
    return propertyValuesHint(Object.hasOwn(summary, key) ? summary[key] : null, key);
  };

  const fmt = new Intl.NumberFormat();

  // null = alphabetical by key; "desc" / "asc" = by count
  let order = null;

  const body = div({ class: "__body" });
  const arrow = span({ class: "__sort-arrow" });
  const countHeader = div({ class: "__sort", role: "button", tabindex: 0 }, [
    "Activities",
    arrow,
  ]);

  // Drawn, not typed: the page's fonts have no arrows, so a typed one comes
  // from whatever font the system has
  const arrowIcon = `<svg viewBox="0 0 10 10" width="10" height="10" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M5 1.5v7M2 5.5l3 3 3-3" /></svg>`;

  countHeader.addEventListener("click", () => {
    order = order === null ? "desc" : order === "desc" ? "asc" : null;
    arrow.innerHTML = order === null ? "" : arrowIcon;
    arrow.classList.toggle("--asc", order === "asc");
    order === null
      ? countHeader.removeAttribute("aria-label")
      : countHeader.setAttribute(
          "aria-label",
          `Activities, ${order === "desc" ? "most" : "fewest"} first`,
        );
    renderRows();
  });

  function renderRows() {
    const sorted = Object.entries(props).sort((a, b) =>
      order === "asc"
        ? a[1].count - b[1].count
        : order === "desc"
          ? b[1].count - a[1].count
          : a[0].localeCompare(b[0]),
    );

    body.replaceChildren(
      ...sorted.map(([key, { count, types }]) => {
        const hint = hintFor(key, types);
        return div({ class: "__row" }, [
          div({ class: "__prop", title: key }, key),
          div({ class: "__values", title: hint }, hint),
          div({ class: "__count" }, fmt.format(count)),
        ]);
      }),
    );
  }

  renderRows();
  fetchPropertySummary().then((loaded) => {
    summary = loaded;
    renderRows();
  });

  createModal(
    "Filterable properties",
    div({ class: "property-table --values" }, [
      div({ class: "__header __row" }, [
        div({}, "Property"),
        div({ class: "__values" }, "Values"),
        countHeader,
      ]),
      body,
    ]),
  );
}

// No string escape, make sure it's trusted
function unsafeHTML(strings, ...values) {
  const htmlString = strings.reduce(
    (acc, str, i) => acc + str + (values[i] ?? ""),
    "",
  );
  const template = document.createElement("template");
  template.innerHTML = htmlString;
  return template.content;
}

function createHelpModal() {
  const { div, button } = createElement;

  const tabs = [
    { label: "Filters", content: filterHelpContent() },
    { label: "Gradients", content: gradientHelpContent() },
    { label: "Layers", content: layerHelpContent() },
    { label: "Basemaps", content: basemapHelpContent() },
    // These are only for what this server has turned on
    ...(globalThis.INSPECT_ENABLED
      ? [{ label: "Inspect", content: inspectHelpContent() }]
      : []),
    ...(globalThis.RENDER_ENABLED
      ? [{ label: "Export", content: exportHelpContent() }]
      : []),
    ...(globalThis.UPLOADS_ENABLED && writeAccess.mode !== "off"
      ? [{ label: "Upload", content: uploadHelpContent() }]
      : []),
    ...(fetchSources().length > 0 && writeAccess.mode !== "off"
      ? [{ label: "Fetch", content: fetchHelpContent() }]
      : []),
    { label: "Editors", content: editorHelpContent() },
    { label: "About", content: aboutHelpContent() },
  ];

  const panels = tabs.map(({ content }) =>
    div({ class: "help-tab-panel" }, content),
  );

  const tabBtns = tabs.map(({ label }, i) => {
    const btn = button({ class: "help-tab-btn" }, label);
    btn.addEventListener("click", () => {
      tabBtns.forEach((b, j) => b.classList.toggle("--active", j === i));
      panels.forEach((p, j) => p.classList.toggle("--active", j === i));
    });
    return btn;
  });

  tabBtns[0].classList.add("--active");
  panels[0].classList.add("--active");

  createModal(
    "Help",
    div({ class: "help-layout" }, [
      div({ class: "help-tab-bar" }, tabBtns),
      div({ class: "help-panels" }, panels),
    ]),
  ).classList.add("--help");
}

function filterHelpContent() {
  return unsafeHTML`<div class="help-content">
    <p>
      Choose which activities are included in the heatmap by providing a filter
      expression.
    </p>

    <p>
      These could be used to generate different visualizations for cycling vs
      running, exclude commutes, filter by gear, elevation, etc.
    </p>

    <p>
      Any metadata imported from your activity data can be used, as well as the
      computed properties below, which are automatically added for each
      activity.
    </p>

    <p>
      Filters are associated with individual layers. They can be typed in the
      box, or put together using the filter builder from a list of one or more
      conditions. <b>Filterable properties</b> lists the properties
      there are and the values they hold. The count of activities follows the
      filter as it's edited, and the map changes when <b>Save</b> is
      pressed. The filter builder can't show a filter that uses parentheses
      or negation (<code>!</code>), or that mixes <code>&amp;&amp;</code> and
      <code>||</code>; edit those directly.
    </p>

    <div class="__heading">Filter syntax</div>
    <ul>
      <li>
        <code>=</code>
        <code>!=</code>
        <code>&lt;</code>
        <code>&lt;=</code>
        <code>&gt;</code>
        <code>&gt;=</code>: supported comparisons</li>
      <li><code>key in [a, "b c"]</code>: match any of several values</li>
      <li><code>total_distance > 50mi</code>: a number with a unit, for the computed properties below</li>
      <li><code>key like "pattern%"</code>: match a pattern, <code>%</code> is a wildcard</li>
      <li><code>key = "29"" wheels"</code>: a quote inside a value is doubled</li>
      <li><code>has? "key with spaces"</code>: check if a property exists</li>
      <li><code>!(condition)</code>: anything the condition doesn't match</li>
    </ul>

    <div class="__heading">Computed properties</div>
    <ul class="__properties">
      <li><code>average_speed</code>: average moving speed (<code>kmh</code> or <code>mph</code>)</li>
      <li><code>elapsed_time</code>: total activity time including pauses (<code>s</code>, <code>min</code>, or <code>h</code>)</li>
      <li><code>elevation_gain</code>: total ascent (<code>m</code>, <code>ft</code>, <code>km</code>, or <code>mi</code>)</li>
      <li><code>elevation_loss</code>: total descent (<code>m</code>, <code>ft</code>, <code>km</code>, or <code>mi</code>)</li>
      <li><code>max_elevation</code>: highest elevation (<code>m</code>, <code>ft</code>, <code>km</code>, or <code>mi</code>)</li>
      <li><code>max_speed</code>: fastest instantaneous speed (<code>kmh</code> or <code>mph</code>)</li>
      <li><code>min_elevation</code>: lowest elevation (<code>m</code>, <code>ft</code>, <code>km</code>, or <code>mi</code>)</li>
      <li><code>moving_time</code>: time spent moving (<code>s</code>, <code>min</code>, or <code>h</code>)</li>
      <li><code>total_distance</code>: total distance (<code>km</code>, <code>mi</code>, <code>m</code>, or <code>ft</code>)</li>
    </ul>
    <p>
      A number without a unit is in the first one listed.
    </p>

    <div class="__heading">Activity type</div>
    <ul class="__properties">
      <li><code>activity_type</code>: the kind of activity, under one name whatever the source calls it (eg: <code>cycling</code>)</li>
      <li><code>source_activity_type</code>: the source's own name, if <code>activity_type</code> replaced it</li>
      <li><code>virtual</code>: <code>true</code> for a virtual or indoor activity</li>
    </ul>

    <div class="__heading">Examples</div>
    <div class="__examples">
      <div class="__example">
        <code>elevation_gain > 1000</code>
        <div class="__desc">basic comparison</div>
      </div>
      <div class="__example">
        <code>average_temperature < 5</code>
        <div class="__desc">a column of a <code>--join</code> CSV</div>
      </div>
      <div class="__example">
        <code>activity_type in [cycling, gravel_cycling]</code>
        <div class="__desc">match one of multiple values</div>
      </div>
      <div class="__example">
        <code>activity_type like "%cycling"</code>
        <div class="__desc">wildcard pattern</div>
      </div>
      <div class="__example">
        <code>has? avg_heart_rate</code>
        <div class="__desc">property exists</div>
      </div>
      <div class="__example">
        <code>elapsed_time < 2h && elevation_gain > 1000ft</code>
        <div class="__desc">combine with &&</div>
      </div>
      <div class="__example">
        <code>!(activity_type in [walking, hiking])</code>
        <div class="__desc">negation</div>
      </div>
      <div class="__example">
        <code>elevation_gain > 1000 || (average_speed > 30 && commute = true)</code>
        <div class="__desc">grouping</div>
      </div>
    </div>
  </div>`;
}

function gradientHelpContent() {
  // The presets as the Gradient list has them: by name, under the kind of
  // map each is made for
  const examples = (theme) =>
    (globalThis.GRADIENT_PRESETS ?? [])
      .filter((preset) => preset.theme === theme)
      .map(
        (preset) => `<div class="__example">
        <div class="__name">${presetLabel(preset.name)}</div>
        <div class="__swatch" style="background-image: ${gradientCss(parseGradient(preset.stops))}"></div>
      </div>`,
      )
      .join("");

  return unsafeHTML`<div class="help-content">
    <p>
      The gradient controls the color palette used on the heatmap. It's a simple
      mapping of how many times a given tile pixel was visited at each zoom
      level to a color.
    </p>

    <p>
      Each layer has its own gradient, set in the window the layer is edited
      in. The <b>Gradient</b> list has the premade ones, shown below:
      those under <b>Dark maps</b> are made to be seen on a dark basemap,
      and those under <b>Light maps</b> on a light one.
    </p>

    <p>
      The bar under the list is the gradient, and can be changed. Each box on
      it is a stop: the count of visits at which a color starts. Colors
      between two stops are blended. Click the bar to add a stop, and drag a
      box to move it. Click a box to choose its color, type its count, set its
      opacity, or remove it. With the keyboard, the arrow keys move the box
      which has focus (by 10 with Shift), and Delete removes it. Once a
      gradient has been changed, the list says <b>Custom</b>; choosing a
      premade one again replaces it.
    </p>

    <p>
      A visit is one pass of an activity over a pixel of a tile, counted up to
      255. At higher zoom levels, visit counts are usually low, so the full
      range isn't often needed. The bar in the editor runs from 1 to 255 on a
      logarithmic scale, as most counts are small; each box on it shows the
      count its color starts at.
    </p>

    <p>
      Opacity lets the map show through: with a low opacity on the first stop
      and a full one further along, places visited once or twice are faint and
      the ones visited often are solid.
    </p>

    <div class="__heading">Dark maps</div>
    <div class="__examples">${examples("dark")}</div>

    <div class="__heading">Light maps</div>
    <div class="__examples">${examples("light")}</div>

    <div class="__heading">Gradients as text</div>
    <p>
      Outside the Web UI's layer editor, a gradient is written as text: in a
      tile URL (<code>gradient=</code>) and in the <code>--gradient</code>
      option of the <code>induction</code> commands. That's either the name of
      a premade one in lowercase (eg: <code>blue-red</code>,
      <code>viridis-light</code>), or a list of stops such as
      <code>1:FF0000;255:FFFFFF</code>: each stop is a count, a colon, and a
      color, with semicolons between stops. Colors are written as one of
      <code>RGB</code>, <code>RRGGBB</code>, or <code>RRGGBBAA</code>. When an
      alpha value isn't specified it's assumed to be fully opaque. Note that
      the Web UI has no box to type one in; it's what the editor uses behind
      the scenes. <b>Copy tile URL</b> (with <b>Editor links</b> turned on in
      the settings) uses a layer's gradient in this text form.
    </p>
  </div>`;
}

function basemapHelpContent() {
  return unsafeHTML`<div class="help-content">
    <p>
      In addition to the minimal built-in basemaps, custom raster tile layers
      can be used as the background layer. Pick <b>Add a raster
      basemap...</b> in the list of basemaps, give it a name, and paste in
      the tile URL, which will look something like
      <code>https://example.com/{z}/{x}/{y}.png</code>.
    </p>

    <p>
      Your basemap settings are in local storage and listed under
      <b>Your own</b>, below the built-in basemaps. With a custom
      basemap chosen, the pencil button beside the list edits its name or URL,
      or removes it.
    </p>

    <p>
      <a href="https://leaflet-extras.github.io/leaflet-providers/preview/">Leaflet-providers</a>
      has a large list of (mostly) freely available tile layers, although some
      may require an API key.
    </p>

  </div>`;
}

// User-defined raster basemaps ({ name, url }), kept in localStorage.
class SavedBasemaps {
  static STORAGE_KEY = "basemaps";

  constructor() {
    this.items = [];
    this.load();
  }

  // Read the list from storage. Another tab may have changed it since.
  load() {
    try {
      const stored = window.localStorage.getItem(SavedBasemaps.STORAGE_KEY);
      this.items = JSON.parse(stored ?? "[]")
        .filter(
          (it) => typeof it?.name === "string" && typeof it?.url === "string",
        )
        .map(({ name, url }) => ({ name, url }));
      // One without a name (none is saved that way now) would be a blank
      // line in the list
      for (const item of this.items) {
        if (item.name.trim()) continue;
        const base = "Raster basemap";
        let name = base;
        for (let n = 2; this.get(name); n++) name = `${base} ${n}`;
        item.name = name;
      }
    } catch (err) {
      console.error("Failed to load saved basemaps", err);
    }
  }

  get(name) {
    return this.items.find((it) => it.name === name);
  }

  findByUrl(url) {
    return this.items.find((it) => it.url === url);
  }

  // Returns an error message, or null if `basemap` can be saved. `replacing`
  // is the name of the entry being edited, if any.
  validate({ name, url }, replacing = null) {
    if (!name) return "Enter a name to save this basemap.";
    if (!["{z}", "{x}", "{y}"].every((part) => url.includes(part))) {
      return "The URL needs {z}, {x}, and {y} placeholders.";
    }
    if (name !== replacing && this.get(name)) {
      return `A basemap named "${name}" already exists.`;
    }
    return null;
  }

  // Returns false, and changes nothing, if the list can't be stored
  save(basemap, replacing = null) {
    const before = [...this.items];
    const index = this.items.findIndex((it) => it.name === replacing);
    index === -1 ? this.items.push(basemap) : (this.items[index] = basemap);
    if (this._store()) return true;
    this.items = before;
    return false;
  }

  remove(name) {
    this.items = this.items.filter((it) => it.name !== name);
    this._store();
  }

  _store() {
    try {
      window.localStorage.setItem(
        SavedBasemaps.STORAGE_KEY,
        JSON.stringify(this.items),
      );
      return true;
    } catch (err) {
      console.error("Failed to store saved basemaps", err);
      return false;
    }
  }
}

function aboutHelpContent() {
  const content = unsafeHTML`<div class="help-content">
    <p class="about-name">
      <svg viewBox="0 0 16 16" aria-hidden="true">
        <rect width="16" height="16" rx="3" fill="#18181b" />
        <path d="M2 12h1c3.5 0 1.5-8 5-8s1.5 8 5 8h1" fill="none"
          stroke="#fc4a1a" stroke-width="2" />
      </svg>
      <span>induction <span class="__version"></span></span>
    </p>

    <p>
      Induction is a fork of
      <a href="https://github.com/erik/hotpot">erik/hotpot</a>, maintained by
      Steve Vigneau (<a href="https://nuxx.net/">nuxx.net</a>). It was forked
      from hotpot 0.5.2 in December 2026.
    </p>

    <p>
      hotpot was written by Erik Price. Both hotpot and Induction are free
      software under the
      <a href="/static/licenses/COPYING.txt">GNU General Public License</a>,
      version 3 or (at your option) any later version. You may change it and
      pass it on under those terms. It comes with no warranty, to the extent
      permitted by law. The source for Induction is at
      <a href="https://github.com/c0nsumer/induction">c0nsumer/induction</a>.
    </p>

    <p>
      Copyright © 2023-2026 Erik Price and the hotpot contributors.
      Changes since the fork: copyright © 2026 Steve Vigneau.
    </p>

    <p>Induction is built with these open source projects:</p>
  </div>`;

  content.querySelector(".__version").textContent =
    globalThis.INDUCTION_VERSION ?? "";

  const { table, thead, tbody, tr, th, td, a, p } = createElement;
  const { page = [], program = [] } = globalThis.COMPONENTS ?? {};
  const group = (heading, components) =>
    tbody({}, [
      tr({}, th({ class: "__group", colspan: "3", scope: "rowgroup" }, heading)),
      ...components.map(({ name, url, version, license, license_url }) =>
        tr({}, [
          td({}, a({ href: url }, name)),
          td({}, version),
          td({}, license_url ? a({ href: license_url }, license) : license),
        ]),
      ),
    ]);
  content.querySelector(".help-content").append(
    table({ class: "__components" }, [
      thead({}, tr({}, ["Component", "Version", "License"].map((text) => th({ scope: "col" }, text)))),
      group("Web UI", page),
      group("Server and command line", program),
    ]),
    p({}, [
      "The Rust libraries use others in turn. ",
      a({ href: "/static/licenses/rust-libraries.txt" }, "The licenses of all of them"),
      " are included.",
    ]),
  );
  return content;
}

function inspectHelpContent() {
  return unsafeHTML`<div class="help-content">
    <p>
      Click on the heatmap to list the activities with lines at that point.
      Click an individual activity to highlight it.
    </p>
  </div>`;
}

function exportHelpContent() {
  return unsafeHTML`<div class="help-content">
    <p>
      <b>Export heatmap image</b>, under the share button
      ${SHARE_ICON} at the top of the panel, makes a PNG image of the
      heatmap. Drag a box over the part of the map to have in the image, or
      click <b>Use visible area</b> for everything on the screen.
      <b>Cancel</b> or the Escape key stops without making one.
    </p>

    <p>
      The image holds the heatmap layers that are shown, in the same order and
      for the same dates. The basemap and GPX files aren't in it. Its longer
      side is 2000 pixels, whatever the size of the area. It's downloaded as
      <code>induction.png</code>.
    </p>
  </div>`;
}

function uploadHelpContent() {
  return unsafeHTML`<div class="help-content">
    <p>
      <b>Add activity files</b>, the button with a page and an arrow at
      the top of the panel, adds activities to the heatmap. Drop GPX, TCX, or FIT files in its
      window, or click there to choose them. They can also be compressed (eg:
      <code>.fit.gz</code>). Each file can be up to 15 MiB, and uses the same
      activity formats and trim/deduplication settings as
      <code>induction import</code>.
    </p>

    <p>
      The files are sent to the server and stored in its database, so everyone
      who opens the Web UI sees them in the heatmap. If the server has a
      passphrase, it's asked for first.
    </p>
  </div>`;
}

// The services the server can fetch from, as `{ source, name }`: those it
// has keys for, if it was started with `--fetch`
function fetchSources() {
  const sources = globalThis.FETCH_SOURCES;
  return Array.isArray(sources)
    ? sources.filter((it) => typeof it?.source === "string" && typeof it?.name === "string")
    : [];
}

function fetchHelpContent() {
  const { div, p, b } = createElement;
  const names = fetchSources().map(({ name }) => name);
  return div({ class: "help-content" }, [
    p({}, [
      b({}, "Fetch new activities"),
      ", the button with a cloud and an arrow at the top of the panel, asks the services this server has keys for (",
      names.join(", "),
      ") for activities from the last 30 days which aren't in the heatmap yet. It asks one service after another, and says what each one gave: how many new activities, and how many couldn't be fetched. Those are tried again by the next fetch.",
    ]),
    p(
      {},
      "The activities are stored in the server's database, so everyone who opens the Web UI sees them in the heatmap. If the server has a passphrase, it's asked for first. A fetch can take a few minutes. Once it has started it's finished by the server, whether or not the Web UI stays open.",
    ),
    p({}, [
      "To go further back than 30 days, or to fetch on a schedule, use ",
      createElement.code({}, "induction fetch"),
      " on the server.",
    ]),
  ]);
}

function editorHelpContent() {
  return unsafeHTML`<div class="help-content">
    <p>
      A layer can be used as a background in other tools, such as the
      OpenStreetMap editors JOSM and iD. If <b>Editor links</b> is turned on
      in the settings, each layer has a button to open it in JOSM (via remote
      control) or iD, or to copy its XYZ tile URL. Tiles are 256 pixels wide;
      add <code>@2x</code> after <code>{y}</code> for 512 pixel tiles on a
      dense screen.
    </p>

    <p>
      Lines are one pixel wide. JOSM scales tiles to fit its own zoom, which
      thins a line that fine, so the layer sent to JOSM has
      <code>line=2</code> in its URL for lines two pixels wide. The same can
      be added to a copied tile URL (<code>&amp;line=2</code>, up to 4).
    </p>

    <p>
      iD saves the tile URL, with this server's address and the layer's filter
      and dates, in every public changeset.
    </p>

    <p>
      <b>Open in iD</b> works when the Web UI is opened over https or as
      <code>http://localhost</code> (or <code>127.0.0.1</code>). Browsers
      block an https page like openstreetmap.org from loading tiles over
      plain http from other addresses, so the button is off there. Some
      browsers ask for permission before loading them from this computer.
    </p>

    <p>
      Elsewhere: use JOSM, open the Web UI through an SSH tunnel as
      <code>http://localhost</code>, or put https in front of the server.
    </p>
  </div>`;
}

const GRADIENT_MAX = 255;

const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));
const toHex = (bytes) =>
  bytes.map((c) => c.toString(16).padStart(2, "0")).join("");
const fromHex = (hex) => hex.match(/../g).map((h) => parseInt(h, 16));

function parseGradient(str) {
  const stops = [];
  for (const part of (str || "").split(";")) {
    const match = /^(\d+):([0-9a-f]+)$/i.exec(part);
    if (!match) return null;
    let [_, value, hex] = match;

    if (+value > GRADIENT_MAX) return null;
    else if (hex.length === 3) hex = hex.replace(/./g, (ch) => ch + ch) + "ff";
    else if (hex.length === 6) hex += "ff";
    else if (hex.length !== 8) return null;

    stops.push({ value: +value, color: fromHex(hex) });
  }
  return stops;
}

function formatGradient(stops) {
  return stops
    .map(({ value, color }) => {
      const opaque = color[3] === 255;
      return `${value}:${toHex(opaque ? color.slice(0, 3) : color)}`;
    })
    .join(";");
}

// Heatmap pixel counts are mostly small numbers, so use a log scale to exaggerate difference
const gradientPos = (value) =>
  Math.log(Math.max(value, 1)) / Math.log(GRADIENT_MAX);

const rgbaCss = ([r, g, b, a]) =>
  `rgb(${r} ${g} ${b} / ${(a / 255).toFixed(3)})`;

// CSS gradient for a list of stops, on the same log scale as the editor
// The server blends between stops in Oklab, as CSS does when asked to, so
// that a preview is what the tiles show. A browser which can't is left to
// blend its own way.
const GRADIENT_SPACE = CSS.supports("background-image", "linear-gradient(in oklab, red, blue)")
  ? "in oklab "
  : "";

function gradientCss(stops) {
  const pos = (value) => `${gradientPos(value) * 100}%`;
  const colorStops = stops.map((s) => `${rgbaCss(s.color)} ${pos(s.value)}`);
  return `linear-gradient(${GRADIENT_SPACE}to right, transparent ${pos(stops[0].value)}, ${colorStops.join(", ")})`;
}

// Black or white, whichever reads better on a color. A color which is
// partly clear is judged as it looks over `behind`.
function inkOn([r, g, b, a = 255], behind = [255, 255, 255]) {
  const seen = [r, g, b].map((c, i) => (c * a + behind[i] * (255 - a)) / 255);
  const [lr, lg, lb] = seen.map((c) => {
    const s = c / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  const light = 0.2126 * lr + 0.7152 * lg + 0.0722 * lb;
  // The contrast with black against the contrast with white
  return (light + 0.05) / 0.05 >= 1.05 / (light + 0.05) ? "#000" : "#fff";
}

// One of an element's colors as it's seen, `[r, g, b]`: where the color is
// partly clear, over the backgrounds of what the element is in
function seenColor(el, property) {
  const read = (text) => {
    const [r = 0, g = 0, b = 0, a = 1] = (text.match(/[\d.]+/g) ?? []).map(Number);
    return [r, g, b, text === "transparent" ? 0 : a];
  };
  const layers = [read(getComputedStyle(el)[property])];
  for (let at = el.parentElement; at && layers.at(-1)[3] < 1; at = at.parentElement) {
    layers.push(read(getComputedStyle(at).backgroundColor));
  }
  // The page is white under everything
  return layers.reduceRight(
    (under, [r, g, b, a]) => [r, g, b].map((c, i) => c * a + under[i] * (1 - a)),
    [255, 255, 255],
  );
}

// The visit counts the scale under a gradient is marked at
const GRADIENT_TICKS = [1, 2, 5, 10, 25, 50, 100, GRADIENT_MAX];

// A gradient as a bar, with a box over it for each stop. The box holds the
// visit count its color starts at, and stands at that count on the bar,
// which is logarithmic, from 1 visit to 255: all a tile counts.
//
// By mouse or touch: a click on the bar adds a stop, a drag of a box moves
// it, and a click on a box opens its panel (color, count, opacity, remove).
// By keyboard, on a box: Enter or Space opens its panel, the left and right
// arrow keys move it by one visit (by ten with Shift), Home and End take it
// to 1 and 255, Delete removes it, and Escape closes the panel.
class GradientEditor {
  constructor(container, onChange) {
    const { div, input, button, label } = createElement;

    this.onChange = onChange;
    this.stops = [];
    this.activeStop = null;
    this.commit = debounce(
      () => this.onChange(formatGradient(this.stops)),
      100,
    );
    this.bar = div({ class: "__bar" });
    this.track = div(
      {
        class: "__track",
        pointerdown: (ev) => this.onPointerDown(ev),
        keydown: (ev) => this.onEscape(ev) || this.onHandleKey(ev),
        click: (ev) => {
          const index = ev.target.closest(".__handle")?.dataset.index;
          if (ev.detail === 0 && index) this.select(this.stops[index]);
        },
      },
      this.bar,
    );

    this.colorInput = input({
      type: "color",
      "aria-label": "Color",
      input: () =>
        this.updateSelected({
          color: [
            ...fromHex(this.colorInput.value.slice(1)),
            this.activeStop.color[3],
          ],
        }),
    });

    // <input type="color" alpha> would do both, but not every browser has it
    this.opacityInput = input({
      type: "range",
      min: 0,
      max: 255,
      input: () =>
        this.updateSelected({
          color: [
            ...this.activeStop.color.slice(0, 3),
            +this.opacityInput.value,
          ],
        }),
    });
    this.valueInput = input({
      type: "number",
      min: 1,
      max: GRADIENT_MAX,
      change: () =>
        this.updateSelected({
          value: clamp(
            Math.round(+this.valueInput.value) || 1,
            1,
            GRADIENT_MAX,
          ),
        }),
    });
    this.removeButton = button({
      type: "button",
      class: "__remove",
      title: "Remove stop",
      click: () => this.removeSelected(),
    });
    this.removeButton.innerHTML = `
      <svg viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 4h11M6.5 4V2.5h3V4M4 4l.7 9a1.5 1.5 0 0 0 1.5 1.4h3.6a1.5 1.5 0 0 0 1.5-1.4L12 4M6.75 7v4.5M9.25 7v4.5" /></svg>`;

    this.panel = div(
      {
        class: "__panel",
        keydown: (ev) => this.onEscape(ev),
      },
      [
        this.colorInput,
        label({ class: "__value" }, [this.valueInput, "+ visits"]),
        label({ class: "__alpha" }, ["Opacity", this.opacityInput]),
        this.removeButton,
      ],
    );

    // What the bar runs from and to
    this.scale = div({ class: "__scale", "aria-hidden": "true" }, [
      ...GRADIENT_TICKS.map((value) =>
        createElement.span(
          {
            class: "__tick",
            style: {
              left: `calc(var(--handle-size) / 2 + ${gradientPos(value)} * (100% - var(--handle-size)))`,
            },
          },
          value,
        ),
      ),
      createElement.span({ class: "__unit" }, "visits"),
    ]);

    container.classList.add("gradient-editor");
    container.append(this.track, this.scale, this.panel);

    // The boxes are kept from covering one another, which depends on how
    // wide the bar is
    this.resized = new ResizeObserver(() => {
      // The first time is when the editor is put in the page, and only
      // then can its colors be read
      this.inks();
      this.spread();
    });
    this.resized.observe(this.track);

    this.listeners = new AbortController();
    // A click outside closes the stop's row. It waits for the click, not
    // the press: the row is in the flow, so hiding it on the press moves
    // what is under the pointer (eg: Save), and the click is lost.
    let pressedOutside = false;
    document.addEventListener(
      "pointerdown",
      (ev) => {
        pressedOutside = !container.contains(ev.target);
      },
      { signal: this.listeners.signal },
    );
    document.addEventListener(
      "click",
      (ev) => {
        // A drag which began on a stop and ended outside is not a click outside
        if (this.activeStop && pressedOutside && !container.contains(ev.target)) {
          this.select(null);
        }
      },
      { signal: this.listeners.signal },
    );
  }

  // Escape closes the stop's panel, and nothing around it (eg: the window
  // the editor is in)
  onEscape(ev) {
    if (ev.key !== "Escape" || !this.activeStop) return false;
    ev.preventDefault();
    ev.stopPropagation();
    // The panel is about to be hidden, so move focus to its stop
    const handle = this.handles[this.stops.indexOf(this.activeStop)];
    this.select(null);
    handle?.focus();
    return true;
  }

  // The keys which move or remove the stop whose box has focus
  onHandleKey(ev) {
    const stop = this.stops[ev.target.closest?.(".__handle")?.dataset.index];
    if (!stop || ev.ctrlKey || ev.metaKey || ev.altKey) return;
    const step = ev.shiftKey ? 10 : 1;
    const value = {
      ArrowLeft: stop.value - step,
      ArrowDown: stop.value - step,
      ArrowRight: stop.value + step,
      ArrowUp: stop.value + step,
      Home: 1,
      End: GRADIENT_MAX,
    }[ev.key];
    const remove = (ev.key === "Delete" || ev.key === "Backspace") && this.stops.length > 1;
    if (value === undefined && !remove) return;
    ev.preventDefault();

    if (remove) {
      const at = this.stops.indexOf(stop);
      this.stops = this.stops.filter((other) => other !== stop);
      if (this.activeStop === stop) this.activeStop = null;
      this.render();
      this.handles[Math.min(at, this.handles.length - 1)]?.focus();
    } else {
      stop.value = clamp(value, 1, GRADIENT_MAX);
      this.render();
      // Its box may have changed places with a neighbour's
      this.handles[this.stops.indexOf(stop)]?.focus();
    }
    this.commit();
  }

  // For an editor in a window which has closed
  destroy() {
    this.listeners.abort();
    this.resized.disconnect();
  }

  // The color of each box's count. A stop's color which is partly clear is
  // seen over the editor's own background, which a box's border has too.
  inks() {
    if (!this.track.isConnected || !this.handles?.length) return;
    const behind = seenColor(this.handles[0], "borderTopColor");
    this.handles.forEach((el, i) =>
      el.style.setProperty("--ink", inkOn(this.stops[i].color, behind)),
    );
  }

  // Keep the boxes from covering one another. Each stands over its count
  // on the bar if there is room, and is moved aside just far enough if
  // not, with its pointer left on the count.
  spread() {
    const handles = this.handles ?? [];
    const width = this.bar.offsetWidth;
    if (handles.length === 0 || width === 0) return;
    const gap = 2;
    const boxes = handles.map((el, i) => ({
      el,
      at: this.bar.offsetLeft + gradientPos(this.stops[i].value) * width,
      half: el.offsetWidth / 2,
    }));
    // From the left, each is pushed clear of the one before it
    boxes.forEach((box, i) => {
      const before = boxes[i - 1];
      box.x = Math.max(box.at, before ? before.x + before.half + gap + box.half : -Infinity);
    });
    // And from the right, back inside the track
    let limit = this.track.offsetWidth;
    for (const box of boxes.toReversed()) {
      box.x = Math.max(Math.min(box.x, limit - box.half), box.half);
      limit = box.x - box.half - gap;
    }
    for (const box of boxes) {
      box.el.style.setProperty("--shift", `${Math.round((box.x - box.at) * 10) / 10}px`);
    }
  }

  setValue(str) {
    const stops = parseGradient(str);
    if (!stops || str === formatGradient(this.stops)) return;
    this.stops = stops;
    this.activeStop = null;
    this.render();
  }

  onPointerDown(ev) {
    if (ev.button !== 0) return;
    ev.preventDefault();

    const rect = this.bar.getBoundingClientRect();
    const valueAt = (x) =>
      Math.round(GRADIENT_MAX ** clamp((x - rect.left) / rect.width, 0, 1));

    let stop = this.stops[ev.target.closest(".__handle")?.dataset.index];
    let changed = false;

    // Add new stop if user clicked on the gradient bar
    if (!stop) {
      if (!this.stops.length || !this.bar.contains(ev.target)) return;
      const value = valueAt(ev.clientX);
      // The color, and how clear it is, are what the bar shows there:
      // between the stops on either side
      const below = this.stops.findLast((s) => s.value <= value);
      const above = this.stops.find((s) => s.value > value);
      const part =
        below && above
          ? (gradientPos(value) - gradientPos(below.value)) /
            (gradientPos(above.value) - gradientPos(below.value))
          : 0;
      const [from, to] = [below ?? above, above ?? below];
      stop = {
        value,
        color: from.color.map((c, i) => Math.round(c + (to.color[i] - c) * part)),
      };
      this.stops.push(stop);
      this.render();
      changed = true;
    }

    this.track.setPointerCapture(ev.pointerId);
    const startX = ev.clientX;
    let dragging = false;

    const onMove = (ev) => {
      dragging ||= Math.abs(ev.clientX - startX) > 3;
      if (!dragging) return;
      stop.value = valueAt(ev.clientX);
      changed = true;
      this.render();
    };
    const drag = new AbortController();
    const onUp = (ev) => {
      drag.abort();
      if (!dragging && ev.type === "pointerup") {
        this.select(stop === this.activeStop ? null : stop);
        // The press itself moves no focus (it may start a drag). With
        // focus on the stop, the keyboard carries on from the click:
        // Tab goes into its panel, and Escape closes it.
        this.handles[this.stops.indexOf(stop)]?.focus({ preventScroll: true });
      }
      if (changed) this.commit();
    };
    const opts = { signal: drag.signal };
    this.track.addEventListener("pointermove", onMove, opts);
    this.track.addEventListener("pointerup", onUp, opts);
    this.track.addEventListener("pointercancel", onUp, opts);
  }

  select(stop) {
    if (document.activeElement === this.valueInput) this.valueInput.blur();
    this.activeStop = stop;
    this.render();
  }

  updateSelected({ color, value }) {
    if (color) this.activeStop.color = color;
    if (value) this.activeStop.value = value;
    this.render();
    this.commit();
  }

  removeSelected() {
    this.stops = this.stops.filter((s) => s !== this.activeStop);
    this.select(null);
    this.commit();
  }

  render() {
    this.stops.sort((a, b) => a.value - b.value);
    this.bar.style.setProperty("--gradient", gradientCss(this.stops));

    if (this.handles?.length !== this.stops.length) {
      this.handles = this.stops.map(() =>
        createElement.button(
          { type: "button", class: "__handle" },
          createElement.span({}),
        ),
      );
      this.track.replaceChildren(this.bar, ...this.handles);
    }

    this.stops.forEach((stop, i) => {
      const el = this.handles[i];
      const words = `${stop.value} or more visits`;
      el.dataset.index = i;
      el.title = words;
      el.setAttribute("aria-label", words);
      el.firstChild.textContent = stop.value;
      el.style.left = `calc(var(--handle-size) / 2 + ${gradientPos(stop.value)} * (100% - var(--handle-size)))`;
      el.style.setProperty("--color", rgbaCss(stop.color));
      el.classList.toggle("--selected", stop === this.activeStop);
    });
    this.inks();
    this.spread();

    const stop = this.activeStop;
    const opened = stop && this.panel.hidden;
    this.panel.hidden = !stop;
    // Where the window can't grow any more, the panel may open out of sight
    if (opened) {
      const still = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      this.panel.scrollIntoView({ block: "nearest", behavior: still ? "auto" : "smooth" });
    }
    if (stop) {
      this.colorInput.value = `#${toHex(stop.color.slice(0, 3))}`;
      this.opacityInput.value = stop.color[3];
      if (document.activeElement !== this.valueInput)
        this.valueInput.value = stop.value;
      this.removeButton.disabled = this.stops.length <= 1;
    }
  }
}

// Heatmap layers. Each has its own filter and gradient, and is drawn as its
// own raster layer. The dates are the view's, and the same for every layer.
//
// A layer is this record, and nothing more:
//
//   { id, name, filter, color, gradient, shown }
//
//   id        a short string which no other layer has. "all" is the layer
//             of every activity, which is always there.
//   name      what the layer list calls it
//   filter    a filter expression, or null for every activity
//   color     the name of a gradient preset, or null
//   gradient  a gradient of the user's own (`"1:ff0000;255:ffffff"`), or
//             null. With neither, the layer is drawn in the theme's color.
//   shown     false while the layer is hidden
//
// The list of layers is kept top first: the first is drawn over the rest.
const MAX_LAYERS = 32;
const ALL_LAYER_ID = "all";
const ALL_LAYER_NAME = "All activities";
// As the server has them, for the layers it stores
const LAYER_NAME_MAX = 100;
const LAYER_FILTER_MAX = 4096;
const LAYER_ID = /^[A-Za-z0-9_-]{1,64}$/;

const newLayerId = () =>
  "l" + Date.now().toString(36) + Math.floor(Math.random() * 36 ** 4).toString(36);

// A property's value as words: `mountain_biking` is "Mountain biking"
function valueWords(value) {
  const words = value.replaceAll("_", " ").trim();
  return words.charAt(0).toUpperCase() + words.slice(1);
}

// A name for a layer, from its filter: the value of a filter which asks
// for one (`activity_type = cycling` is "Cycling"), or else the filter
// itself.
function defaultLayerName(filter) {
  const text = filter?.trim();
  if (!text) return "New layer";
  const parsed = parseFilterRows(text);
  const [row] = parsed?.rows.length === 1 ? parsed.rows : [];
  if (row?.op !== "=" || !row.value) return text.slice(0, LAYER_NAME_MAX);

  if (row.unit) return `${row.value} ${unitLabel(row.unit)}`;
  return valueWords(row.value).slice(0, LAYER_NAME_MAX) || text;
}

// The one place a layer record is checked. Anything can be handed in (what
// was stored, what a window was saved with): a record comes out, with what
// was missing or not usable put right. `presets` is the gradient presets by
// name.
function normalizeLayer(raw, presets) {
  // A name which is too long is cut short. A filter never is, and is never
  // dropped either: a layer without its filter would show every activity
  // under its name. One the server won't take is left as it is, and its
  // layer draws nothing and is marked.
  const text = (value) => (typeof value === "string" && value.trim() ? value.trim() : null);
  const name = text(raw?.name)?.slice(0, LAYER_NAME_MAX).trim() || null;
  const given = raw?.filter;
  const ownFilter =
    given == null || typeof given === "string" ? text(given) : String(JSON.stringify(given) ?? given);

  const all = raw?.id === ALL_LAYER_ID;
  const stops = parseGradient(typeof raw?.gradient === "string" ? raw.gradient : "");
  const gradient = stops?.length
    ? formatGradient(stops.toSorted((a, b) => a.value - b.value))
    : null;
  const filter = all ? null : ownFilter;

  return {
    id: all ? ALL_LAYER_ID : (typeof raw?.id === "string" && LAYER_ID.test(raw.id) ? raw.id : newLayerId()),
    name: all ? ALL_LAYER_NAME : (name ?? defaultLayerName(filter)),
    filter,
    color:
      !gradient && typeof raw?.color === "string" && Object.hasOwn(presets, raw.color)
        ? raw.color
        : null,
    gradient,
    shown: raw?.shown !== false,
  };
}

// A list of layers out of anything: each one checked, no id twice, no more
// than there may be, and the layer of every activity in it. That one goes
// at the bottom if it wasn't there.
function normalizeLayers(list, presets) {
  const layers = [];
  const ids = new Set();
  for (const raw of Array.isArray(list) ? list : []) {
    if (!raw || typeof raw !== "object") continue;
    const layer = normalizeLayer(raw, presets);
    if (ids.has(layer.id)) continue;
    if (layer.id !== ALL_LAYER_ID && layers.filter((l) => l.id !== ALL_LAYER_ID).length >= MAX_LAYERS) continue;
    ids.add(layer.id);
    layers.push(layer);
  }
  if (!ids.has(ALL_LAYER_ID)) layers.push(normalizeLayer({ id: ALL_LAYER_ID }, presets));
  return layers;
}

// The same list with the layer of every activity as it is to begin with. It
// stays where it is, and as shown or hidden as it was.
const withDefaultAllLayer = (layers, presets) =>
  layers.map((layer) =>
    layer.id === ALL_LAYER_ID ? normalizeLayer({ id: layer.id, shown: layer.shown }, presets) : layer,
  );

// A layer as the server stores it: the record and nothing else
const layerRecord = ({ id, name, filter, color, gradient, shown }) => ({
  id,
  name,
  filter,
  color,
  gradient,
  shown,
});

// The shared layers out of what the server gave, each checked as anything
// else handed in is. Whether a layer is shown is never the server's to
// say, so it's the same in every record: the layer of every activity is,
// and the rest aren't.
function checkSavedLayers(server, presets) {
  const records = [];
  const seen = new Set();
  for (const raw of Array.isArray(server) ? server : []) {
    // A record with an id this page wouldn't keep can't be told apart
    // from a new layer the next time
    if (!raw || typeof raw !== "object" || typeof raw.id !== "string") continue;
    if (!LAYER_ID.test(raw.id) || seen.has(raw.id)) continue;
    seen.add(raw.id);
    records.push({ ...normalizeLayer(raw, presets), shown: raw.id === ALL_LAYER_ID });
  }
  return records;
}

// Two tabs, or two browsers, may change the shared layers at once. Each
// works out what it changed since the list it started from, and makes
// those changes again to the list the server has now.
//
//   base       the saved list this tab's changes were made to
//   local      the shared layers as this tab has them now, in its order
//   server     the saved list the server has now
//   reordered  whether this tab moved a shared layer
//
// All three are checked records (see `checkSavedLayers`). Gives:
//
//   layers   the list to save: the server's, with this tab's edits (field
//            by field), its new layers, and without the ones it removed.
//            In the server's order, unless this tab reordered.
//   orphans  the ids of layers this tab edited which the server no longer
//            has. Someone removed them, and they are not put back.
function mergeSavedLayers(base, local, server, reordered) {
  const byId = (list) => new Map(list.map((layer) => [layer.id, layer]));
  const [was, mine, theirs] = [byId(base), byId(local), byId(server)];
  const look = (layer) => [layer.color, layer.gradient].join();

  const layers = [];
  for (const record of server) {
    const own = mine.get(record.id);
    const old = was.get(record.id);
    // Removed here, or new there
    if (!own) old || layers.push(record);
    // Added here too: this tab's is the later one
    else if (!old) layers.push({ ...own });
    else {
      layers.push({
        ...record,
        name: own.name !== old.name ? own.name : record.name,
        filter: own.filter !== old.filter ? own.filter : record.filter,
        // The two are one choice
        ...(look(own) !== look(old) ? { color: own.color, gradient: own.gradient } : {}),
      });
    }
  }

  const edited = (own, old) =>
    own.name !== old.name || own.filter !== old.filter || look(own) !== look(old);
  const orphans = local
    .filter((own) => !theirs.has(own.id) && was.has(own.id) && edited(own, was.get(own.id)))
    .map((own) => own.id);

  // New here: above the next of this tab's shared layers which is in the list
  for (let i = local.length - 1; i >= 0; i--) {
    const own = local[i];
    if (theirs.has(own.id) || was.has(own.id)) continue;
    const below = local.slice(i + 1).find((other) => layers.some((layer) => layer.id === other.id));
    const at = below ? layers.findIndex((layer) => layer.id === below.id) : layers.length;
    layers.splice(at, 0, { ...own });
  }

  // This tab's order, for the layers it has. The rest stay where they are.
  if (reordered) {
    const slots = layers.flatMap((layer, i) => (mine.has(layer.id) ? [i] : []));
    const order = local.filter((own) => layers.some((layer) => layer.id === own.id));
    const placed = byId(layers);
    slots.forEach((slot, i) => (layers[slot] = placed.get(order[i].id)));
  }

  return {
    layers: layers.map((layer) => ({ ...layerRecord(layer), shown: layer.id === ALL_LAYER_ID })),
    orphans,
  };
}

// Bring this browser's layers in line with the ones saved in the database.
//
//   local       this browser's list, top first
//   localSaved  the ids of the ones which were shared layers when last heard
//   server      the saved list as the server gives it, or null if nothing
//               was ever saved. It is checked like anything else handed in.
//
// A shared layer is as the server has it, but for whether it's shown, which
// is this browser's own choice and never the server's: a shared layer which
// is new here starts hidden, other than the layer of every activity. The
// order is this browser's too. A shared layer the server no longer has is dropped, and one
// which is new here goes in where the server has it, by the shared layers
// around it. Layers which were never saved are kept as they are.
//
// Gives `{ layers, saved }`: the new list, and the ids which are saved.
function reconcileLayers(local, localSaved, server, presets) {
  const was = new Set(localSaved);
  const records = checkSavedLayers(server, presets);
  const byId = new Map(records.map((layer) => [layer.id, layer]));

  const layers = [];
  for (const layer of local) {
    const saved = byId.get(layer.id);
    if (saved) layers.push({ ...saved, shown: layer.shown });
    else if (!was.has(layer.id) || layer.id === ALL_LAYER_ID) layers.push(layer);
  }

  // New here: before the next shared layer below it which this list has
  const have = new Set(layers.map((layer) => layer.id));
  records.forEach((record, i) => {
    if (have.has(record.id)) return;
    const below = records.slice(i + 1).find((other) => have.has(other.id));
    const at = below ? layers.findIndex((layer) => layer.id === below.id) : layers.length;
    layers.splice(at, 0, record);
    have.add(record.id);
  });

  const list = normalizeLayers(layers, presets);
  return { layers: list, saved: list.filter((layer) => byId.has(layer.id)).map((layer) => layer.id) };
}

// The color most of a gradient's low visit counts are drawn in
function gradientKeyColor(stops) {
  const low = (parseGradient(stops) ?? [])
    .toSorted((a, b) => a.value - b.value)
    .slice(0, 2);
  return [0, 1, 2].map(
    (ch) => low.reduce((sum, s) => sum + s.color[ch], 0) / (low.length || 1),
  );
}

// Pick the preset for a new layer: the one for `theme` that looks least like
// the gradients already in use.
function pickPreset(presetList, theme, usedStops) {
  const used = usedStops.map(gradientKeyColor);
  const candidates = presetList.filter((p) => p.theme === theme);

  let best = null;
  let bestDistance = -1;
  for (const preset of candidates.length > 0 ? candidates : presetList) {
    const color = gradientKeyColor(preset.stops);
    const distance = Math.min(
      ...used.map((other) => Math.hypot(...color.map((c, i) => c - other[i]))),
    );
    if (distance > bestDistance) {
      best = preset;
      bestDistance = distance;
    }
  }
  return best?.name ?? null;
}

// Filter expressions as a list of conditions, for the filter builder. The
// builder covers part of the filter language (see src/filter.rs): conditions
// joined by only `&&` or only `||`, with no parentheses or negation.

const FILTER_WORD = /^[\p{Alphabetic}\p{N}_]$/u;
const FILTER_SPACE = /^\p{White_Space}$/u;
const FILTER_NUMERIC = /^\p{N}$/u;
const FILTER_NUMBER = /^-?\d+(\.\d+)?$/;
const FILTER_BARE_WORD = /^[A-Za-z_][A-Za-z0-9_]*$/;

const FILTER_COMPARISONS = ["<=", ">=", "!=", "=", "<", ">"];

// The units a number can be in, for the properties whose unit is known. The
// first is the one it's stored in, and what a number without a unit is in.
// With each, how many of the stored unit it is. `filter.rs` has the same
// list, as `UNITS`.
const FILTER_UNITS = (() => {
  const kilometers = { km: 1, mi: 1.609344, m: 0.001, ft: 0.0003048 };
  const meters = { m: 1, ft: 0.3048, km: 1000, mi: 1609.344 };
  const kilometersPerHour = { kmh: 1, mph: 1.609344 };
  const seconds = { s: 1, min: 60, h: 3600 };
  return new Map([
    ["total_distance", kilometers],
    ["elevation_gain", meters],
    ["elevation_loss", meters],
    ["min_elevation", meters],
    ["max_elevation", meters],
    ["average_speed", kilometersPerHour],
    ["max_speed", kilometersPerHour],
    ["elapsed_time", seconds],
    ["moving_time", seconds],
  ]);
})();

// How a unit is shown, where that isn't how it's written in a filter
const unitLabel = (unit) => (unit === "kmh" ? "km/h" : unit);

const storedUnit = (key) => Object.keys(FILTER_UNITS.get(key) ?? {})[0] ?? null;

// The unit to show a property's numbers in, and to start a condition on it
// with: the first two are the metric and the imperial one. Null if its unit
// isn't known.
function preferredUnit(key) {
  const units = Object.keys(FILTER_UNITS.get(key) ?? {});
  if (units.length === 0) return null;
  if (units.includes("h")) return "h";
  return units[preferences.get("units") === "imperial" ? 1 : 0];
}

// Reads the same tokens as the server's parser, and throws on anything the
// server would reject or the builder can't show.
class FilterReader {
  constructor(text) {
    this.chars = Array.from(straightenQuotes(text));
    this.pos = 0;
  }

  get done() {
    this.skipSpace();
    return this.pos >= this.chars.length;
  }

  skipSpace() {
    while (FILTER_SPACE.test(this.chars[this.pos] ?? "")) this.pos++;
  }

  consume(str) {
    this.skipSpace();
    if (this.chars.slice(this.pos, this.pos + str.length).join("") !== str) {
      return false;
    }
    this.pos += str.length;
    return true;
  }

  expect(str) {
    if (!this.consume(str)) throw new Error(`expected ${str}`);
  }

  takeWhile(test) {
    const start = this.pos;
    while (this.pos < this.chars.length && test(this.chars[this.pos])) {
      this.pos++;
    }
    return this.chars.slice(start, this.pos).join("");
  }

  string() {
    this.skipSpace();
    const delim = this.chars[this.pos++];
    if (delim !== '"' && delim !== "'") throw new Error("expected string");
    let text = "";
    for (;;) {
      text += this.takeWhile((ch) => ch !== delim);
      if (this.pos++ >= this.chars.length) throw new Error("unterminated string");
      // Twice is one which is part of the string
      if (this.chars[this.pos] !== delim) return text;
      text += delim;
      this.pos++;
    }
  }

  value() {
    this.skipSpace();
    const ch = this.chars[this.pos];
    if (ch == null) throw new Error("expected value");

    if (ch === '"' || ch === "'") {
      return { kind: "string", text: this.string() };
    }

    if (FILTER_NUMERIC.test(ch) || ch === "-") {
      const text = this.takeWhile(
        (ch) => FILTER_NUMERIC.test(ch) || ch === "." || ch === "-",
      );
      if (!FILTER_NUMBER.test(text)) throw new Error("unsupported number");
      return { kind: "number", text };
    }

    const text = this.takeWhile((ch) => FILTER_WORD.test(ch));
    if (!text) throw new Error("expected value");
    return text === "true" || text === "false"
      ? { kind: "bool", text }
      : { kind: "string", text };
  }

  key() {
    const { kind, text } = this.value();
    if (kind !== "string" || !text) throw new Error("expected key");
    return text;
  }

  list() {
    this.expect("[");
    const items = [];
    while (this.pos < this.chars.length && this.chars[this.pos] !== "]") {
      items.push(this.value());
      if (!this.consume(",")) break;
    }
    this.expect("]");
    if (items.length === 0) throw new Error("empty list");
    return items;
  }

  condition() {
    if (this.consume("!")) {
      this.expect("(");
      this.expect("has?");
      const key = this.key();
      this.expect(")");
      return { key, op: "!has", value: "", kind: "string" };
    }

    if (this.consume("has?")) {
      return { key: this.key(), op: "has", value: "", kind: "string" };
    }

    const key = this.key();

    if (this.consume("in")) {
      const items = this.list();
      return { key, op: "in", value: formatFilterList(items), kind: "string" };
    }

    if (this.consume("like")) {
      const value = this.string();
      if (!value) throw new Error("empty pattern");
      return { key, op: "like", value, kind: "string" };
    }

    const op = FILTER_COMPARISONS.find((op) => this.consume(op));
    if (!op) throw new Error("unknown operator");

    const { kind, text } = this.value();
    if (!text) throw new Error("empty value");
    return { key, op, value: text, kind, unit: kind === "number" ? this.unit(key) : null };
  }

  // The unit after a number, or null without one
  unit(key) {
    this.skipSpace();
    const unit = this.takeWhile((ch) => FILTER_WORD.test(ch));
    if (!unit) return null;
    if (!Object.hasOwn(FILTER_UNITS.get(key) ?? {}, unit)) throw new Error("unknown unit");
    return unit;
  }
}

// The server refuses a filter with more terms than this. A condition is one
// term, except `!(has? key)` which is two.
const MAX_FILTER_TERMS = 32;

function filterTerms(rows) {
  return rows.reduce((terms, row) => terms + (row.op === "!has" ? 2 : 1), 0);
}

// `{ join, rows }` for a filter expression, or null if the builder can't
// show it. A row is `{ key, op, value, kind, unit }`. `value` is the text the
// builder shows: the plain value, or for `in` the list between the brackets
// as it's written in a filter. `unit` is what follows a number, if anything.
function parseFilterRows(text) {
  try {
    const reader = new FilterReader(text ?? "");
    const rows = [];
    let join = null;

    while (!reader.done) {
      if (rows.length > 0) {
        const op = ["&&", "||"].find((op) => reader.consume(op));
        if (!op || (join && join !== op)) return null;
        join = op;
      }
      rows.push(reader.condition());
    }

    if (filterTerms(rows) > MAX_FILTER_TERMS) return null;

    return { join: join ?? "&&", rows };
  } catch (_err) {
    return null;
  }
}

// A string in a filter holds the quote it's written in by doubling it
function quoteFilterString(text) {
  if (text.includes('"') && !text.includes("'")) return `'${text}'`;
  return `"${text.replaceAll('"', '""')}"`;
}

// The filter with the typographic quotes around its strings (`“a b”`) made
// plain, as `filter::straighten_quotes` does on the server. Inside a string
// they stay: they're part of what is looked for.
function straightenQuotes(filter) {
  const DOUBLE = '"“”„‟';
  const SINGLE = "'‘’‚‛";
  const chars = Array.from(filter);
  let out = "";
  for (let i = 0; i < chars.length; i++) {
    const open = chars[i];
    const kind = [DOUBLE, SINGLE].find((kind) => kind.includes(open));
    if (!kind) {
      out += open;
      continue;
    }
    const plain = kind[0];
    out += plain;
    for (i++; i < chars.length; i++) {
      const ch = chars[i];
      if (open === plain) {
        out += ch;
        if (ch === plain) break;
      } else if (
        kind.includes(ch) &&
        // Not the apostrophe of `‘Steve’s ride’`
        !(kind === SINGLE && /[\p{Alphabetic}\p{N}]/u.test(chars[i + 1] ?? ""))
      ) {
        out += plain;
        break;
      } else {
        out += ch === plain ? plain + plain : ch;
      }
    }
  }
  return out;
}

// What a filter asks for, however it's spaced and quoted: the same text for
// two which are the same conditions
function canonicalFilter(filter) {
  const parsed = parseFilterRows(filter);
  return parsed ? formatFilterRows(parsed) : filter.trim();
}

function formatFilterValue({ kind, text }) {
  if (kind === "number" && FILTER_NUMBER.test(text)) return text;
  if (kind === "bool" && (text === "true" || text === "false")) return text;

  // A bare `true` or `12` would be read back as a boolean or a number
  const bare =
    FILTER_BARE_WORD.test(text) && text !== "true" && text !== "false";
  return bare ? text : quoteFilterString(text);
}

function formatFilterList(items) {
  return items.map(formatFilterValue).join(", ");
}

// One condition as filter text, or null while the row is incomplete
function formatFilterRow({ key, op, value, kind, unit }) {
  if (!key) return null;
  const keyText = formatFilterValue({ kind: "string", text: key });

  switch (op) {
    case "has":
      return `has? ${keyText}`;
    case "!has":
      return `!(has? ${keyText})`;
    case "in": {
      let list = null;
      try {
        const reader = new FilterReader(`[${value}]`);
        list = formatFilterList(reader.list());
        if (!reader.done) return null;
      } catch (_err) {
        return null;
      }
      return list && `${keyText} in [${list}]`;
    }
    case "like": {
      const pattern = value ? quoteFilterString(value) : null;
      return pattern && `${keyText} like ${pattern}`;
    }
    default: {
      if (!FILTER_COMPARISONS.includes(op) || !value) return null;
      const valueText = formatFilterValue({ kind, text: value });
      const unitText = kind === "number" && Object.hasOwn(FILTER_UNITS.get(key) ?? {}, unit) ? unit : "";
      return valueText && `${keyText} ${op} ${valueText}${unitText}`;
    }
  }
}

function formatFilterRows({ join, rows }) {
  return rows
    .map(formatFilterRow)
    .filter((row) => row != null)
    .join(` ${join} `);
}

// What a value typed into the builder is: a number or boolean if it reads
// as one and the property has such values, otherwise a string.
function filterValueKind(text, types = []) {
  const allows = (type) => types.length === 0 || types.includes(type);
  if (FILTER_NUMBER.test(text) && allows("number")) return "number";
  if ((text === "true" || text === "false") && allows("bool")) return "bool";
  return "string";
}

// Answers about the properties are kept for as long as the page is open,
// so a dialog which was opened before has them at once. An upload which
// adds activities drops them (see `forgetPropertyAnswers`). An answer which
// failed isn't kept.
const propertyAnswers = { values: new Map(), summary: null };

function forgetPropertyAnswers() {
  propertyAnswers.values.clear();
  propertyAnswers.summary = null;
}

// Most common values of a property (see `/api/property-values`), or null
function fetchPropertyValues(key) {
  const kept = propertyAnswers.values;
  if (!kept.has(key)) {
    const answer = fetch(`/api/property-values?${encodeQueryString({ key })}`)
      .then((res) => (res.ok ? res.json() : null))
      .then((data) => (Array.isArray(data?.values) ? data : null))
      .catch(() => null);
    kept.set(key, answer);
    answer.then((data) => {
      if (data == null && kept.get(key) === answer) kept.delete(key);
    });
  }
  return kept.get(key);
}

// What each property holds (see `/api/property-summary`), or null
function fetchPropertySummary() {
  if (!propertyAnswers.summary) {
    const answer = fetch("/api/property-summary")
      .then((res) => (res.ok ? res.json() : null))
      // One entry per property. Anything else isn't an answer.
      .then((data) => (data && typeof data === "object" && !Array.isArray(data) ? data : null))
      .catch(() => null);
    propertyAnswers.summary = answer;
    answer.then((data) => {
      if (data == null && propertyAnswers.summary === answer) {
        propertyAnswers.summary = null;
      }
    });
  }
  return propertyAnswers.summary;
}

// A number as it can be typed into a filter, short enough for a hint
function hintNumber(value) {
  return String(
    Math.abs(value) >= 100 ? Math.round(value) : Number(value.toPrecision(3)),
  );
}

// "0.5 to 120" for the numbers of a property, or null if it has none. They
// are in `unit`, if the property has units.
function propertyRangeHint(summary, key, unit) {
  const { min, max } = summary ?? {};
  if (typeof min !== "number" || typeof max !== "number") return null;
  const scale = FILTER_UNITS.get(key)?.[unit] ?? 1;
  const [low, high] = [hintNumber(min / scale), hintNumber(max / scale)];
  return low === high ? low : `${low} to ${high}`;
}

// A line saying what a property holds: its most common values, most common
// first, and the range of its numbers, in the unit they're best read in.
function propertyValuesHint(summary, key) {
  const unit = preferredUnit(key);
  const scale = FILTER_UNITS.get(key)?.[unit] ?? 1;
  const values = Array.isArray(summary?.values) ? summary.values : [];
  const shown = values.map(({ value }) => {
    const text = unit && typeof value === "number" ? hintNumber(value / scale) : String(value);
    return text.length > 24 ? `${text.slice(0, 24)}...` : text;
  });
  if (summary?.distinct > shown.length) shown.push("...");

  const range = propertyRangeHint(summary, key, unit);
  return [shown.join(", "), range && unit ? `${range} ${unitLabel(unit)}` : range]
    .filter(Boolean)
    .join("; ");
}

const TRASH_ICON = `<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M2.5 4.5h11M6.5 4.5V3h3v1.5M4 4.5l.5 8.5h7l.5-8.5" /></svg>`;

const PENCIL_ICON = `<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M10.5 3l2.5 2.5L6 12.5l-3 .5.5-3z" /></svg>`;
const SHARE_ICON = `<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 15V2.5M7.5 7L12 2.5 16.5 7M7.5 11H4v10.5h16V11h-3.5" /></svg>`;
// One person: a layer which isn't shared
const PERSON_ICON = `<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="8" cy="5" r="2.5" /><path d="M3 13.5c0-2.8 2.2-4.5 5-4.5s5 1.7 5 4.5" /></svg>`;
const CLOSE_ICON = `<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><path d="M4 4l8 8M12 4l-8 8" /></svg>`;
const CHEVRON_ICON = `<svg viewBox="0 0 10 6" width="10" height="6" aria-hidden="true"><path d="M0 0l5 6 5-6z" fill="currentColor" /></svg>`;

// Dates as the server takes them: "2024-12-19". These helpers work on that
// text and on UTC dates, so the local time zone never moves a day.
const ISO_DATE = /^(\d{4})-(\d{2})-(\d{2})$/;

function parseIsoDate(text) {
  const match = ISO_DATE.exec(text ?? "");
  if (!match) return null;
  const [year, month, day] = match.slice(1).map(Number);
  const date = new Date(Date.UTC(year, month - 1, day));
  // The year is set apart, as years below 100 are otherwise taken as 19xx
  date.setUTCFullYear(year);
  const real =
    date.getUTCFullYear() === year &&
    date.getUTCMonth() === month - 1 &&
    date.getUTCDate() === day;
  return real ? date : null;
}

function formatIsoDate(date) {
  const pad = (value, length) => String(value).padStart(length, "0");
  return [
    pad(date.getUTCFullYear(), 4),
    pad(date.getUTCMonth() + 1, 2),
    pad(date.getUTCDate(), 2),
  ].join("-");
}

const isIsoDate = (text) => parseIsoDate(text) != null;

// The day `days` after an ISO date (before it, if negative), or null if
// either isn't a date which can be written with a four digit year.
function shiftIsoDate(text, days) {
  const date = parseIsoDate(text);
  if (!date) return null;
  date.setUTCDate(date.getUTCDate() + days);
  const shifted = formatIsoDate(date);
  return isIsoDate(shifted) ? shifted : null;
}

// When a day starts where the browser is, as the server takes it
// ("2026-12-20T05:00:00Z"), or null without a date. The server's own days
// are UTC, so it's asked for times.
function localDayStart(text) {
  const date = parseIsoDate(text);
  if (!date) return null;
  // Where a clock change skips midnight, this is the first moment of the day
  const start = new Date(2000, date.getUTCMonth(), date.getUTCDate());
  start.setFullYear(date.getUTCFullYear());
  // One a time zone puts outside the years the server takes
  const year = start.getUTCFullYear();
  if (!(year >= 0 && year <= 9999)) return null;
  return start.toISOString().replace(/\.\d+Z$/, "Z");
}

// The day a time is on where the browser is, as an ISO date, or null if it
// isn't a time.
function localDayOf(time) {
  const at = new Date(time);
  if (typeof time !== "string" || Number.isNaN(at.getTime())) return null;
  const day = new Date(Date.UTC(2000, at.getMonth(), at.getDate()));
  day.setUTCFullYear(at.getFullYear());
  const iso = formatIsoDate(day);
  return isIsoDate(iso) ? iso : null;
}

// The dates of one of the ranges in the list of them, as `{ after, before }`:
// the first day, and the day after the last one. Either is null where the
// range has no end. Returns null for "custom", whose dates are picked. Days
// are the browser's, and "Last 7 days" counts today.
function datesOfRange(range, now = new Date()) {
  const [year, month, day] = [now.getFullYear(), now.getMonth(), now.getDate()];
  const on = (...date) => formatIsoDate(new Date(Date.UTC(...date)));
  const days = { "7-days": 7, "30-days": 30, "90-days": 90 }[range];
  if (days) return { after: on(year, month, day - days + 1), before: null };
  switch (range) {
    case "all":
      return { after: null, before: null };
    case "12-months":
      return { after: on(year - 1, month, day + 1), before: null };
    case "this-year":
      return { after: on(year, 0, 1), before: null };
    case "last-year":
      return { after: on(year - 1, 0, 1), before: on(year, 0, 1) };
    default:
      return null;
  }
}

// A date as it might be typed: "2024-1-5", "2024/01/05". Returns it as
// "2024-01-05", or null if it isn't a date.
function normalizeDateText(text) {
  const match = /^\s*(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})\s*$/.exec(text ?? "");
  if (!match) return null;
  const iso = `${match[1]}-${match[2].padStart(2, "0")}-${match[3].padStart(2, "0")}`;
  return isIsoDate(iso) ? iso : null;
}

// A phone or tablet has a date picker of its own which suits it. Anything
// else gets the calendar below, where the days outside `min` and `max` can
// be told apart at a glance. "Phone or tablet" is a device whose main
// pointer is a finger.
const useOwnDatePicker = () =>
  !(window.matchMedia?.("(pointer: coarse)").matches ?? false);

// The first day of the week where the browser is set to: 0 for Sunday to 6
// for Saturday.
function firstWeekday() {
  try {
    const locale = new Intl.Locale(navigator.language);
    const info = locale.getWeekInfo?.() ?? locale.weekInfo;
    if (info?.firstDay) return info.firstDay % 7;
    return ["US", "CA", "MX", "JP", "IL", "BR", "AU"].includes(locale.maximize().region) ? 0 : 1;
  } catch (_err) {
    return 1;
  }
}

const CALENDAR_ICON = `<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2.5" y="3.5" width="11" height="10" rx="1.5" /><path d="M2.5 6.5h11M5.5 2v3M10.5 2v3" /></svg>`;
const PREVIOUS_ICON = `<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M10 3.5L5.5 8l4.5 4.5" /></svg>`;
const NEXT_ICON = `<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6 3.5L10.5 8 6 12.5" /></svg>`;

let datePickerId = 0;

// Turn a date `input` into a text box for a "YYYY-MM-DD" date, with a
// button which opens a calendar. The input keeps its id, its value, and its
// `min` and `max`, which are read each time the calendar opens: days
// outside them are shown but can't be picked. A date outside them can still
// be typed.
//
// The input fires "input" only when it holds a whole date or nothing, so
// the page never sees half of one. `empty` says which end of the range the
// calendar opens at while there is no date: "min" or "max".
//
// Returns the element which now holds the input, for the page to style.
function createDatePicker(input, { empty = "max" } = {}) {
  const { div, button, select, option, span } = createElement;
  const id = `date-picker-${datePickerId++}`;
  const label =
    document.querySelector(`label[for="${input.id}"]`)?.textContent.trim() || "Date";

  input.type = "text";
  input.placeholder = "YYYY-MM-DD";
  input.inputMode = "numeric";
  input.maxLength = 10;
  input.spellcheck = false;
  input.autocomplete = "off";

  const toggle = button({
    type: "button",
    class: "__toggle",
    "aria-label": `Choose ${label} from a calendar`,
    "aria-haspopup": "dialog",
    "aria-expanded": "false",
    "aria-controls": id,
  });
  toggle.innerHTML = CALENDAR_ICON;

  const popup = div({
    id,
    class: "__popup",
    role: "dialog",
    "aria-label": `${label} calendar`,
  });
  popup.hidden = true;

  const field = div({ class: "date-field" });
  input.replaceWith(field);
  field.append(input, toggle, popup);

  const monthNames = Array.from({ length: 12 }, (_unused, month) =>
    new Intl.DateTimeFormat(undefined, { month: "long", timeZone: "UTC" }).format(
      new Date(Date.UTC(2024, month, 1)),
    ),
  );
  const weekStart = firstWeekday();
  // 2024-09-01 was a Sunday
  const weekdayName = (day, width) =>
    new Intl.DateTimeFormat(undefined, { weekday: width, timeZone: "UTC" }).format(
      new Date(Date.UTC(2024, 8, 1 + day)),
    );
  const fullDate = new Intl.DateTimeFormat(undefined, {
    dateStyle: "full",
    timeZone: "UTC",
  });

  // What the calendar shows: a month, and the day in it which the arrow
  // keys move from
  let view = null;
  let limits = { min: null, max: null };

  const isOpen = () => !popup.hidden;
  const today = () => {
    const now = new Date();
    return new Date(Date.UTC(now.getFullYear(), now.getMonth(), now.getDate()));
  };
  const addDays = (date, days) => {
    const next = new Date(date);
    next.setUTCDate(next.getUTCDate() + days);
    return next;
  };
  // The same day in another month, or that month's last day if it's shorter
  const addMonths = (date, months) => {
    const next = new Date(date);
    next.setUTCDate(1);
    next.setUTCMonth(next.getUTCMonth() + months);
    const days = new Date(
      Date.UTC(next.getUTCFullYear(), next.getUTCMonth() + 1, 0),
    ).getUTCDate();
    next.setUTCDate(Math.min(date.getUTCDate(), days));
    return next;
  };
  const monthIndex = (date) => date.getUTCFullYear() * 12 + date.getUTCMonth();
  const inRange = (date) =>
    (!limits.min || date >= limits.min) && (!limits.max || date <= limits.max);
  const clampToRange = (date) =>
    limits.min && date < limits.min
      ? limits.min
      : limits.max && date > limits.max
        ? limits.max
        : date;

  const setValue = (text) => {
    input.value = text;
    input.removeAttribute("aria-invalid");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  };

  function render({ focusDay = false } = {}) {
    const year = view.getUTCFullYear();
    const month = view.getUTCMonth();
    const selected = normalizeDateText(input.value);
    const now = formatIsoDate(today());

    const first = new Date(Date.UTC(year, month, 1));
    first.setUTCFullYear(year);
    const daysInMonth = new Date(Date.UTC(year, month + 1, 0)).getUTCDate();
    const lead = (first.getUTCDay() - weekStart + 7) % 7;

    // Months past the range hold nothing to pick. Only the end which is
    // being walked toward counts: from a month outside the range (a date
    // typed in, or from an old link) the way back in stays open.
    const canGo = (months) => {
      const target = monthIndex(view) + months;
      return months < 0
        ? !limits.min || target >= monthIndex(limits.min)
        : !limits.max || target <= monthIndex(limits.max);
    };

    const step = (months, title, icon) => {
      const btn = button({
        type: "button",
        class: "__step",
        title,
        "aria-label": title,
        click: () => {
          view = addMonths(view, months);
          render();
          // The button is rebuilt with the rest. At the first or last
          // month there's nowhere further to go, and it can't hold focus.
          const rebuilt = popup.querySelector(`.__step[title="${title}"]:not(:disabled)`);
          if (rebuilt) rebuilt.focus({ preventScroll: true });
          else focusViewDay();
        },
      });
      btn.innerHTML = icon;
      btn.disabled = !canGo(months);
      return btn;
    };

    const monthSelect = select(
      { "aria-label": "Month" },
      monthNames.map((name, index) => {
        const item = option({ value: index }, name);
        const at = year * 12 + index;
        item.disabled =
          (limits.min != null && at < monthIndex(limits.min)) ||
          (limits.max != null && at > monthIndex(limits.max));
        return item;
      }),
    );
    monthSelect.value = month;
    monthSelect.addEventListener("input", () => {
      view = clampToRange(addMonths(view, +monthSelect.value - month));
      render();
      popup.querySelector('select[aria-label="Month"]')?.focus();
    });

    const firstYear = limits.min?.getUTCFullYear() ?? Math.min(year, today().getUTCFullYear()) - 10;
    const lastYear = limits.max?.getUTCFullYear() ?? Math.max(year, today().getUTCFullYear()) + 1;
    const years = [];
    for (let y = Math.min(firstYear, year); y <= Math.max(lastYear, year); y++) years.push(y);
    const yearSelect = select(
      { "aria-label": "Year" },
      years.map((y) => option({ value: y }, String(y))),
    );
    yearSelect.value = year;
    yearSelect.addEventListener("input", () => {
      view = clampToRange(addMonths(view, (+yearSelect.value - year) * 12));
      render();
      popup.querySelector('select[aria-label="Year"]')?.focus();
    });

    const weekdays = Array.from({ length: 7 }, (_unused, i) => {
      const day = (weekStart + i) % 7;
      return span({ role: "columnheader", title: weekdayName(day, "long") }, weekdayName(day, "narrow"));
    });

    const cells = Array.from({ length: lead }, () => span({ class: "__blank" }));
    for (let day = 1; day <= daysInMonth; day++) {
      const date = new Date(first);
      date.setUTCDate(day);
      const iso = formatIsoDate(date);
      const allowed = inRange(date);
      const classes = [
        "__day",
        iso === selected ? "--selected" : "",
        iso === now ? "--today" : "",
      ];

      const cell = button(
        {
          type: "button",
          class: classes.join(" ").trim(),
          "data-date": iso,
          "aria-label": fullDate.format(date) + (allowed ? "" : ", outside the dates with activities"),
          tabindex: day === view.getUTCDate() ? 0 : -1,
          click: () => {
            if (!allowed) return;
            setValue(iso);
            close({ focus: true });
          },
        },
        String(day),
      );
      // Not `disabled`, so the arrow keys can still cross these days
      if (!allowed) cell.setAttribute("aria-disabled", "true");
      if (iso === selected) cell.setAttribute("aria-pressed", "true");
      cells.push(cell);
    }

    popup.replaceChildren(
      div({ class: "__header" }, [
        step(-1, "Previous month", PREVIOUS_ICON),
        monthSelect,
        yearSelect,
        step(1, "Next month", NEXT_ICON),
      ]),
      div({ class: "__weekdays", role: "row" }, weekdays),
      div({ class: "__days" }, cells),
      div({ class: "__footer" }, [
        button(
          {
            type: "button",
            class: "__clear small-button",
            click: () => {
              setValue("");
              close({ focus: true });
            },
          },
          "Clear",
        ),
      ]),
    );

    if (focusDay) focusViewDay();
  }

  // Without scrolling: a scroll closes the calendar
  function focusViewDay() {
    popup.querySelector('.__day[tabindex="0"]')?.focus({ preventScroll: true });
  }

  // The panel scrolls and clips what is in it, so the calendar is
  // laid over the page from where the field is, and stays in the window
  function place() {
    const rect = field.getBoundingClientRect();
    const { offsetWidth: width, offsetHeight: height } = popup;
    const below = window.innerHeight - rect.bottom;
    const up = below < height + 8 && rect.top > below;
    const left = Math.max(8, Math.min(rect.left, window.innerWidth - width - 8));
    popup.style.left = `${left}px`;
    popup.style.top = up
      ? `${Math.max(8, rect.top - height - 4)}px`
      : `${Math.min(rect.bottom + 4, Math.max(8, window.innerHeight - height - 8))}px`;
  }

  const outside = (ev) => {
    if (!field.contains(ev.target)) close();
  };
  const moved = (ev) => {
    if (!popup.contains(ev.target)) close();
  };
  // It was placed for the window as it was. (A resize comes from the
  // window, which `contains` can't be asked about.)
  const resized = () => close();

  function open({ focusDay = false } = {}) {
    limits = {
      min: parseIsoDate(input.min),
      max: parseIsoDate(input.max === "9999-12-31" ? "" : input.max),
    };
    const value = parseIsoDate(normalizeDateText(input.value));
    view =
      value ??
      (limits[empty] ? new Date(limits[empty]) : clampToRange(today()));

    if (!isOpen()) {
      document.addEventListener("pointerdown", outside, true);
      document.addEventListener("scroll", moved, true);
      window.addEventListener("resize", resized);
    }
    popup.hidden = false;
    toggle.setAttribute("aria-expanded", "true");
    // Placed before anything in it takes focus, so the browser doesn't
    // scroll to where it was first laid out
    render();
    place();
    if (focusDay) focusViewDay();
  }

  function close({ focus = false } = {}) {
    if (!isOpen()) return;
    document.removeEventListener("pointerdown", outside, true);
    document.removeEventListener("scroll", moved, true);
    window.removeEventListener("resize", resized);
    const hadFocus = popup.contains(document.activeElement);
    popup.hidden = true;
    toggle.setAttribute("aria-expanded", "false");
    if (focus || hadFocus) input.focus();
  }

  toggle.addEventListener("click", (ev) => {
    // The second click of a double click would close what the first opened
    if (ev.detail > 1) return;
    if (isOpen()) close({ focus: true });
    else open({ focusDay: true });
  });

  popup.addEventListener("keydown", (ev) => {
    if (ev.key === "Escape") {
      ev.preventDefault();
      ev.stopPropagation();
      return close({ focus: true });
    }
    if (!ev.target.classList?.contains("__day")) return;

    const moves = {
      ArrowLeft: (date) => addDays(date, -1),
      ArrowRight: (date) => addDays(date, 1),
      ArrowUp: (date) => addDays(date, -7),
      ArrowDown: (date) => addDays(date, 7),
      PageUp: (date) => addMonths(date, ev.shiftKey ? -12 : -1),
      PageDown: (date) => addMonths(date, ev.shiftKey ? 12 : 1),
      Home: (date) => addDays(date, -((date.getUTCDay() - weekStart + 7) % 7)),
      End: (date) => addDays(date, 6 - ((date.getUTCDay() - weekStart + 7) % 7)),
    };
    const move = moves[ev.key];
    if (!move) return;
    ev.preventDefault();

    const from = parseIsoDate(ev.target.dataset.date);
    const to = move(from);
    // Year 0 and year 10000 can't be written as a date
    if (to.getUTCFullYear() < 1 || to.getUTCFullYear() > 9999) return;
    view = to;
    render({ focusDay: true });
  });

  // Leaving the field by Tab closes the calendar, from the calendar or
  // from the date box
  field.addEventListener("focusout", (ev) => {
    if (isOpen() && ev.relatedTarget && !field.contains(ev.relatedTarget)) close();
  });

  input.addEventListener("keydown", (ev) => {
    if (ev.key === "ArrowDown" && !isOpen()) {
      ev.preventDefault();
      open({ focusDay: true });
    } else if (ev.key === "Escape" && isOpen()) {
      ev.preventDefault();
      close();
    } else if (ev.key === "Enter") {
      commitText();
    }
  });

  // Half a date isn't one. The page hears of the text only once it's a
  // whole date, or empty. This listener is added before the page's own, and
  // listeners run in the order they were added.
  input.addEventListener("input", (ev) => {
    input.removeAttribute("aria-invalid");
    if (input.value !== "" && !isIsoDate(input.value)) ev.stopImmediatePropagation();
    else if (isOpen()) open();
  });

  // Text which reads as a date is put in the form the server takes. Text
  // which doesn't is marked, and left for the person to correct.
  function commitText() {
    const text = input.value;
    if (text.trim() === "") {
      if (text !== "") setValue("");
      return;
    }
    const iso = normalizeDateText(text);
    if (iso == null) return input.setAttribute("aria-invalid", "true");
    if (iso !== text) setValue(iso);
  }
  input.addEventListener("change", commitText);

  return field;
}

let comboboxId = 0;

// Nobody reads further down a list than this: they type
const COMBOBOX_MAX = 25;

// A text box with a list of values to pick from: type anything, or open the
// list and choose. Typing narrows the list to the values which hold the
// text.
//
// `setItems(items)` gives the list its values, as strings. It shows the first
// COMBOBOX_MAX which hold the text, and says how many more there are.
// `unlisted` is how many values there are besides `items`.
// `setItems(null, { note })` shows a line of text in their place (eg: while
// they load). With neither there is no list, and no arrow to open it.
// `segment`, if given, says which part of the text is being typed, as
// `[start, end]`: the list is narrowed by that part, and a value which is
// picked takes its place. `format` turns a picked value into text.
// `onEnter`, if given, is called for Enter when no value in the list is
// marked: the text is as the user wants it.
function createCombobox({ label, onInput, onEnter, segment, format = (value) => value }) {
  const { div, input, button, ul, li } = createElement;
  const listId = `combobox-${comboboxId++}`;

  const box = input({
    role: "combobox",
    "aria-label": label,
    "aria-autocomplete": "list",
    "aria-expanded": "false",
    "aria-controls": listId,
    autocomplete: "off",
  });
  const toggle = button({
    type: "button",
    class: "__toggle",
    tabindex: -1,
    "aria-label": `Show values for ${label}`,
  });
  toggle.innerHTML = CHEVRON_ICON;
  const list = ul({ id: listId, role: "listbox", class: "__list" });
  list.hidden = true;
  const element = div({ class: "combobox" }, [box, toggle, list]);

  let items = [];
  let hasItems = false;
  let note = null;
  let unlisted = 0;
  let narrowed = false;
  let active = -1;

  const typed = () => {
    const [start, end] = segment?.(box.value) ?? [0, box.value.length];
    return { start, end, text: box.value.slice(start, end).trim() };
  };

  const isOpen = () => !list.hidden;

  // `index` wraps around the list. -1 is no option.
  const setActive = (index) => {
    const options = [...list.querySelectorAll("[role=option]")];
    active =
      index === -1 || options.length === 0
        ? -1
        : (index + options.length) % options.length;
    options.forEach((option, i) => {
      option.setAttribute("aria-selected", i === active);
    });
    const current = options[active];
    current
      ? box.setAttribute("aria-activedescendant", current.id)
      : box.removeAttribute("aria-activedescendant");
    current?.scrollIntoView({ block: "nearest" });
  };

  const pick = (value) => {
    const { start, end } = typed();
    const before = box.value.slice(0, start);
    const after = box.value.slice(end);
    // Keep the space after a comma which the value is typed behind
    const gap = before && !/\s$/.test(before) ? " " : "";
    box.value = before + gap + format(value) + after;
    close();
    onInput();
  };

  const render = () => {
    const needle = narrowed ? typed().text.toLowerCase() : "";
    const shown = items.filter((item) => item.toLowerCase().includes(needle));

    const line = (text) => li({ class: "__note", role: "presentation" }, text);
    const rows =
      !hasItems
        ? [line(note)]
        : shown.length === 0
          ? [line(items.length === 0 ? "No values to list" : "No listed values match")]
          : shown.slice(0, COMBOBOX_MAX).map((item, i) =>
              li(
                {
                  id: `${listId}-${i}`,
                  role: "option",
                  title: item,
                  click: () => pick(item),
                },
                item,
              ),
            );
    const more = Math.max(0, shown.length - COMBOBOX_MAX) + (needle ? 0 : unlisted);
    const count = (n) => new Intl.NumberFormat().format(n);
    if (hasItems && more > 0) {
      rows.push(line(`${count(more)} more. Type to ${needle ? "narrow the list further" : "search them"}.`));
    } else if (hasItems && needle && unlisted > 0) {
      rows.push(line(`Only the ${count(items.length)} most common values are searched.`));
    }
    list.replaceChildren(...rows);
    setActive(-1);
  };

  // The dialog scrolls and clips what is in it, so the list is laid over
  // the page from where the box is, and stays within the window
  const place = () => {
    const rect = element.getBoundingClientRect();
    const below = window.innerHeight - rect.bottom;
    const above = rect.top;
    const up = below < 160 && above > below;
    list.style.left = `${rect.left}px`;
    list.style.width = `${rect.width}px`;
    list.style.maxHeight = `${Math.max(64, Math.min(240, (up ? above : below) - 8))}px`;
    list.style.top = up ? "" : `${rect.bottom + 2}px`;
    list.style.bottom = up ? `${window.innerHeight - rect.top + 2}px` : "";
  };

  // The list is placed once, when it opens. Anything which moves the box
  // closes it.
  // (A resize comes from the window, which `contains` can't be asked
  // about.)
  const moved = (ev) => {
    if (!(ev.target instanceof Node) || !list.contains(ev.target)) close();
  };

  const open = (narrow) => {
    if (toggle.hidden) return;
    narrowed = narrow;
    if (!isOpen()) {
      window.addEventListener("resize", moved);
      document.addEventListener("scroll", moved, true);
    }
    list.hidden = false;
    box.setAttribute("aria-expanded", "true");
    render();
    place();
  };

  function close() {
    window.removeEventListener("resize", moved);
    document.removeEventListener("scroll", moved, true);
    list.hidden = true;
    box.setAttribute("aria-expanded", "false");
    box.removeAttribute("aria-activedescendant");
    active = -1;
  }

  box.addEventListener("input", () => {
    open(true);
    onInput();
  });
  box.addEventListener("keydown", (ev) => {
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp") {
      ev.preventDefault();
      const step = ev.key === "ArrowDown" ? 1 : -1;
      if (!isOpen()) open(false);
      if (!isOpen()) return;
      // From no option, down goes to the first and up to the last
      const count = list.querySelectorAll("[role=option]").length;
      if (count > 0) {
        // -1 is "no option" to `setActive`, so wrap here
        const from = active === -1 ? (step === 1 ? -1 : count) : active;
        setActive((from + step + count) % count);
      }
    } else if (ev.key === "Enter" && isOpen() && active !== -1) {
      ev.preventDefault();
      list.querySelectorAll("[role=option]")[active]?.click();
    } else if (ev.key === "Enter" && onEnter) {
      ev.preventDefault();
      close();
      onEnter();
    } else if (ev.key === "Escape" && isOpen()) {
      // Close the list, and leave the dialog open
      ev.preventDefault();
      ev.stopPropagation();
      close();
    }
  });
  box.addEventListener("blur", () => close());
  // A press on the list or the arrow would otherwise take focus from the
  // box, which closes the list before the click arrives
  for (const node of [list, toggle]) {
    node.addEventListener("mousedown", (ev) => ev.preventDefault());
  }
  toggle.addEventListener("click", () => {
    if (isOpen()) return close();
    box.focus();
    open(false);
  });
  return {
    element,
    input: box,
    setItems(values, more = {}) {
      items = values ?? [];
      hasItems = values != null;
      note = more.note ?? null;
      unlisted = more.unlisted ?? 0;
      // Nothing to offer and nothing to say: no arrow
      toggle.hidden = values == null && note == null;
      if (toggle.hidden) close();
      else if (isOpen()) render();
    },
  };
}

function iconButton(title, svg, click) {
  const btn = createElement.button({
    type: "button",
    class: "icon-button",
    title,
    "aria-label": title,
    click,
  });
  btn.innerHTML = svg;
  return btn;
}

// A preset's name as it's shown (eg: "blue-red" is Blue/Red, and
// "viridis-light" is Viridis (Light))
const presetLabel = (name) =>
  name
    .replace(/-light$/, " (Light)")
    .replace(/(^|-)(.)/g, (_, sep, ch) => (sep && "/") + ch.toUpperCase());

// A <select> of the gradient presets, grouped by the kind of map each
// suits, with an entry for a gradient which is none of them. "blue-red" is
// listed as Blue/Red, and "viridis-light" as Viridis (Light).
function createPresetSelect(presetList, attrs = {}) {
  const { select, option, optgroup } = createElement;
  const labels = { dark: "Dark maps", light: "Light maps" };

  return select(attrs, [
    option({ value: "custom", disabled: "", hidden: "" }, "Custom"),
    ...Object.entries(labels).map(([theme, label]) =>
      optgroup(
        { label, "data-theme": theme },
        presetList
          .filter((preset) => preset.theme === theme)
          .map((preset) =>
            option({ value: preset.name }, presetLabel(preset.name)),
          ),
      ),
    ),
  ]);
}

// The window a layer is edited in: its name, its gradient, and its filter,
// which can be typed or put together from a list of conditions. The edits
// are a draft. `onSave` gets `{ name, filter, color, gradient }` when Save is
// pressed, and Cancel (or Escape) leaves the layer as it was.
//
//   fixed       the layer of every activity: it has no name or filter to edit
//   isNew       a layer which isn't in the list yet, so Save is on from the start
//   onDuplicate gets `{ name, filter, color, gradient }` for a new layer
//               started from this one, once this window has closed. null
//               leaves the button out.
//   properties  what there is to filter on (`ACTIVITY_PROPERTIES`)
//   presetList  the gradient presets
//   themeColor  the preset a layer with no gradient of its own is drawn in
//   check(filter)  a promise of `{ count, warning }` for a filter: how many
//               activities it selects, or what the server says is wrong with it
//   onRemove    if given, the window has a button which closes it and calls this
//   saved       whether the layer is kept in the database, if that is for
//               this page to say: true or false. null leaves the choice out.
//               `onSave` gets the choice as its second argument.
function createLayerEditor(
  layer,
  {
    fixed = false,
    isNew = false,
    properties,
    presetList,
    themeColor,
    check,
    onSave,
    onRemove = null,
    onDuplicate = null,
    removeDetail = null,
    saved = null,
    onlyHere = false,
    onUnlock = null,
  },
) {
  const { div, p, span, label, input, textarea, select, option, button } = createElement;
  const presets = Object.fromEntries(presetList.map((preset) => [preset.name, preset.stops]));

  const draft = {
    name: fixed ? layer.name : (layer.name ?? ""),
    filter: layer.filter ?? "",
    color: layer.color ?? null,
    gradient: layer.gradient ?? null,
    saved,
  };
  // A filter which is only spelled in another way is no change
  const state = () => JSON.stringify({ ...draft, filter: canonicalFilter(draft.filter) });
  let original = state();
  const dirty = () => isNew || state() !== original;
  // Set once the window is made
  let showTitle = () => {};

  const saveButton = button({ type: "button", class: "__button --primary" }, "Save");
  const removeButton = onRemove
    ? button({ type: "button", class: "__button --danger" }, "Remove layer")
    : null;
  const duplicateButton = onDuplicate
    ? button(
        {
          type: "button",
          class: "__button --aside",
          title: "New layer with this gradient and filter",
        },
        "Duplicate",
      )
    : null;

  // Save is off while the server is asked about the filter
  let saving = false;
  const changed = () => {
    saveButton.disabled = saving || !dirty();
  };

  // Name

  const nameInput = input({
    id: "layer-name",
    maxlength: LAYER_NAME_MAX,
    autocomplete: "off",
    placeholder: defaultLayerName(draft.filter),
  });
  nameInput.value = draft.name;
  nameInput.addEventListener("input", () => {
    draft.name = nameInput.value.trim();
    changed();
  });
  nameInput.addEventListener("keydown", (ev) => {
    if (ev.key !== "Enter") return;
    ev.preventDefault();
    save();
  });

  // Kept in the database, or only in this browser

  // Shared (kept in the database, for everyone) or local (kept in this
  // browser). Whoever can write chooses, for a new layer and for one which
  // is there: that is also how a local layer becomes a shared one.
  const sharedRadio = input({ id: "layer-shared", type: "radio", name: "layer-sharing" });
  const localRadio = input({ id: "layer-local", type: "radio", name: "layer-sharing" });
  for (const radio of [sharedRadio, localRadio]) {
    radio.addEventListener("change", () => {
      draft.saved = sharedRadio.checked;
      changed();
    });
  }
  // Who can't write is told that the layer is a local one, and how that's
  // changed if a passphrase does it. Unlocked from here, the row becomes
  // the choice.
  const unlockLink = onUnlock
    ? span({ class: "small-button", role: "button", tabindex: 0 }, "Unlock to share it")
    : null;
  const unlock = () =>
    onUnlock((saved) => {
      const was = dirty();
      onlyHere = false;
      draft.saved = saved;
      // Unlocking is no change to the layer
      if (!was) original = state();
      showSaved();
      showTitle();
      changed();
      if (saved != null) (saved ? sharedRadio : localRadio).focus();
    });
  unlockLink?.addEventListener("click", unlock);
  unlockLink?.addEventListener("keydown", (ev) => {
    if (ev.key !== "Enter" && ev.key !== " ") return;
    ev.preventDefault();
    unlock();
  });
  const savedRow = div({ class: "form-row --sharing" });
  const showSaved = () => {
    sharedRadio.checked = draft.saved === true;
    localRadio.checked = draft.saved === false;
    savedRow.hidden = draft.saved == null && !onlyHere;
    if (draft.saved != null) {
      return savedRow.replaceChildren(
        span({ class: "__label", id: "layer-sharing-label" }, "Sharing"),
        div({ class: "__sharing", role: "radiogroup", "aria-labelledby": "layer-sharing-label" }, [
          label({ class: "__check" }, [
            sharedRadio,
            span({}, [createElement.b({}, "Shared"), ": stored on the server, for everyone"]),
          ]),
          label({ class: "__check" }, [
            localRadio,
            span({}, [createElement.b({}, "Local"), ": stored in this browser only"]),
          ]),
        ]),
      );
    }
    const icon = span({ class: "__icon" });
    icon.innerHTML = PERSON_ICON;
    savedRow.replaceChildren(
      // Not a label: there is nothing here to set
      span({ class: "__label" }, "Sharing"),
      div({ class: "__only-here", id: "layer-only-here" }, [
        icon,
        span({}, [createElement.b({}, "Local"), ": stored in this browser only."]),
        unlockLink,
      ]),
    );
  };
  showSaved();

  // Gradient

  const stopsOf = () => draft.gradient ?? presets[draft.color ?? themeColor];
  const presetSelect = createPresetSelect(presetList, { id: "layer-gradient" });
  const showPreset = () => {
    presetSelect.value = draft.gradient ? "custom" : (draft.color ?? themeColor);
  };
  const gradientNode = div({});
  const gradientEditor = new GradientEditor(gradientNode, (gradient) => {
    // The editor reports what it was handed, a moment later
    if (gradient === stopsOf()) return;
    draft.gradient = gradient;
    draft.color = null;
    showPreset();
    changed();
  });
  gradientEditor.setValue(stopsOf());
  showPreset();
  presetSelect.addEventListener("change", () => {
    draft.color = presetSelect.value;
    draft.gradient = null;
    gradientEditor.setValue(stopsOf());
    changed();
  });

  // Filter: the text, and the same thing as a list of conditions. An edit
  // to either one rewrites the other. `model` is null for a filter the list
  // can't show.

  const filterBox = textarea({
    id: "layer-filter",
    placeholder: "eg: elevation_gain > 1000",
    spellcheck: "false",
    autocapitalize: "off",
  });
  filterBox.value = draft.filter;
  let model = parseFilterRows(draft.filter);

  const countText = span({ class: "__draft-count" }, "• • •");
  const warning = div({ class: "__warning", role: "status" });
  let checkRequest = 0;
  const updateCount = async () => {
    const request = ++checkRequest;
    // Longer than the server takes: said here, without asking it
    const answer =
      draft.filter.length > LAYER_FILTER_MAX
        ? { warning: `This filter is too long: ${draft.filter.length} characters (the limit is ${LAYER_FILTER_MAX}).` }
        : await check(draft.filter || null);
    // A slow answer for an older draft
    if (request !== checkRequest) return answer;
    countText.textContent = answer.count ?? "• • •";
    warning.textContent = answer.warning ?? "";
    return answer;
  };
  const updateCountLater = debounce(updateCount);

  const filterChanged = () => {
    draft.filter = straightenQuotes(filterBox.value.trim());
    nameInput.placeholder = defaultLayerName(draft.filter);
    changed();
    // What was said about the filter as it was
    checkRequest++;
    countText.textContent = "• • •";
    warning.textContent = "";
    updateCountLater();
  };

  const emptyRow = () => ({ key: "", op: "=", value: "", kind: "string", unit: null });

  // Filled in once the server answers. The builder works without it.
  let summary = null;
  const summaryLoaded = fetchPropertySummary().then((loaded) => {
    summary = loaded;
  });
  const summaryOf = (key) =>
    summary && Object.hasOwn(summary, key) ? summary[key] : null;

  const operators = [
    ["=", "is"],
    ["!=", "is not"],
    ["<", "<"],
    ["<=", "<="],
    [">", ">"],
    [">=", ">="],
    ["in", "is one of"],
    ["like", "is like"],
    ["has", "is set"],
    ["!has", "is not set"],
  ];
  const placeholders = { in: 'a, "b c"', like: "Morning%" };

  // A change made in the list of conditions
  const apply = () => {
    filterBox.value = formatFilterRows(model);
    filterChanged();
  };

  const joinSelect = select({ id: "filter-join" }, [
    option({ value: "&&" }, "All conditions"),
    option({ value: "||" }, "Any condition"),
  ]);
  joinSelect.addEventListener("input", () => {
    model.join = joinSelect.value;
    apply();
  });
  const joinRow = div({ class: "form-row" }, [
    label({ for: "filter-join" }, "Match"),
    joinSelect,
  ]);

  const rowList = div({ class: "__rows" });

  function renderRow(row) {
    const keys = Object.keys(properties).sort((a, b) => a.localeCompare(b));
    if (row.key && !keys.includes(row.key)) keys.unshift(row.key);

    const keySelect = select({ "aria-label": "Property" }, [
      option({ value: "", disabled: "", hidden: "" }, "Property"),
      ...keys.map((key) => option({ value: key }, key)),
    ]);
    keySelect.value = row.key;

    const opSelect = select(
      { "aria-label": "Comparison" },
      operators.map(([value, text]) => option({ value }, text)),
    );
    opSelect.value = row.op;

    const types = () => properties[row.key]?.types ?? [];

    // A list takes several values: the one being typed is the part after
    // the last comma, and a picked value is written as the list needs it
    const combobox = createCombobox({
      label: "Value",
      onInput: () => {
        // A unit typed after the number is picked in the list of them
        const typed = /^(.*?\d)\s*([a-z]+)$/.exec(valueInput.value);
        const known = typed && takesUnit() && Object.hasOwn(FILTER_UNITS.get(row.key), typed[2]);
        row.value = known ? typed[1] : valueInput.value;
        row.unit = known ? typed[2] : pickedUnit;
        showUnit();
        row.kind = filterValueKind(row.value, types());
        apply();
      },
      // The value is as it's wanted, so the layer is too
      onEnter: () => save(),
      segment: (text) =>
        row.op === "in" ? [text.lastIndexOf(",") + 1, text.length] : [0, text.length],
      format: (value) =>
        row.op === "in"
          ? formatFilterValue({ kind: "string", text: value })
          : value,
    });
    const valueInput = combobox.input;
    valueInput.value = row.value;

    // What the number is in, for a property whose unit is known. A filter
    // which doesn't say has the stored unit, and is left as it's written
    // until another is picked.
    const takesUnit = () => FILTER_UNITS.has(row.key) && FILTER_COMPARISONS.includes(row.op);
    let pickedUnit = row.unit;
    const unitSelect = select({ "aria-label": "Unit", class: "__unit" });
    const valueCell = div({ class: "__value" }, [combobox.element, unitSelect]);
    const showUnit = () => {
      const units = Object.keys(FILTER_UNITS.get(row.key) ?? {});
      unitSelect.replaceChildren(
        ...units.map((unit) => option({ value: unit }, unitLabel(unit))),
      );
      unitSelect.value = row.unit ?? storedUnit(row.key) ?? "";
      unitSelect.style.display = takesUnit() ? "" : "none";
    };
    unitSelect.addEventListener("input", () => {
      row.unit = pickedUnit = unitSelect.value;
      updateValueInput();
      apply();
    });
    valueInput.addEventListener("change", () => {
      pickedUnit = row.unit;
      if (valueInput.value !== row.value) valueInput.value = row.value;
      updateValueInput();
    });

    // The placeholder shows the form a list or pattern takes, or else the
    // range of the property's numbers
    const updateValueInput = () => {
      valueCell.style.display =
        row.op === "has" || row.op === "!has" ? "none" : "";
      showUnit();
      valueInput.placeholder =
        placeholders[row.op] ??
        propertyRangeHint(summaryOf(row.key), row.key, unitSelect.value) ??
        "";
    };
    summaryLoaded.then(() => updateValueInput());

    // Offer the property's values, most common first. A property with
    // only numbers has its range in the placeholder instead.
    const updateValues = async () => {
      const key = row.key;
      if (!key || !types().some((type) => type !== "number")) {
        return combobox.setItems(null);
      }

      combobox.setItems(null, { note: "Loading values..." });
      const known = await fetchPropertyValues(key);
      if (row.key !== key) return;
      if (!known) return combobox.setItems(null, { note: "The values couldn't be loaded" });
      combobox.setItems(
        known.values
          .filter(({ value }) => typeof value !== "number")
          .map(({ value }) => String(value)),
        { unlisted: Math.max(0, (known.distinct ?? 0) - known.values.length) },
      );
    };

    keySelect.addEventListener("input", () => {
      const changed = keySelect.value !== row.key;
      const first = !row.key;
      row.key = keySelect.value;
      if (changed) {
        // The value was the old property's (eg: "cycling" under
        // total_distance), so it goes
        row.value = "";
        valueInput.value = "";
        row.unit = pickedUnit = preferredUnit(row.key);
        // And a comparison the new property's values can't take becomes
        // the one a new condition on it starts with
        const kinds = types();
        const numeric = kinds.length > 0 && kinds.every((type) => type === "number");
        const ordered = ["<", "<=", ">", ">="].includes(row.op);
        // Equal to one exact number is rarely what's wanted
        if (numeric && (row.op === "like" || (first && row.op === "="))) row.op = ">=";
        else if (kinds.length > 0 && !kinds.includes("number") && ordered) row.op = "=";
        opSelect.value = row.op;
      }
      if (FILTER_COMPARISONS.includes(row.op)) {
        row.kind = filterValueKind(row.value, types());
      }
      updateValueInput();
      updateValues();
      apply();
    });
    opSelect.addEventListener("input", () => {
      const previous = row.op;
      row.op = opSelect.value;
      // "is not set" counts as two terms, and may not fit
      if (filterTerms(model.rows) > MAX_FILTER_TERMS) {
        row.op = previous;
        opSelect.value = previous;
        return;
      }
      if (FILTER_COMPARISONS.includes(row.op)) {
        row.kind = filterValueKind(row.value, types());
      }
      updateValueInput();
      apply();
    });
    updateValueInput();
    updateValues();

    return div({ class: "__row" }, [
      keySelect,
      opSelect,
      valueCell,
      iconButton("Remove condition", TRASH_ICON, () => {
        const index = model.rows.indexOf(row);
        model.rows = model.rows.filter((r) => r !== row);
        render();
        apply();
        // The button went away with its row
        const buttons = rowList.querySelectorAll(".icon-button");
        (model.rows.some((r) => r.key)
          ? buttons[Math.min(index, buttons.length - 1)]
          : rowList.querySelector("select")
        )?.focus();
      }),
    ]);
  }

  const nothing = p(
    {},
    "Nothing to filter on yet. Properties come from imported activities.",
  );

  const unshowable = p(
    { class: "__unshowable" },
    "This filter can't be shown as conditions. Edit it in the box.",
  );

  function render() {
    const empty = Object.keys(properties).length === 0;
    // There is always a condition to fill in. An empty one adds nothing to
    // the filter.
    if (model?.rows.length === 0 && !empty) model.rows.push(emptyRow());
    const rows = model?.rows ?? [];
    if (model) joinSelect.value = model.join;
    joinRow.style.display = rows.length > 1 ? "" : "none";
    rowList.replaceChildren(...rows.map(renderRow));
    nothing.style.display = empty && rows.length === 0 && model ? "" : "none";
    rowList.style.display = rows.length > 0 ? "" : "none";
    addLink.style.display = rows.length > 0 ? "" : "none";
    unshowable.style.display = model == null ? "" : "none";
  }

  const addLink = span(
    {
      class: "small-button",
      role: "button",
      tabindex: 0,
      click: () => {
        // Leave room for the new row to become `!(has? key)`.
        if (filterTerms(model.rows) + 2 > MAX_FILTER_TERMS) return;
        model.rows.push(emptyRow());
        render();
      },
    },
    "Add condition",
  );

  // Typing in the box. The conditions follow once the text reads as some.
  filterBox.addEventListener("input", () => {
    model = parseFilterRows(filterBox.value);
    render();
    filterChanged();
  });
  // Once it's typed or pasted: show it as it's kept
  filterBox.addEventListener("change", () => {
    const plain = straightenQuotes(filterBox.value);
    if (plain !== filterBox.value) filterBox.value = plain;
  });

  render();

  const propertiesLink = span(
    {
      class: "small-button",
      role: "button",
      tabindex: 0,
      click: () => createPropertyModal(properties),
    },
    "Filterable properties",
  );

  // Save asks the server about the filter first, so that a filter it
  // can't read is put right here and not found out from an empty map
  async function save() {
    if (saving || saveButton.disabled) return;
    saving = true;
    changed();
    let answer;
    try {
      answer = fixed ? {} : await updateCount();
    } finally {
      saving = false;
      changed();
    }
    // Closed while the server was answering (Escape, Cancel): not saved
    if (!modal.open) return;
    if (answer.warning) return filterBox.focus();
    modal.close();
    onSave(
      {
        name: fixed ? layer.name : draft.name || defaultLayerName(draft.filter),
        filter: draft.filter || null,
        color: draft.color,
        gradient: draft.gradient,
      },
      draft.saved,
    );
  }

  const gradientRow = div({ class: "form-row" }, [
    label({ for: "layer-gradient" }, "Gradient"),
    presetSelect,
    gradientNode,
  ]);

  const body = fixed
    ? div({ class: "layer-editor settings" }, [
        p({ class: "__about" }, "Every activity in the chosen dates. This layer can't be removed."),
        gradientRow,
        savedRow,
      ])
    : div({ class: "layer-editor settings" }, [
        div({ class: "form-row" }, [label({ for: "layer-name" }, "Name"), nameInput]),
        gradientRow,
        savedRow,
        div({ class: "form-row --top" }, [
          label({ for: "layer-filter" }, "Filter"),
          filterBox,
          div({ class: "activity-count-row" }, [
            span({}, [countText, " activities"]),
            propertiesLink,
          ]),
          warning,
          div({ class: "filter-builder" }, [
            joinRow,
            rowList,
            nothing,
            unshowable,
            div({ class: "__add" }, addLink),
          ]),
        ]),
      ]);

  if (!fixed) updateCount();
  changed();
  // A layer which can only be a local one is called that
  const title = () => {
    if (fixed) return layer.name;
    const kind = onlyHere ? "local layer" : "layer";
    return `${isNew ? "Add" : "Edit"} ${kind}`;
  };
  const modal = createModal(
    title(),
    body,
    // Remove at the far end, and Duplicate beside it
    [duplicateButton, removeButton].filter(Boolean),
    // A click beside the window doesn't throw edits away. Cancel and
    // Escape do, as they're asked for.
    { primary: saveButton, closeLabel: "Cancel", keepOnBackdrop: () => dirty() },
  );
  showTitle = () => (modal.querySelector(".__header").textContent = title());
  modal.addEventListener("close", () => gradientEditor.destroy());
  saveButton.addEventListener("click", () => save());
  // The copy starts from what this window shows, edits and all. This layer
  // is left as it was: the edits go with the copy.
  duplicateButton?.addEventListener("click", () => {
    const copy = {
      name: `${draft.name || defaultLayerName(draft.filter)} copy`,
      filter: draft.filter || null,
      color: draft.color,
      gradient: draft.gradient,
    };
    modal.close();
    onDuplicate(copy);
  });
  removeButton?.addEventListener("click", () =>
    createConfirmModal(layer.name, removeDetail, () => {
      modal.close();
      onRemove();
    }),
  );
  return modal;
}

// What a new layer's filter can be started from, besides an empty one: the
// values of these properties. `words` is for values which are names of our
// own. Gear is `equipment` in what rubitrack-export writes.
const TYPE_STARTERS = { keys: ["activity_type"], words: true };
const GEAR_STARTERS = { keys: ["activity_gear", "equipment"] };
// How many of each are listed at most
const STARTERS_MAX = 100;

// And what is longer or higher than this. A ride of 100 km and one of 100
// miles are both something to look for, whichever unit is in use.
const effortStarters = () => [
  { label: "Over 100 km", key: "total_distance", value: "100", unit: "km" },
  { label: "Over 100 mi", key: "total_distance", value: "100", unit: "mi" },
  { label: "Over 4 hours", key: "moving_time", value: "4", unit: "h" },
  preferences.get("units") === "imperial"
    ? { label: "Over 3,000 ft of climbing", key: "elevation_gain", value: "3000", unit: "ft" }
    : { label: "Over 1,000 m of climbing", key: "elevation_gain", value: "1000", unit: "m" },
];

// List what a new layer can be started from. `onFilter` gets the filter to
// start it with, or null for an empty one, and a name for the layer, which can
// be empty. `onGpx` is for GPX files to view,
// which are layers too. With `full`, there are as many heatmap layers as
// there may be.
async function createAddLayerModal({ onFilter, onGpx, full = false, title = "Add layer" }) {
  const { div, button, details, summary } = createElement;
  const fmt = new Intl.NumberFormat();

  const row = (children, act, attrs = {}) =>
    button(
      {
        type: "button",
        class: "__row",
        ...attrs,
        click: () => {
          modal.close();
          act();
        },
      },
      children,
    );
  const start = (name, about, act) =>
    row([div({ class: "__start" }, name), div({ class: "__about" }, about)], act, {
      class: "__row --start",
    });

  // `choices` are `{ label, title, count, filter, name }`. A layer with no
  // `name` is named for its filter. `last` are listed after the others.
  const group = (label, choices, last = []) => {
    if (choices.length + last.length === 0) return null;
    const choiceRow = ({ label, title, count, filter, name = "" }) =>
      row(
        [
          div({ class: "__value", title }, label),
          div({ class: "__count" }, count == null ? "" : fmt.format(count)),
        ],
        () => onFilter(filter, name),
      );
    // With one `name`, the browser closes the one that was open. That moves
    // this one up, so it's kept in sight.
    const toggle = ({ target }) => target.open && target.firstChild.scrollIntoView({ block: "nearest" });
    return details({ class: "__group", name: "premade", "aria-label": label, toggle }, [
      summary({ class: "__label" }, label),
      div({ class: "__body" }, [
        ...choices.slice(0, STARTERS_MAX).map(choiceRow),
        ...last.map(choiceRow),
        ...(choices.length > STARTERS_MAX
          ? [div({ class: "__row" }, `Only the ${STARTERS_MAX} most common are listed.`)]
          : []),
      ]),
    ]);
  };

  // One choice for each value, whichever of the properties has it
  const ofProperties = async ({ keys, words }) => {
    const found = new Map();
    for (const key of keys) {
      if (!(key in globalThis.ACTIVITY_PROPERTIES)) continue;
      const known = await fetchPropertyValues(key);
      for (const { value, count } of known?.values ?? []) {
        if (typeof value !== "string" || !value) continue;
        const choice = found.get(value) ?? { count: 0, keys: [] };
        found.set(value, choice);
        choice.count += count;
        choice.keys.push(key);
      }
    }
    return [...found]
      .map(([value, { count, keys }]) => ({
        label: words ? valueWords(value) : value,
        title: `${keys.join(", ")}: ${value}`,
        count,
        filter: formatFilterRows({
          join: "||",
          rows: keys.map((key) => ({ key, op: "=", value, kind: "string" })),
        }),
        // A type's layer is named for its filter, which says the same
        name: words ? "" : value,
      }))
      .sort((a, b) => b.count - a.count);
  };

  // Filters of our own, those which find anything. One whose count can't be
  // had is offered without it.
  const counted = async (choices) => {
    const known = choices.filter(({ key }) => key in globalThis.ACTIVITY_PROPERTIES);
    const all = await Promise.all(
      known.map(async ({ label, filter }) => {
        let count = null;
        try {
          const res = await fetch(`/api/activity-count?${encodeQueryString({ filter })}`);
          if (res.ok) count = await res.json();
        } catch (_err) {
          // As said above
        }
        return { label, title: filter, count, filter, name: label };
      }),
    );
    return all.filter(({ count }) => count !== 0);
  };

  const groups = [];
  if (!full) {
    const [types, virtual, gear, effort] = await Promise.all([
      ofProperties(TYPE_STARTERS),
      // A property beside the type: a virtual ride is in both
      counted([{ label: "Virtual or indoor", key: "virtual", filter: "virtual = true" }]),
      ofProperties(GEAR_STARTERS),
      counted(
        effortStarters().map((starter) => ({
          ...starter,
          filter: formatFilterRow({ ...starter, op: ">", kind: "number" }),
        })),
      ),
    ]);
    groups.push(
      ...[
        group("Activity type", types, virtual),
        group("Gear", gear),
        group("Distance and time", effort),
      ].filter(Boolean),
    );
    if (groups.length > 0) groups[0].open = true;
  }

  const modal = createModal(
    title,
    div({ class: "property-table --pick" }, [
      div({ class: "__section" }, [
        div({ class: "__header __row" }, "Start from"),
        div({ class: "__body" }, [
          full
            ? div({ class: "__row" }, "Heatmap layer limit reached.")
            : start("Empty filter", "Shows all activities", () => onFilter(null, "")),
          start("GPX file...", "Show files without importing them", onGpx),
        ]),
      ]),
      groups.length > 0
        ? div({ class: "__section" }, [
            div({ class: "__header __row" }, [div({}, "Premade filters"), div({}, "Count")]),
            ...groups,
          ])
        : [],
    ]),
  );
  modal.classList.add("--medium");
}

// The window which hands one layer to another program: JOSM, iD, or
// anything which takes a tile URL.
//
//   tileUrl    the layer's tile URL, to show and copy
//   josm()     sends the layer to JOSM. A promise of null, or of what went wrong.
//   idHref()   the address which opens iD with the layer, as it is just now
//   idWarning  why iD can't be opened from here (it couldn't load the
//              tiles), or null. With it, the button is off and says why.
function createUseLayerModal(name, { tileUrl, josm, idHref, idWarning }) {
  const { div, p, a, button, code } = createElement;

  const message = div({ class: "__message", role: "status" });
  const say = (text) => (message.textContent = text ?? "");
  // Show `text` on a button for a moment. Its own label is remembered
  // once, so that a second click meanwhile doesn't put `text` back.
  const labels = new Map();
  const flash = (node, text) => {
    if (!labels.has(node)) labels.set(node, { label: node.textContent });
    const kept = labels.get(node);
    clearTimeout(kept.timer);
    node.textContent = text;
    kept.timer = setTimeout(() => {
      node.textContent = kept.label;
      labels.delete(node);
    }, 1500);
  };

  const josmButton = button({ type: "button", class: "__action" }, "Add to JOSM");
  // Not `disabled` while it waits: that would take focus off the button
  let sending = false;
  josmButton.addEventListener("click", async () => {
    if (sending) return;
    sending = true;
    josmButton.setAttribute("aria-disabled", "true");
    say(null);
    const problem = await josm();
    sending = false;
    josmButton.removeAttribute("aria-disabled");
    problem ? say(problem) : flash(josmButton, "Sent!");
  });

  // A link, so it can also be opened in a tab of the user's choosing.
  // Where iD couldn't load the tiles, it's a button which does nothing.
  const idLink = idWarning
    ? button({ type: "button", class: "__action", "aria-disabled": "true" }, "Open in iD")
    : a({ class: "__action", target: "_blank", rel: "noopener", href: idHref() }, "Open in iD");
  if (!idWarning) {
    for (const type of ["pointerdown", "focus", "click"]) {
      idLink.addEventListener(type, () => (idLink.href = idHref()));
    }
    idLink.addEventListener("click", () => say(null));
  }

  const copyButton = button({ type: "button", class: "__action" }, "Copy tile URL");
  copyButton.addEventListener("click", async () => {
    say(null);
    try {
      // No clipboard access on plain http, other than localhost
      await navigator.clipboard.writeText(tileUrl);
    } catch (_err) {
      // The browser refused, so show the URL to copy
      window.prompt("Tile URL", tileUrl);
      return;
    }
    flash(copyButton, "Copied!");
  });

  return createModal(
    `Use “${name}” in Another Program`,
    div({ class: "use-layer" }, [
      div({ class: "__item" }, [
        josmButton,
        p(
          {},
          "Adds this layer to JOSM as background imagery, without moving JOSM's map. JOSM must be running on this computer with remote control on.",
        ),
      ]),
      div({ class: "__item" }, [
        idLink,
        p(
          {},
          idWarning ??
            "Opens iD on openstreetmap.org at this view, with this layer as the background.",
        ),
      ]),
      div({ class: "__item" }, [
        copyButton,
        p({}, ["Tile URL for other programs: ", code({}, tileUrl)]),
      ]),
      message,
    ]),
  );
}

function layerHelpContent() {
  return unsafeHTML`<div class="help-content">
    <p>
      A layer is one heatmap, with its own filter and gradient. Several
      layers can be shown at once, for example cycling in one gradient and
      walking in another. <b>All activities</b> is a layer with no
      filter, always in the list.
    </p>

    <p>
      <b>Add layer</b> creates a new layer, either from an
      <b>Empty filter</b> or from one of the premade filters. Its gradient, filter, and name can be edited before it's saved,
      or at any time after. There can be up to ${MAX_LAYERS} heatmap layers
      besides <b>All activities</b>.
    </p>

    <p>
      <b>GPX file...</b> layers can also be added to view a GPX file
      along with the heatmap. They're only shown in this browser, and are gone
      when the page is reloaded.
    </p>

    <p>
      The layers are listed in the order they're drawn, first on top, and can
      be reordered, hidden, or edited (and removed). <b>Duplicate</b>, in
      the window a layer is edited in, starts a new layer with the same
      gradient and filter (eg: for another bike in another color).
    </p>

    <p>
      A layer is either shared or local. A <b>shared</b> layer is stored in
      the server's database, and everyone who opens the Web UI gets it,
      hidden until they show it (other than <b>All activities</b>). A
      <b>local</b> layer, marked with one person ${PERSON_ICON}, is stored
      in this browser's local storage, and isn't there in another browser or
      on another computer.
    </p>

    <p>
      ${
        writeAccess.mode === "passphrase"
          ? "The lock button at the top of the panel asks for the server's passphrase, and stays unlocked until the tab is closed or the lock button is clicked again. While locked, the button says <b>Add local layer</b>: new layers are local, and shared layers can be hidden and moved for this browser but not changed. Once unlocked, it says <b>Add layer</b>, and <b>Sharing</b> in the window a layer is edited in chooses between <b>Shared</b> and <b>Local</b>. To share a local layer, unlock, edit it, and choose <b>Shared</b>."
          : writeAccess.mode === "open"
            ? "<b>Sharing</b>, in the window a layer is edited in, chooses between <b>Shared</b> and <b>Local</b>. A new layer starts as shared. To share a local layer, edit it and choose <b>Shared</b>."
            : "This server doesn't accept changes from the Web UI, so the button says <b>Add local layer</b>: new layers are local, and shared layers can be hidden and moved for this browser, but not changed or removed."
      }
    </p>

    <p>
      Whether a layer is hidden is stored in each browser's local storage. So
      is layer order once a browser has the layers; reordering shared layers
      with write access saves the default order for new visitors.
    </p>

    <p>
      <b>Dates</b> changes the range for all heatmap layers. The end
      date itself isn't included.
    </p>

    <p>
      <b>Zoom to visible layers</b> moves the map to fit all the layers
      currently shown.
    </p>

    <p>
      <b>Copy link</b>,
      ${globalThis.RENDER_ENABLED ? `under the share button ${SHARE_ICON}` : `the button ${SHARE_ICON}`}
      at the top of the panel, copies a link which opens the map at the
      current location. It doesn't carry the layers.
    </p>

    <p>
      <b>Starting view</b>, in the settings, chooses whether the Web UI
      opens where the map was left or on all of the activities.
    </p>

    <p>
      The layers, the dates, the basemap, and where the map was left are stored
      in the browser's local storage for use on each visit.
    </p>
  </div>`;
}
