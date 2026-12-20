// View GPX files on a MapLibre map, as lines. Each file has map layers of
// its own, so the page can put a file above or below its other layers.
//
// The files are read in the browser. Nothing is uploaded or stored: reload
// the page and they are gone. This file needs a MapLibre map and nothing
// else, so it can be used on any page that has one.
//
//   const overlay = new GpxOverlay(map, options);
//
// Options, all optional:
//   maxFileBytes   largest file to open, also the most a .gpx.gz may unpack to
//   maxPoints      most points to show, over all files
//   maxFiles       most files to show
//   lineColor, casingColor   for files which have no color of their own
//   listFiles      false leaves the files out of `overlay.element`, for a
//                  page which lists them itself (default: true)
//   onChange(overlay)   called after files, colors, or messages change
//   onLayers(overlay)   called after map layers were added, each at the
//                       top of the map: the time to put them in order
//
// Methods and properties:
//   overlay.browse()         Ask for files with the browser's file picker.
//   overlay.addFiles(files)  Read File objects, draw them, and move the map
//                            to them. A file with the name of one already
//                            shown replaces it. Returns a promise of
//                            { added: [id], errors: [{ name, message }] }.
//   overlay.remove(id)       Take one file off the map.
//   overlay.clear()          Take every file off the map.
//   overlay.fit(id)          Move the map to one file, or to all with no id.
//   overlay.setColor(id, color)   Draw one file in `color` ("#rrggbb"),
//                            or in the overlay's own color again with null.
//   overlay.setShown(id, shown)   Hide one file, or show it again.
//   overlay.setName(id, name)     Call one file something else.
//   overlay.layerIds(id)     The file's map layers, lowest first. They are
//                            to be kept together.
//   overlay.firstLayerId     The lowest map layer of all the files, for
//                            putting another under them.
//   overlay.bounds(ids)      [west, south, east, north] of those files, or
//                            of all which are shown; null with none.
//   overlay.setColors({ lineColor, casingColor })   Change the colors files
//                            without one of their own are drawn in, eg: to
//                            suit another basemap.
//   overlay.dismissMessages()
//   overlay.files            [{ id, name, points, color, ownColor, shown }],
//                            oldest first. `color` is what the file is
//                            drawn in.
//   overlay.messages         [{ name, message }] for the files of the last
//                            addFiles() which couldn't be shown.
//   overlay.element          A list of the files with a button to remove
//                            each, and the messages. It is hidden while
//                            there is nothing to list. Put it anywhere.
//   GpxOverlay.refuseDrops()   Keep a file dropped on the page from being
//                            opened in place of it. What takes files of its
//                            own calls preventDefault(), and still does.
//   GpxOverlay.parse(text, maxPoints)   The parser on its own: text in,
//                            { lines, points, count, bounds } out.
//
// Markup, for styling. Text from a file only ever becomes a text node.
//   div.gpx-overlay
//     ul.__files > li.__file > button.__name + button.__remove
//     div.__messages[role=status] > div (one per message) + button.__dismiss
//     button.__clear
class GpxOverlay {
  // A file's source, which its three layers are named after
  static sourceId = (id) => `gpx-overlay-${id}`;
  static LAYER_KINDS = ["casing", "line", "points"];

  constructor(map, options = {}) {
    this.map = map;
    this.options = {
      maxFileBytes: 24 * 1024 * 1024,
      maxPoints: 500_000,
      maxFiles: 100,
      lineColor: "#ffffff",
      casingColor: "#000000",
      listFiles: true,
      onChange: null,
      onLayers: null,
      ...options,
    };

    this.items = [];
    this.messages = [];
    this.nextId = 1;
    // Batches of files are read one after another
    this.queue = Promise.resolve();

    this.element = this._createElement();

    // Changing the map's style drops the overlay's layers with the old one
    map.on("styledata", () => this._sync());
  }

  get files() {
    return this.items.map(({ id, name, count, color, hidden }) => ({
      id,
      name,
      points: count,
      color: color ?? this.options.lineColor,
      ownColor: color != null,
      shown: !hidden,
    }));
  }

  // The lowest of the layers on the map, for putting another under all of
  // them. Undefined if there are none.
  get firstLayerId() {
    return this.items.flatMap((item) => this.layerIds(item.id))[0];
  }

  layerIds(id) {
    return GpxOverlay.LAYER_KINDS.map((kind) => `${GpxOverlay.sourceId(id)}-${kind}`).filter(
      (layer) => this.map.getLayer(layer),
    );
  }

  bounds(ids = null) {
    const items = this.items.filter((item) => (ids ? ids.includes(item.id) : !item.hidden));
    return GpxOverlay._bounds(items);
  }

  static _bounds(items) {
    if (items.length === 0) return null;
    return items.reduce(
      ([w, s, e, n], { bounds: b }) => [
        Math.min(w, b[0]),
        Math.min(s, b[1]),
        Math.max(e, b[2]),
        Math.max(n, b[3]),
      ],
      [Infinity, Infinity, -Infinity, -Infinity],
    );
  }

  static refuseDrops() {
    const refuse = (ev) => {
      if (ev.defaultPrevented || ![...(ev.dataTransfer?.types ?? [])].includes("Files")) return;
      ev.preventDefault();
      ev.dataTransfer.dropEffect = "none";
    };
    window.addEventListener("dragover", refuse);
    window.addEventListener("drop", refuse);
  }

  browse() {
    const input = document.createElement("input");
    input.type = "file";
    input.multiple = true;
    input.addEventListener("change", () => this.addFiles(input.files));
    // Kept, so the input is still there when the files are chosen. Some
    // browsers drop an input that nothing refers to before then.
    this.input = input;
    input.click();
  }

  addFiles(files) {
    const list = [...files];
    const result = this.queue.then(() => this._addFiles(list));
    // A failure in one batch must not stop the ones after it
    this.queue = result.catch(() => {});
    return result;
  }

  async _addFiles(files) {
    const added = [];
    const errors = [];

    for (const file of files) {
      const name = String(file.name ?? "").slice(0, 200) || "file";
      try {
        const text = await this._readText(file);
        // Reading a document takes long enough to notice for a big file.
        // Don't start on one that mentions more points than can be shown.
        if (GpxOverlay.countPoints(text) > this.options.maxPoints) {
          throw GpxOverlay.tooManyPoints(this.options.maxPoints);
        }
        // In two steps, so the page can draw and take input in between
        const doc = GpxOverlay.document(text);
        await GpxOverlay.pause();
        const data = GpxOverlay.read(doc, this.options.maxPoints);

        const others = this.items.filter((item) => item.name !== name);
        const shown = others.reduce((sum, item) => sum + item.count, 0);
        if (shown + data.count > this.options.maxPoints) {
          throw new GpxOverlay.Refusal(
            `too many points to show with the other files (the limit is ${this._number(this.options.maxPoints)})`,
          );
        }
        if (others.length >= this.options.maxFiles) {
          throw new GpxOverlay.Refusal(
            `only ${this.options.maxFiles} files can be shown at once`,
          );
        }

        // A file which replaces one of the same name keeps its color
        const color = this.items.find((item) => item.name === name)?.color ?? null;
        const item = { id: this.nextId++, name, color, hidden: false, ...data };
        this.items = [...others, item];
        added.push(item);
      } catch (err) {
        errors.push({
          name,
          message:
            err instanceof GpxOverlay.Refusal
              ? err.message
              : "couldn't be read",
        });
      }

      await GpxOverlay.pause();
    }

    this.messages = errors;
    if (added.length > 0) {
      this._sync();
      this._fitBounds(added.filter((item) => this.items.includes(item)));
    }
    this._changed();

    return { added: added.map((item) => item.id), errors };
  }

  remove(id) {
    this.items = this.items.filter((item) => item.id !== id);
    this._sync();
    this._changed();
  }

  clear() {
    this.items = [];
    this.messages = [];
    this._sync();
    this._changed();
  }

  setColor(id, color) {
    const valid = color == null || /^#[0-9a-f]{6}$/i.test(color);
    if (!valid) return;
    this.items = this.items.map((item) =>
      item.id === id ? { ...item, color: color ?? null } : item,
    );
    this._sync();
    this._changed();
  }

  setShown(id, shown) {
    this.items = this.items.map((item) =>
      item.id === id ? { ...item, hidden: !shown } : item,
    );
    this._sync();
    this._changed();
  }

  setName(id, name) {
    const text = String(name ?? "").trim().slice(0, 200);
    if (!text) return;
    this.items = this.items.map((item) => (item.id === id ? { ...item, name: text } : item));
    this._changed();
  }

  setColors({ lineColor, casingColor } = {}) {
    if (lineColor) this.options.lineColor = lineColor;
    if (casingColor) this.options.casingColor = casingColor;
    this._sync();
    this._changed();
  }

  dismissMessages() {
    this.messages = [];
    this._changed();
  }

  fit(id) {
    this._fitBounds(
      id == null ? this.items : this.items.filter((item) => item.id === id),
    );
  }

  // Text of a .gpx or .gpx.gz file. Throws for anything else, and for a
  // file which is, or unpacks to, more than `maxFileBytes`.
  async _readText(file) {
    const { maxFileBytes } = this.options;
    const lower = String(file.name ?? "").toLowerCase();
    const gzipped = lower.endsWith(".gpx.gz");
    if (!gzipped && !lower.endsWith(".gpx")) {
      throw new GpxOverlay.Refusal("not a GPX file");
    }

    const tooBig = new GpxOverlay.Refusal(
      `larger than ${Math.round(maxFileBytes / (1024 * 1024))} MiB, so it wasn't opened`,
    );
    if (file.size > maxFileBytes) throw tooBig;
    if (!gzipped) return file.text();

    if (typeof DecompressionStream === "undefined") {
      throw new GpxOverlay.Refusal("this browser can't open .gz files");
    }

    // A small .gz can unpack to a very large file, so count as it unpacks
    const reader = file
      .stream()
      .pipeThrough(new DecompressionStream("gzip"))
      .getReader();
    const decoder = new TextDecoder();
    let text = "";
    let size = 0;
    for (;;) {
      let chunk;
      try {
        chunk = await reader.read();
      } catch (_err) {
        throw new GpxOverlay.Refusal("couldn't be unpacked");
      }
      if (chunk.done) break;
      size += chunk.value.byteLength;
      if (size > maxFileBytes) {
        reader.cancel().catch(() => {});
        throw tooBig;
      }
      text += decoder.decode(chunk.value, { stream: true });
    }
    return text + decoder.decode();
  }

  // How many points the text of a GPX file seems to have, from its tags
  // alone. Never less than `parse` would find.
  static countPoints(text) {
    const tags = /<(?:[\w.-]+:)?(?:trkpt|rtept|wpt)[\s>\/]/g;
    let count = 0;
    while (tags.exec(text)) count++;
    return count;
  }

  static tooManyPoints(maxPoints) {
    return new GpxOverlay.Refusal(
      `too many points to show (the limit is ${new Intl.NumberFormat().format(maxPoints)})`,
    );
  }

  // Let the page draw and take input
  static pause() {
    return new Promise((resolve) => setTimeout(resolve));
  }

  // Files longer than this are made lighter before they are read
  static LIGHTEN_OVER = 4 * 1024 * 1024;

  // The text of a GPX file without what is inside each point (elevation,
  // time, extensions), none of which is shown. Most of a big file is that,
  // and a document half the size is read in half the time. Returns null
  // for text with parts in which a tag might not be a tag (comments, CDATA,
  // a DOCTYPE, processing instructions).
  static lighten(text) {
    if (/<!|<\?(?!xml\s)/.test(text)) return null;
    return text.replace(
      /(<(?:[\w.-]+:)?(trkpt|rtept|wpt)\b[^<>]*?)\s*(?:\/>|>[\s\S]*?<\/(?:[\w.-]+:)?\2\s*>)/g,
      "$1/>",
    );
  }

  // The text of a GPX file as a document. Throws a `GpxOverlay.Refusal`,
  // whose message is for the user, if it isn't one.
  static document(text) {
    const parse = (xml) => {
      const doc = new DOMParser().parseFromString(xml, "application/xml");
      const root = doc.documentElement;
      const usable =
        root &&
        root.localName === "gpx" &&
        doc.getElementsByTagName("parsererror").length === 0;
      return usable ? doc : null;
    };

    // If the lighter text can't be read, the text as it came may still be
    const light =
      text.length > GpxOverlay.LIGHTEN_OVER ? GpxOverlay.lighten(text) : null;
    const doc = (light != null ? parse(light) : null) ?? parse(text);
    if (!doc) throw new GpxOverlay.Refusal("couldn't be read as GPX");
    return doc;
  }

  static parse(text, maxPoints = Infinity) {
    return GpxOverlay.read(GpxOverlay.document(text), maxPoints);
  }

  // Tracks, routes, and waypoints of a GPX document:
  // `{ lines, points, count, bounds }`. A line is a list of `[lon, lat]`,
  // one per track segment or route. `bounds` is `[west, south, east,
  // north]`. Points without a usable position are left out. Throws a
  // `GpxOverlay.Refusal` if there is nothing to show.
  static read(doc, maxPoints = Infinity) {
    const bounds = [Infinity, Infinity, -Infinity, -Infinity];
    let count = 0;

    const number = (el, name) => {
      const value = el.getAttribute(name);
      return value == null || value.trim() === "" ? NaN : Number(value);
    };
    const position = (el) => {
      const lat = number(el, "lat");
      const lon = number(el, "lon");
      if (!(Math.abs(lat) <= 90) || !(Math.abs(lon) <= 180)) return null;

      if (++count > maxPoints) throw GpxOverlay.tooManyPoints(maxPoints);
      if (lon < bounds[0]) bounds[0] = lon;
      if (lat < bounds[1]) bounds[1] = lat;
      if (lon > bounds[2]) bounds[2] = lon;
      if (lat > bounds[3]) bounds[3] = lat;
      return [lon, lat];
    };

    const lines = [];
    const points = [];

    const addLine = (parent, pointName) => {
      const line = [];
      for (const el of parent.children) {
        if (el.localName !== pointName) continue;
        const pos = position(el);
        if (pos) line.push(pos);
      }
      // One point doesn't make a line, but it can still be shown
      if (line.length > 1) lines.push(line);
      else points.push(...line);
    };

    for (const seg of doc.getElementsByTagNameNS("*", "trkseg")) {
      addLine(seg, "trkpt");
    }
    for (const rte of doc.getElementsByTagNameNS("*", "rte")) {
      addLine(rte, "rtept");
    }
    for (const wpt of doc.getElementsByTagNameNS("*", "wpt")) {
      const pos = position(wpt);
      if (pos) points.push(pos);
    }

    if (count === 0) {
      throw new GpxOverlay.Refusal("has no tracks, routes, or waypoints");
    }
    return { lines, points, count, bounds };
  }

  // Make the map's sources and layers match `this.items`: a source and
  // three layers for each file
  _sync() {
    const { map } = this;
    const { sourceId, LAYER_KINDS } = GpxOverlay;
    this.drawn ??= new Map();

    try {
      const wanted = new Set(this.items.map((item) => item.id));
      for (const id of [...this.drawn.keys()]) {
        if (wanted.has(id)) continue;
        for (const kind of LAYER_KINDS) {
          if (map.getLayer(`${sourceId(id)}-${kind}`)) map.removeLayer(`${sourceId(id)}-${kind}`);
        }
        if (map.getSource(sourceId(id))) map.removeSource(sourceId(id));
        this.drawn.delete(id);
      }

      const layout = { "line-cap": "round", "line-join": "round" };
      const { casingColor } = this.options;
      let added = false;

      for (const item of this.items) {
        const source = sourceId(item.id);
        const [casing, line, points] = LAYER_KINDS.map((kind) => `${source}-${kind}`);
        const lineColor = item.color ?? this.options.lineColor;
        const visibility = item.hidden ? "none" : "visible";

        if (!map.getSource(source)) {
          map.addSource(source, { type: "geojson", data: this._geojson(item) });
          // New layers follow (eg: after a change of style), to be made
          // to look as the file does now
          this.drawn.delete(item.id);
        }
        if (!map.getLayer(casing)) {
          map.addLayer({
            id: casing,
            type: "line",
            source,
            layout,
            paint: { "line-color": casingColor, "line-width": 6, "line-opacity": 0.7 },
          });
          added = true;
        }
        if (!map.getLayer(line)) {
          map.addLayer({
            id: line,
            type: "line",
            source,
            layout,
            paint: { "line-color": lineColor, "line-width": 3 },
          });
          added = true;
        }
        if (!map.getLayer(points)) {
          map.addLayer({
            id: points,
            type: "circle",
            source,
            filter: ["==", ["geometry-type"], "Point"],
            paint: {
              "circle-radius": 4,
              "circle-color": lineColor,
              "circle-stroke-color": casingColor,
              "circle-stroke-width": 1.5,
              "circle-stroke-opacity": 0.7,
            },
          });
          added = true;
        }

        // Only what has changed, as each change draws the map again
        const now = `${lineColor} ${casingColor} ${visibility}`;
        if (this.drawn.get(item.id) !== now) {
          map.setPaintProperty(casing, "line-color", casingColor);
          map.setPaintProperty(line, "line-color", lineColor);
          map.setPaintProperty(points, "circle-color", lineColor);
          map.setPaintProperty(points, "circle-stroke-color", casingColor);
          for (const layer of [casing, line, points]) {
            map.setLayoutProperty(layer, "visibility", visibility);
          }
          this.drawn.set(item.id, now);
        }
      }
      if (added) this.options.onLayers?.(this);
    } catch (_err) {
      // The style is still loading and can't be changed yet. "styledata"
      // calls this again when it's ready.
      this.drawn = new Map();
    }
  }

  _geojson({ id, lines, points }) {
    const properties = { file: id };
    const features = [];
    if (lines.length > 0) {
      features.push({
        type: "Feature",
        properties,
        geometry: { type: "MultiLineString", coordinates: lines },
      });
    }
    if (points.length > 0) {
      features.push({
        type: "Feature",
        properties,
        geometry: { type: "MultiPoint", coordinates: points },
      });
    }
    return { type: "FeatureCollection", features };
  }

  _fitBounds(items) {
    const bounds = GpxOverlay._bounds(items);
    if (!bounds) return;

    // The map can't show the poles
    const lat = (value) => Math.min(85, Math.max(-85, value));
    const { clientWidth, clientHeight } = this.map.getContainer();
    try {
      this.map.fitBounds(
        [
          [bounds[0], lat(bounds[1])],
          [bounds[2], lat(bounds[3])],
        ],
        {
          padding: Math.max(0, Math.min(48, clientWidth / 8, clientHeight / 8)),
          maxZoom: 16,
          // A flight across the world would otherwise take several seconds
          duration: 800,
        },
      );
    } catch (_err) {
      // The files are drawn, and the map stays where it is
    }
  }

  _number(value) {
    return new Intl.NumberFormat().format(value);
  }

  _changed() {
    this._render();
    this.options.onChange?.(this);
  }

  _createElement() {
    const el = document.createElement("div");
    el.className = "gpx-overlay";
    el.hidden = true;
    return el;
  }

  _button(className, text, onClick) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = className;
    btn.textContent = text;
    btn.addEventListener("click", onClick);
    return btn;
  }

  _render() {
    const el = this.element;
    // Where focus was, to put it back once the list is rebuilt
    const active = document.activeElement;
    const focused = el.contains(active)
      ? {
          index: [...el.querySelectorAll(".__file")].indexOf(
            active.closest(".__file"),
          ),
          remove: active.classList.contains("__remove"),
        }
      : null;

    const list = document.createElement("ul");
    list.className = "__files";
    for (const { id, name, count } of this.items) {
      const row = document.createElement("li");
      row.className = "__file";

      const nameBtn = this._button("__name", name, () => this.fit(id));
      nameBtn.title = `${name} (${this._number(count)} points). Click to zoom to it.`;

      const removeBtn = this._button("__remove", "", () => this.remove(id));
      removeBtn.title = "Remove from the map";
      removeBtn.setAttribute("aria-label", `Remove ${name} from the map`);
      removeBtn.append(GpxOverlay._closeIcon());

      row.append(nameBtn, removeBtn);
      list.append(row);
    }

    const { listFiles } = this.options;
    const children = [];
    if (listFiles && this.items.length > 0) children.push(list);

    if (this.messages.length > 0) {
      const box = document.createElement("div");
      box.className = "__messages";
      box.setAttribute("role", "status");

      const shown = this.messages.slice(0, 3);
      for (const { name, message } of shown) {
        const line = document.createElement("div");
        const file = document.createElement("span");
        file.className = "__file-name";
        file.textContent = name;
        line.append(file, ` ${message}`);
        line.title = `${name}: ${message}`;
        box.append(line);
      }
      const more = this.messages.length - shown.length;
      if (more > 0) {
        const line = document.createElement("div");
        line.textContent = `${this._number(more)} more ${more === 1 ? "file" : "files"} couldn't be shown`;
        box.append(line);
      }
      box.append(
        this._button("__dismiss small-button", "Dismiss", () => this.dismissMessages()),
      );
      children.push(box);
    }

    if (listFiles && this.items.length > 1) {
      children.push(this._button("__clear", "Remove all", () => this.clear()));
    }

    el.replaceChildren(...children);
    el.hidden = children.length === 0;

    if (focused) {
      const rows = [...el.querySelectorAll(".__file")];
      const row = rows[Math.min(Math.max(focused.index, 0), rows.length - 1)];
      const target =
        row?.querySelector(focused.remove ? ".__remove" : ".__name") ??
        el.querySelector("button");
      // With nothing left to list, the map is the nearest thing
      (target ?? this.map.getCanvas()).focus();
    }
  }

  static _closeIcon() {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    for (const [name, value] of Object.entries({
      viewBox: "0 0 16 16",
      width: 14,
      height: 14,
      fill: "none",
      stroke: "currentColor",
      "stroke-width": 1.5,
      "stroke-linecap": "round",
      "aria-hidden": "true",
    })) {
      svg.setAttribute(name, value);
    }
    const path = document.createElementNS(ns, "path");
    path.setAttribute("d", "M4 4l8 8M12 4l-8 8");
    svg.append(path);
    return svg;
  }
}

// An error whose message is written for the person who picked the file
GpxOverlay.Refusal = class extends Error {};
