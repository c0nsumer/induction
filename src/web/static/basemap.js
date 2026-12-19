// Shows a basemap on a MapLibre map, and does without it when it can't be
// loaded. The heatmap is drawn over the basemap's style, so with no style
// there would be nowhere to draw it.
//
//   - A style which fails, or takes longer than SLOW, is replaced with a
//     plain background. It's asked for again until it arrives.
//   - A style which arrived but whose tiles fail (eg: the browser had the
//     style in its cache) stays. Once the tile which failed can be had, the
//     tiles are loaded again.
//
// Either way `onProblem(true)` is called, and `onProblem(false)` once the
// basemap is back or another was picked.
class Basemap {
  static SLOW = 5_000;
  // How long one request may take
  static LIMIT = 30_000;
  static FIRST_WAIT = 5_000;
  static LONGEST_WAIT = 60_000;

  // `map` was created with `style`. `plain()` gives the style to use in
  // place of one which can't be loaded, and `isOurs(sourceId)` tells the
  // page's own sources from the basemap's.
  constructor(map, { style, plain, isOurs, onProblem }) {
    this.map = map;
    this.plain = plain;
    this.isOurs = isOurs;
    this.onProblem = onProblem;
    this.problem = false;
    this._begin(style);

    // The map asks for its first style itself
    if (typeof style === "string") {
      this.first = true;
      this.slow = setTimeout(() => this._firstFailed(), Basemap.SLOW);
      map.on("style.load", () => {
        if (!this.first) return;
        this.first = false;
        clearTimeout(this.slow);
      });
    }

    map.on("error", (ev) => {
      if (ev.sourceId) {
        if (!this.isOurs(ev.sourceId)) this._tileFailed(ev);
      } else if (this.first) {
        this._firstFailed();
      }
      // Anything else is about a part of the style (eg: its icons)
    });
    window.addEventListener("online", () => {
      if (this.again) this._retry();
    });
  }

  // Change to another basemap: the address of a style, or a style
  show(style) {
    this._begin(style);
    if (typeof style === "string") {
      this._ask();
    } else {
      this.map.setStyle(style);
      this._setProblem(false);
    }
  }

  _begin(style) {
    this.request?.abort();
    this.request = null;
    clearTimeout(this.slow);
    clearTimeout(this.timer);
    this.style = style;
    this.first = false;
    this.isPlain = false;
    this.failedTile = null;
    this.again = null;
    this.wait = Basemap.FIRST_WAIT;
  }

  _setProblem(problem) {
    if (problem === this.problem) return;
    this.problem = problem;
    this.onProblem(problem);
  }

  _firstFailed() {
    this.first = false;
    clearTimeout(this.slow);
    this._usePlain();
    this._later(() => this._ask());
  }

  _usePlain() {
    if (!this.isPlain) {
      this.isPlain = true;
      this.map.setStyle(this.plain());
    }
    this._setProblem(true);
  }

  // Do `again` after a wait, which is longer each time
  _later(again) {
    this.again = again;
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this._retry(), this.wait);
    this.wait = Math.min(this.wait * 2, Basemap.LONGEST_WAIT);
  }

  _retry() {
    const again = this.again;
    this.again = null;
    clearTimeout(this.timer);
    again();
  }

  // Run `use` on the response for `url`. Gives undefined if it failed, and
  // null if another basemap was picked meanwhile.
  async _fetch(url, options, use) {
    const request = new AbortController();
    this.request = request;
    const limit = setTimeout(() => request.abort(), Basemap.LIMIT);
    let result;
    try {
      result = await use(await fetch(url, { ...options, signal: request.signal }));
    } catch (_err) {}
    clearTimeout(limit);
    return this.request === request ? result : null;
  }

  async _ask() {
    clearTimeout(this.slow);
    this.slow = setTimeout(() => this._usePlain(), Basemap.SLOW);
    const style = await this._fetch(this.style, {}, async (response) => {
      const body = response.ok ? await response.json() : null;
      // Not something else in its place (eg: the sign-in page of a network)
      return Array.isArray(body?.layers) && body.sources ? body : undefined;
    });
    if (style === null) return;
    clearTimeout(this.slow);

    if (!style) {
      this._usePlain();
      this._later(() => this._ask());
      return;
    }
    this.isPlain = false;
    this.wait = Basemap.FIRST_WAIT;
    this.map.setStyle(style);
    this._setProblem(false);
  }

  // The address of a tile, for a source which lists its addresses itself
  static _tileUrl(spec, tile) {
    const at = tile?.tileID?.canonical;
    if (!at || !spec.tiles?.length) return null;
    const y = spec.scheme === "tms" ? 2 ** at.z - 1 - at.y : at.y;
    const values = { z: at.z, x: at.x, y, ratio: "" };
    return spec.tiles[0].replace(/{(z|x|y|ratio)}/g, (_all, key) => values[key]);
  }

  _tileFailed(ev) {
    // One at a time: many tiles fail at once
    if (this.isPlain || this.failedTile) return;
    const spec = this.map.getSource(ev.sourceId)?.serialize?.();
    // A late answer for a basemap which isn't shown any more
    if (!spec) return;
    // With no connection, the error doesn't say which tile it's about
    const url = ev.error?.url || Basemap._tileUrl(spec, ev.tile) || spec.url;
    if (!url) return;
    this.failedTile = url;
    this._setProblem(true);
    this._later(() => this._askTile());
  }

  async _askTile() {
    // Not from the cache, which says nothing about the provider. No tile at
    // that place (404) is an answer too.
    const there = await this._fetch(this.failedTile, { cache: "no-store" }, (response) => {
      response.body?.cancel().catch(() => {});
      return response.ok || response.status === 404 || undefined;
    });
    if (there === null) return;
    if (!there) {
      this._later(() => this._askTile());
      return;
    }

    this.failedTile = null;
    this._setProblem(false);
    for (const id of Object.keys(this.map.getStyle()?.sources ?? {})) {
      if (this.isOurs(id)) continue;
      const source = this.map.getSource(id);
      const spec = source.serialize();
      if (spec.url) source.setUrl?.(spec.url);
      else if (spec.tiles) source.setTiles?.(spec.tiles);
    }
  }
}
