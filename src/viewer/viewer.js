// Written by `induction export --viewer`. This file is part of a viewer for
// an induction heatmap. Induction is free software under the
// GNU General Public License, version 3 or later.
// Source: https://github.com/c0nsumer/induction
//
// Shows a PMTiles archive of heatmap tiles over a basemap. The archive is
// the file named in the page's `induction-archive` meta tag, in the same
// directory as the page. It is read with HTTP range requests, so the page
// has to come from a web server which answers those.

(() => {
  const HEATMAP = "heatmap";

  // Basemaps of the induction web UI, by the names `export --basemap`
  // takes. One with no style is a plain background.
  const OPENFREEMAP = "https://tiles.openfreemap.org/styles/";
  const carto = (name) =>
    `https://basemaps.cartocdn.com/gl/${name}-gl-style/style.json`;
  const BASEMAPS = {
    dark: { label: "Dark", theme: "dark", style: `${OPENFREEMAP}dark` },
    "dark-no-labels": {
      label: "Dark (No Labels)",
      theme: "dark",
      style: carto("dark-matter-nolabels"),
    },
    "dark-blank": { label: "Dark (Blank)", theme: "dark" },
    fiord: { label: "Fiord", theme: "dark", style: `${OPENFREEMAP}fiord` },
    light: { label: "Light", theme: "light", style: `${OPENFREEMAP}positron` },
    "light-no-labels": {
      label: "Light (No Labels)",
      theme: "light",
      style: carto("positron-nolabels"),
    },
    "light-blank": { label: "Light (Blank)", theme: "light" },
    bright: { label: "Bright", theme: "light", style: `${OPENFREEMAP}bright` },
  };
  const GROUPS = [
    ["Dark", "dark"],
    ["Light", "light"],
  ];

  // The credit at the bottom of the map, before the basemap's own
  const CREDITS = [
    '<a href="https://github.com/c0nsumer/induction" target="_blank" rel="noopener" title="Made with Induction, which is free software under the GNU General Public License, version 3 or later. This links to its source code.">Induction</a>',
    '<a href="https://maplibre.org/" target="_blank" rel="noopener">MapLibre</a>',
  ];
  // A blank basemap, and what's used when another can't be loaded
  const PLAIN = { dark: "#000", light: "#fff" };

  const nodes = {
    problem: document.getElementById("problem"),
    status: document.getElementById("status"),
  };

  const archiveName =
    document.querySelector('meta[name="induction-archive"]')?.content ?? "";
  const archiveUrl = new URL(encodeURIComponent(archiveName), document.baseURI)
    .href;

  function showProblem(text) {
    nodes.problem.textContent = text;
    nodes.problem.hidden = false;
  }

  // The page opens on the basemap the export names: the heatmap's colors
  // are fixed, and suit a dark map or a light one. An archive which names
  // none follows the device. Another choice is kept in the URL beside the
  // map's position, so a link shows the same map.
  const darkQuery = window.matchMedia("(prefers-color-scheme: dark)");
  let exportBasemap = null;
  const defaultBasemap = () =>
    exportBasemap ?? (darkQuery.matches ? "dark" : "light");

  function basemapInUrl() {
    const match = /(?:^#|&)basemap=([a-z-]+)(?:&|$)/.exec(location.hash);
    return match && Object.hasOwn(BASEMAPS, match[1]) ? match[1] : "";
  }

  function setBasemapInUrl(choice) {
    const parts = location.hash
      .replace(/^#/, "")
      .split("&")
      .filter((part) => part && !part.startsWith("basemap="));
    if (choice) parts.push(`basemap=${choice}`);

    const hash = parts.length > 0 ? `#${parts.join("&")}` : "";
    history.replaceState(
      history.state,
      "",
      location.pathname + location.search + hash,
    );
  }

  // MapLibre keeps the map's position in the URL as `map=zoom/lat/lon`, and
  // stops with an error at a latitude there is no such place for. Take a
  // position like that out of the URL before MapLibre reads it.
  function dropBadPosition() {
    const parts = location.hash.replace(/^#/, "").split("&");
    const kept = parts.filter((part) => {
      if (!part.startsWith("map=")) return true;
      const numbers = part.slice(4).split("/").map(Number);
      return (
        numbers.length >= 3 &&
        numbers.every(Number.isFinite) &&
        Math.abs(numbers[1]) <= 90
      );
    });
    if (kept.length === parts.length) return;

    const hash = kept.length > 0 ? `#${kept.join("&")}` : "";
    history.replaceState(
      history.state,
      "",
      location.pathname + location.search + hash,
    );
  }

  dropBadPosition();
  // Before the map listens for the same thing
  window.addEventListener("hashchange", dropBadPosition);

  const currentBasemap = () => basemapInUrl() || defaultBasemap();

  document.documentElement.dataset.theme = BASEMAPS[currentBasemap()].theme;

  // A file dropped on the page by accident doesn't replace it
  for (const type of ["dragover", "drop"]) {
    window.addEventListener(type, (ev) => ev.preventDefault());
  }

  // Why the archive can't be read, in words for whoever is looking at the
  // page. Null if the server sends the part of the file it is asked for.
  async function diagnose() {
    if (location.protocol === "file:") {
      return "This page was opened as a file, so it can't load the heatmap. Open it from a web server instead.";
    }

    let response;
    try {
      response = await fetch(archiveUrl, {
        headers: { Range: "bytes=0-0" },
        cache: "no-store",
      });
    } catch (_err) {
      return `The heatmap (${archiveName}) couldn't be loaded. Check the connection, then reload the page.`;
    }
    // Only the status matters
    response.body?.cancel().catch(() => {});

    if (response.status === 206) return null;
    if (response.status === 200) {
      return "This web server doesn't answer HTTP range requests, which the heatmap needs. The page has to be served by one that does.";
    }
    if (response.status === 404) {
      return `The heatmap (${archiveName}) isn't on the web server beside this page.`;
    }
    return `The heatmap (${archiveName}) couldn't be loaded. The web server answered with status ${response.status}.`;
  }

  // A PNG of one transparent pixel
  const clearTile = () =>
    Uint8Array.from(
      atob(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAC0lEQVR42mNgAAIAAAUAAen63NgAAAAASUVORK5CYII=",
      ),
      (ch) => ch.charCodeAt(0),
    );

  const UNREADABLE = `The heatmap (${archiveName}) couldn't be read. It may not be a PMTiles archive.`;

  async function openArchive() {
    if (location.protocol === "file:") throw new Error("opened as a file");

    const protocol = new pmtiles.Protocol();
    // The archive only has the tiles with something in them. For the
    // others the library answers with no data, which this version of
    // MapLibre waits on for good. Give it a clear tile instead.
    maplibregl.addProtocol("pmtiles", async (params, abortController) => {
      const response = await protocol.tile(params, abortController);
      return response.data == null ? { data: clearTile() } : response;
    });

    // Shared with the protocol, so the header is fetched once
    const archive = new pmtiles.PMTiles(archiveUrl);
    protocol.add(archive);

    const header = await archive.getHeader();
    const metadata = (await archive.getMetadata().catch(() => null)) ?? {};
    return { header, metadata };
  }

  const text = (value) =>
    typeof value === "string" && value.trim() !== "" ? value.trim() : null;

  // MapLibre puts a source's attribution in the page as HTML
  const escapeHtml = (value) =>
    value.replace(
      /[&<>"']/g,
      (ch) =>
        ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[
          ch
        ],
    );

  // The area the archive covers as [[west, south], [east, north]], or null
  // if its header doesn't say
  function archiveBounds({ minLon, minLat, maxLon, maxLat }) {
    const usable =
      [minLon, minLat, maxLon, maxLat].every(Number.isFinite) &&
      minLon < maxLon &&
      minLat < maxLat &&
      Math.abs(minLon) <= 180 &&
      Math.abs(maxLon) <= 180;
    if (!usable) return null;

    // The map can't show the poles
    const lat = (value) => Math.min(85, Math.max(-85, value));
    return [
      [minLon, lat(minLat)],
      [maxLon, lat(maxLat)],
    ];
  }

  function plainStyle(theme) {
    return {
      version: 8,
      sources: {},
      layers: [
        {
          id: "background",
          type: "background",
          paint: { "background-color": PLAIN[theme] },
        },
      ],
    };
  }

  function el(tag, props = {}, children = []) {
    const node = Object.assign(document.createElement(tag), props);
    node.append(...children);
    return node;
  }

  // The button at the top right which opens the list of basemaps. The
  // heatmap's name and description are at the top of the list.
  class BasemapControl {
    constructor({ name, description, onPick }) {
      this.name = name;
      this.description = description;
      this.onPick = onPick;
      this.inputs = new Map();
    }

    onAdd() {
      const ns = "http://www.w3.org/2000/svg";
      const svg = document.createElementNS(ns, "svg");
      const attrs = {
        viewBox: "0 0 24 24",
        width: 20,
        height: 20,
        fill: "none",
        stroke: "currentColor",
        "stroke-width": 1.75,
        "stroke-linecap": "round",
        "stroke-linejoin": "round",
        "aria-hidden": "true",
      };
      for (const [key, value] of Object.entries(attrs)) {
        svg.setAttribute(key, value);
      }
      for (const d of [
        "m12 3 9 5-9 5-9-5 9-5Z",
        "m3 12.5 9 5 9-5",
        "m3 17 9 5 9-5",
      ]) {
        const path = document.createElementNS(ns, "path");
        path.setAttribute("d", d);
        svg.append(path);
      }

      this.button = el("button", { type: "button", title: "Basemap" }, [svg]);
      this.button.setAttribute("aria-label", "Basemap");
      this.button.setAttribute("aria-expanded", "false");
      this.button.setAttribute("aria-controls", "basemap-menu");
      this.button.addEventListener("click", () => this.toggle());

      this.menu = el("div", { id: "basemap-menu", hidden: true });
      // Text from the archive only ever becomes a text node
      if (this.name) {
        this.menu.append(el("p", { className: "__name", textContent: this.name }));
      }
      if (this.description) {
        this.menu.append(
          el("p", { className: "__description", textContent: this.description }),
        );
      }
      for (const [title, theme] of GROUPS) {
        const group = el("fieldset", {}, [el("legend", { textContent: title })]);
        for (const [id, basemap] of Object.entries(BASEMAPS)) {
          if (basemap.theme !== theme) continue;
          const input = el("input", { type: "radio", name: "basemap", value: id });
          input.addEventListener("change", () => this.onPick(id));
          this.inputs.set(id, input);
          group.append(el("label", {}, [input, basemap.label]));
        }
        this.menu.append(group);
      }

      this.outside = (ev) => {
        if (!this.container.contains(ev.target)) this.toggle(false);
      };
      this.escape = (ev) => {
        if (ev.key !== "Escape" || this.menu.hidden) return;
        this.toggle(false);
        this.button.focus();
      };
      document.addEventListener("pointerdown", this.outside);
      document.addEventListener("keydown", this.escape);

      this.container = el("div", { className: "maplibregl-ctrl basemap-control" }, [
        el("div", { className: "maplibregl-ctrl-group" }, [this.button]),
        this.menu,
      ]);
      return this.container;
    }

    onRemove() {
      document.removeEventListener("pointerdown", this.outside);
      document.removeEventListener("keydown", this.escape);
      this.container.remove();
    }

    toggle(open = this.menu.hidden) {
      this.menu.hidden = !open;
      this.button.setAttribute("aria-expanded", String(open));
      if (open) this.inputs.get(this.shown)?.focus();
    }

    // Mark the basemap which is on the map
    show(id) {
      this.shown = id;
      for (const [key, input] of this.inputs) input.checked = key === id;
    }
  }

  async function start() {
    if (typeof maplibregl === "undefined" || typeof pmtiles === "undefined") {
      showProblem(
        "The map couldn't be loaded. Check the connection, then reload the page.",
      );
      return;
    }

    let archive = null;
    try {
      archive = await openArchive();
    } catch (_err) {
      showProblem((await diagnose()) ?? UNREADABLE);
    }

    const { header, metadata } = archive ?? { header: null, metadata: {} };

    const name = text(metadata.name);
    if (name) document.title = name;
    const description = text(metadata.description);

    const named = text(metadata.basemap);
    if (named && Object.hasOwn(BASEMAPS, named)) exportBasemap = named;

    const bounds = header ? archiveBounds(header) : null;

    let shown = currentBasemap();
    document.documentElement.dataset.theme = BASEMAPS[shown].theme;
    const styleOf = (id) =>
      BASEMAPS[id].style ?? plainStyle(BASEMAPS[id].theme);

    let map;
    try {
      map = new maplibregl.Map({
        container: "map",
        style: styleOf(shown),
        center: [0, 0],
        zoom: 1,
        // The position in the URL, when there is one, wins over the bounds
        hash: "map",
        attributionControl: { customAttribution: CREDITS },
        ...(bounds
          ? {
              bounds,
              fitBoundsOptions: { padding: 24, maxZoom: header.maxZoom + 1 },
            }
          : {}),
      });
    } catch (err) {
      showProblem(
        /webgl/i.test(err.message)
          ? "The map can't be drawn, as WebGL isn't available in this browser. Check that graphics (hardware) acceleration is on in the browser's settings, then reload the page."
          : "The map couldn't be started. Reload the page to try again.",
      );
      throw err;
    }

    // A basemap which can't be loaded (eg: its provider is down) is done
    // without, and the page says so.
    const basemap = new Basemap(map, {
      style: styleOf(shown),
      plain: () => plainStyle(BASEMAPS[shown].theme),
      isOurs: (id) => id === HEATMAP,
      onProblem: (problem) => {
        nodes.status.textContent = problem ? "The basemap can't be loaded." : "";
        nodes.status.hidden = !problem;
      },
    });

    const picker = new BasemapControl({
      name,
      description,
      onPick: (choice) => {
        // The one the page opens on needs no place in the URL
        setBasemapInUrl(choice === defaultBasemap() ? "" : choice);
        applyBasemap();
      },
    });
    map.addControl(picker, "top-right");
    picker.show(shown);
    map.addControl(new maplibregl.NavigationControl(), "top-right");
    map.addControl(
      new maplibregl.GeolocateControl({
        positionOptions: { enableHighAccuracy: true },
        trackUserLocation: true,
      }),
      "top-right",
    );

    // How large a tile is drawn, given how large its image is. A 1024
    // pixel tile is a sharper 512 one on a screen with the pixels to show
    // it. On another screen it would be drawn at half size and its lines
    // would fade, so there it is drawn as it is.
    const sharp = window.devicePixelRatio >= 1.5;
    const tileSize =
      { 256: 256, 1024: sharp ? 512 : 1024 }[metadata.tile_size] ?? 512;
    const attribution = text(metadata.attribution);

    function addHeatmap() {
      if (!header) return;

      try {
        if (!map.getSource(HEATMAP)) {
          map.addSource(HEATMAP, {
            type: "raster",
            tiles: [`pmtiles://${archiveUrl}/{z}/{x}/{y}`],
            tileSize,
            minzoom: header.minZoom,
            // Past this the map enlarges the deepest tiles
            maxzoom: header.maxZoom,
            ...(bounds ? { bounds: bounds.flat() } : {}),
            ...(attribution ? { attribution: escapeHtml(attribution) } : {}),
          });
        }
        if (!map.getLayer(HEATMAP)) {
          map.addLayer({ id: HEATMAP, type: "raster", source: HEATMAP });
        }
      } catch (_err) {
        // The style is still loading and can't be changed yet. "styledata"
        // calls this again when it's ready.
      }
    }

    // Changing the basemap drops the heatmap along with the old style
    map.on("styledata", addHeatmap);

    function applyBasemap() {
      const id = currentBasemap();
      const { theme } = BASEMAPS[id];
      picker.show(id);
      document.documentElement.dataset.theme = theme;
      if (id === shown) return;

      shown = id;
      basemap.show(styleOf(id));
    }

    // Only an archive which names no basemap follows the device
    darkQuery.addEventListener("change", applyBasemap);
    // The URL was edited, or is an earlier one from the browser's history
    window.addEventListener("hashchange", applyBasemap);

    let diagnosed = false;
    map.on("error", (ev) => {
      // A tile of the heatmap couldn't be read. That is worth a message if
      // the server is the reason, which the first tile to fail tells.
      if (ev.sourceId !== HEATMAP || diagnosed) return;
      diagnosed = true;
      diagnose().then((problem) => problem && showProblem(problem));
    });
  }

  start();
})();
