"use strict";

// Applied synchronously before styles load; only control-panel tokens are changed.
(() => {
  const HEX_COLOUR = /^#[0-9a-fA-F]{6}$/;

  const themes = {
    light: ["Light", "#fafafa"],
    graphite: ["Graphite", "#141416"],
    black: ["Black", "#09090a"],
    slate: ["Slate", "#151c26"],
    plum: ["Plum", "#221928"],
    pine: ["Pine", "#15231f"],
    moss: ["Moss", "#1f2318"],
    mocha: ["Mocha", "#261e19"]
  };
  const palettes = {
    ember: ["Ember", "#e8915a"],
    sand: ["Sand", "#d4b47c"],
    rose: ["Rose", "#e696ac"],
    lilac: ["Lilac", "#b7a4e8"],
    sky: ["Sky", "#88bee3"],
    sage: ["Sage", "#a8bd91"],
    mint: ["Mint", "#80c7b5"],
    neutral: ["Mono", "#d7d7dd"]
  };
  const defaultTheme = "graphite", defaultPalette = "ember";
  // Custom shows Mora's own colours blended until one is chosen.
  const nightThemes = Object.keys(themes).filter(id => id !== "light");
  const blend = list => `conic-gradient(from 210deg in oklab, ${[...list, list[0]].join(", ")})`;
  const anyAccent = blend(["rose", "ember", "sand", "sage", "mint", "sky", "lilac"].map(id => palettes[id][1]));
  const oldThemes = { dark: "black", night: "slate", blue: "slate", purple: "plum", pink: "plum", green: "pine", amber: "mocha" };
  const oldPalettes = { default: "ember", iris: "lilac", teal: "mint", amber: "sand", emerald: "sage", orange: "ember" };
  const read = key => {
    try {
      return localStorage.getItem(key);
    } catch {
      return null;
    }
  };
  const write = (key, value) => {
    try {
      localStorage.setItem(key, value);
    } catch {}
  };
  let theme = read("mora.appearance") || defaultTheme,
    palette = read("mora.accent") || defaultPalette,
    custom = read("mora.accentCustom") || "#E8915A",
    themeCustom = read("mora.themeCustom"),
    // The dark theme that Dark and System go back to.
    darkTheme = read("mora.darkTheme"),
    editing = "accent",
    picking = false;
  // Older saved presets resolve to their remaining equivalent without rewriting preferences.
  if (Object.hasOwn(oldThemes, theme)) theme = oldThemes[theme];
  if (Object.hasOwn(oldPalettes, palette)) palette = oldPalettes[palette];
  if (theme !== "system" && theme !== "custom" && !Object.hasOwn(themes, theme)) theme = defaultTheme;
  if (palette !== "custom" && !Object.hasOwn(palettes, palette)) palette = defaultPalette;
  const valid = value => HEX_COLOUR.test(value);
  if (!valid(custom)) custom = "#E8915A";
  if (!valid(themeCustom || "")) themeCustom = null;
  if (theme === "custom" && !themeCustom) theme = defaultTheme;
  if (darkTheme !== "custom" && !nightThemes.includes(darkTheme) || darkTheme === "custom" && !themeCustom) darkTheme = theme === "system" || theme === "light" ? defaultTheme : theme;
  const rgb = hex => [1, 3, 5].map(i => parseInt(hex.slice(i, i + 2), 16) / 255);
  const hex = values => "#" + values.map(v => Math.round(Math.max(0, Math.min(1, v)) * 255).toString(16).padStart(2, "0")).join("").toUpperCase();
  function hsl(value) {
    const [r, g, b] = rgb(value),
      hi = Math.max(r, g, b),
      lo = Math.min(r, g, b),
      d = hi - lo,
      l = (hi + lo) / 2;
    let h = d === 0 ? 0 : hi === r ? ((g - b) / d + 6) % 6 : hi === g ? (b - r) / d + 2 : (r - g) / d + 4;
    return [h / 6, d === 0 ? 0 : d / (1 - Math.abs(2 * l - 1)), l];
  }
  function fromHsl(h, s, l) {
    const a = s * Math.min(l, 1 - l),
      f = n => {
        const k = (n + h * 12) % 12;
        return l - a * Math.max(-1, Math.min(k - 3, 9 - k, 1));
      };
    return hex([f(0), f(8), f(4)]);
  }
  const luminance = value => rgb(value).map(v => v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4).reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0);
  const contrast = (a, b) => {
    const x = luminance(a),
      y = luminance(b);
    return (Math.max(x, y) + .05) / (Math.min(x, y) + .05);
  };
  function readable(value, bg, minimum = 5.5, preferredDirection) {
    if (contrast(value, bg) >= minimum) return value;
    const [h, s, l] = hsl(value),
      direction = preferredDirection ?? (contrast("#000000", bg) >= contrast("#FFFFFF", bg) ? -1 : 1);
    for (let i = 1; i <= 1000; i++) {
      const candidate = fromHsl(h, s, Math.max(0, Math.min(1, l + direction * i / 1000)));
      if (contrast(candidate, bg) >= minimum) return candidate;
    }
    return direction === 1 ? "#FFFFFF" : "#000000";
  }
  const media = matchMedia("(prefers-color-scheme: dark)");
  const hueDistance = (a, b) => Math.min(Math.abs(a - b), 360 - Math.abs(a - b));
  // The pre-paint theme pass runs before locale selection. Mount supplies the editor labels.
  let translate = value => value;
  // Every token a theme and accent produce, for the page itself or a theme card's preview.
  function tokens(actual, raw) {
    const bg = actual === "custom" ? themeCustom : themes[actual][1],
      out = {},
      set = (name, value) => { out[name] = value; };
    // Derive readable surface tokens for preset and arbitrary custom colours.
    const dark = luminance(bg) < .179;
    const [h, s, l] = hsl(bg);
    const candidateField = actual === defaultTheme ? "#222226" : fromHsl(h, s * .85, Math.max(0, Math.min(1, l + (dark ? .055 : -.055))));
    const foreground = dark ? "#FFFFFF" : "#000000";
    const field = contrast(foreground, candidateField) >= Math.min(7, contrast(foreground, bg)) ? candidateField : fromHsl(h, s * .85, Math.max(0, Math.min(1, l + (dark ? -.035 : .035))));
    set("--bg", bg);
    set("--field", field);
    const surface = actual === defaultTheme ? "#1B1B1E" : hex(rgb(bg).map((v, i) => (v + rgb(field)[i]) / 2));
    set("--surface", surface);
    // Hover/panel tint sits one step further from the page than a field, so a field
    // inside a tinted panel stays visible (it previously equalled --field).
    const fieldL = hsl(field)[2],
      away = fieldL >= l ? 1 : -1;
    set("--hover", fromHsl(h, s * .85, Math.max(0, Math.min(1, fieldL + away * .035))));
    // Rows and buttons lift off the page towards the text colour. Near middle-grey that eats the
    // text's own contrast, so they lift away from it instead.
    const lifted = (lift, amount) => hex(rgb(bg).map((v, i) => v + (rgb(lift)[i] - v) * amount));
    const lift = contrast(foreground, lifted(foreground, .22)) >= 4.5 ? foreground : dark ? "#000000" : "#FFFFFF";
    set("--lift", lift);
    // The page itself: on a light theme it is a little darker than --bg (--canvas in styles.css).
    const canvas = dark ? bg : lifted("#000000", .035);
    const surfaces = [bg, field, lifted(lift, .05)];
    const minimumContrast = colour => Math.min(...surfaces.map(surface => contrast(colour, surface)));
    // Use three distinct neutral levels. Near middle-grey the available contrast
    // range is narrow, so secondary levels converge towards the foreground.
    const worst = minimumContrast(foreground);
    const backgroundLum = dark ? Math.max(luminance(bg), luminance(field)) : Math.min(luminance(bg), luminance(field));
    const start = backgroundLum <= .0031308 ? backgroundLum * 12.92 : 1.055 * backgroundLum ** (1 / 2.4) - .055;
    function neutral(target) {
      let low = 0,
        high = 1;
      for (let i = 0; i < 20; i++) {
        const amount = (low + high) / 2;
        const grey = start + ((dark ? 1 : 0) - start) * amount;
        if (minimumContrast(hex([grey, grey, grey])) >= target) high = amount;else low = amount;
      }
      const grey = start + ((dark ? 1 : 0) - start) * high;
      return hex([grey, grey, grey]);
    }
    set("--text", actual === defaultTheme ? "#EDEDEF" : foreground);
    const muted = neutral(Math.min(7, (worst + 4.5) / 2));
    set("--muted", muted);
    // The trough behind tabs is darker than a light page, unless that would make its names hard to read.
    set("--shade", contrast(muted, lifted("#000000", .09)) >= 4.5 ? "#000000" : "#FFFFFF");
    const faint = neutral(4.5);
    for (const token of ["faint", "off", "edge"]) set("--" + token, faint);
    set("--line", actual === defaultTheme ? "#2C2C31" : neutral(1.45));
    function signal(first, last) {
      const accentHue = hsl(raw)[0] * 360;
      const neighbours = [...(hsl(raw)[1] > .1 ? [accentHue] : []), ...(s > .1 ? [h * 360] : [])];
      const centre = (first + last) / 2;
      let chosen = centre,
        separation = -1;
      for (let hue = first; hue <= last; hue++) {
        const distance = Math.min(...neighbours.map(other => hueDistance((hue + 360) % 360, other)));
        const score = Math.min(32, distance);
        if (score > separation || score === separation && Math.abs(hue - centre) < Math.abs(chosen - centre)) {
          chosen = hue;
          separation = score;
        }
      }
      // Semantic hue wins if arbitrary user colours cannot both be 30 degrees
      // away within the reserved band. Maximise the attainable separation.
      let colour = fromHsl((chosen + 360) % 360 / 360, .85, dark ? .72 : .35);
      colour = readable(colour, bg, 4.5, dark ? 1 : -1);
      for (const surface of [field, canvas]) if (contrast(colour, surface) < 4.5) colour = readable(colour, surface, 4.5, dark ? 1 : -1);
      return colour;
    }
    const air = signal(-20, 20);
    set("--air", air);
    // Behind red words: their own red, unless a mid-tone theme would make them hard to read on it.
    const mixed = (a, amount) => hex(rgb(canvas).map((v, i) => v + (rgb(a)[i] - v) * amount));
    const behind = contrast(air, mixed(air, .22)) >= 4.5 ? air : dark ? "#000000" : "#FFFFFF";
    set("--air-soft", behind);
    set("--warn", signal(25, 65));
    set("--good", signal(135, 155));
    let ink = readable(raw, bg);
    if (contrast(ink, field) < 4.5) ink = readable(ink, field);
    set("--iris", ink);
    set("--focus", ink);
    const primary = readable(raw, bg, 3);
    set("--primary", primary);
    set("--on-primary", contrast(primary, "#FFFFFF") >= contrast(primary, "#000000") ? "#FFFFFF" : "#000000");
    // The knob of a switch that is on: white, unless the accent is nearly white itself.
    set("--knob", contrast(primary, "#FFFFFF") >= 1.6 ? "#FFFFFF" : "#1B1B1E");
    set("--iris-soft", raw + "20");
    return { tokens: out, dark };
  }
  const dot = id => {
    const [h, s, l] = hsl(themes[id][1]);
    return id === "light" ? "#FFFFFF" : id === "black" ? "#000000" : fromHsl(h, Math.min(1, s * 1.2), l + .14);
  };
  const isLight = id => id === "light" || id === "custom" && luminance(themeCustom) >= .179;
  // What the Light and Dark choices stand for, by day and by night in System: a custom colour
  // belongs to the one it looks like.
  const faces = () => ({ light: [theme, darkTheme].find(isLight) || "light", dark: isLight(darkTheme) ? defaultTheme : darkTheme });
  // While its colour is being picked, a custom theme shows whatever the time of day.
  const shown = () => picking ? "custom" : theme === "system" ? faces()[media.matches ? "dark" : "light"] : theme;
  const mode = () => theme === "system" ? "system" : isLight(theme) ? "light" : "dark";
  function apply() {
    const actual = shown();
    const root = document.documentElement,
      raw = palette === "custom" ? custom : palettes[palette][1],
      { tokens: values, dark } = tokens(actual, raw);
    root.dataset.theme = actual;
    root.dataset.palette = palette;
    root.style.colorScheme = dark ? "dark" : "light";
    root.dataset.tone = dark ? "dark" : "light";
    for (const [name, value] of Object.entries(values)) root.style.setProperty(name, value);
    render();
  }
  function render() {
    if (!document.querySelector("[data-theme-choice]")) return;
    // System follows Windows between a light and a dark theme, so both are marked there.
    const now = mode(), current = now === "system" ? Object.values(faces()) : [theme];
    const choose = (kind, ...ids) => {
      const labels = [];
      for (const button of document.querySelectorAll("[data-" + kind + "]")) {
        const on = ids.includes(button.dataset[kind === "theme-choice" ? "themeChoice" : kind]);
        button.setAttribute("aria-pressed", String(on));
        if (on) labels.push(button.title);
      }
      return labels.join(" · ");
    };
    choose("mode", now);
    document.getElementById("themeName").textContent = choose("theme-choice", ...current);
    document.getElementById("accentName").textContent = choose("accent", palette);
    const onTheme = editing === "theme";
    document.getElementById("colourHue").setAttribute("aria-label", translate(onTheme ? "Theme colour" : "Accent colour"));
    document.getElementById("colourTitle").textContent = translate(onTheme ? "Custom theme" : "Custom accent");
    document.getElementById("accentReset").hidden = theme === defaultTheme && palette === defaultPalette;
    // Custom always shows the colour wheel; the colour in use sits in its middle.
    const wheel = (dot, colour) => { dot.style.background = colour ? `radial-gradient(circle, ${colour} 0 7px, transparent 7.5px), ${anyAccent}` : anyAccent; };
    wheel(document.querySelector("[data-theme-choice=custom]"), current.includes("custom") && themeCustom);
    wheel(document.querySelector("[data-accent=custom]"), palette === "custom" && custom);
  }
  media.addEventListener("change", () => {
    if (theme === "system") apply();
  });
  function hsv(value) {
    const [r, g, b] = rgb(value),
      max = Math.max(r, g, b),
      min = Math.min(r, g, b),
      d = max - min;
    let h = d === 0 ? 0 : max === r ? ((g - b) / d + 6) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
    return [h * 60, max === 0 ? 0 : d / max, max];
  }
  function fromHsv(h, s, v) {
    const c = v * s,
      x = c * (1 - Math.abs(h / 60 % 2 - 1)),
      m = v - c;
    const parts = h < 60 ? [c, x, 0] : h < 120 ? [x, c, 0] : h < 180 ? [0, c, x] : h < 240 ? [0, x, c] : h < 300 ? [x, 0, c] : [c, 0, x];
    return hex(parts.map(n => n + m));
  }
  function mount(t) {
    translate = t;
    const $ = id => document.getElementById(id);
    function button(group, kind, id, label, colour) {
      const button = document.createElement("button");
      button.type = "button";
      button.dataset[kind] = id;
      if (colour) {
        button.style.background = colour;
        button.title = t(label);
        button.setAttribute("aria-label", t(label));
      } else button.textContent = t(label);
      $(group).append(button);
      return button;
    }
    const popover = $("colourPopover");
    function openColour(trigger, kind) {
      editing = kind;
      picking = kind === "theme";
      apply();
      update();
      // It opens beside the dot it changes, the last of its row.
      for (const row of document.querySelectorAll("[data-colour-dot]")) delete row.dataset.colourDot;
      trigger.dataset.colourDot = "";
      popover.showPopover();
      (window.MoraFocusField || (el => el.focus()))($("colourArea"));
    }
    popover.addEventListener("toggle", event => {
      if (event.newState !== "closed") return;
      $("colourError").textContent = "";
      picking = false;
      apply();
    });
    const save = () => { write("mora.appearance", theme); write("mora.darkTheme", darkTheme); apply(); };
    for (const [id, label] of [["system", "System"], ["light", "Light"], ["dark", "Dark"]])
      button("themeModes", "mode", id, label).addEventListener("click", () => {
        if (mode() !== id) theme = id === "system" ? id : faces()[id];
        save();
      });
    // The themes differ mostly in tint, so a dot shows each one a step lighter than its page.
    for (const [id, [label]] of Object.entries({ ...themes, custom: ["Custom"] }))
      button("themeChoices", "themeChoice", id, label, id === "custom" ? anyAccent : dot(id)).addEventListener("click", event => {
        // A first custom colour starts from the theme that is showing, or System's dark one.
        if (id === "custom" && !themeCustom) write("mora.themeCustom", themeCustom = themes[theme === "system" ? faces().dark : theme][1].toUpperCase());
        if (theme !== "system") theme = id;
        if (id !== "light") darkTheme = id;
        else if (isLight(darkTheme)) darkTheme = defaultTheme;
        save();
        if (id === "custom") openColour(event.currentTarget, "theme");
      });
    for (const [id, [label, colour]] of Object.entries({ ...palettes, custom: ["Custom", anyAccent] })) {
      button("accentChoices", "accent", id, label, colour).addEventListener("click", event => {
        palette = id;
        write("mora.accent", palette);
        apply();
        if (id === "custom") openColour(event.currentTarget, "accent");
      });
    }
    // A near-black or grey hex has no usable hue or saturation, so the picker keeps the values
    // it was set to for as long as they still make the current colour.
    let held = null;
    const editingColour = () => editing === "theme" ? themeCustom || themes[shown()][1] : custom;
    const parts = () => held && fromHsv(...held).toUpperCase() === editingColour().toUpperCase() ? held : hsv(editingColour());
    function hold(h, s, v) {
      held = [h, s, v];
      choose(fromHsv(h, s, v));
    }
    function update() {
      const colour = editingColour();
      const [h, s, v] = parts();
      $("colourHex").value = colour.toUpperCase();
      // A grey has no hue; keep the slider where it was instead of jumping to red.
      if (s >= .05) $("colourHue").value = Math.round(h);
      const hue = Number($("colourHue").value), area = $("colourArea");
      area.style.setProperty("--hue", fromHsv(hue, 1, 1));
      area.style.setProperty("--colour", colour);
      $("colourHue").style.setProperty("--hue", fromHsl(hue / 360, .85, .62));
      $("colourHandle").style.left = s * 100 + "%";
      $("colourHandle").style.top = (1 - v) * 100 + "%";
      area.setAttribute("aria-valuenow", String(Math.round(v * 100)));
      const name = s < .1 ? v < .2 ? "near black" : v > .9 ? "white" : "grey" : h < 15 || h >= 345 ? "red" : h < 45 ? "orange" : h < 80 ? "yellow" : h < 160 ? "green" : h < 210 ? "cyan" : h < 260 ? "blue" : h < 295 ? "purple" : "pink";
      const label = colour.toUpperCase() + " · " + t(name);
      $("colourValue").textContent = label;
      $("colourHue").setAttribute("aria-valuetext", label);
      area.setAttribute("aria-valuetext", label);
    }
    function choose(value) {
      if (editing === "theme") {
        themeCustom = value;
        write("mora.themeCustom", themeCustom);
      } else {
        custom = value;
        palette = "custom";
        write("mora.accentCustom", custom);
        write("mora.accent", palette);
      }
      $("colourError").textContent = "";
      apply();
      update();
    }
    // Hue keeps the colour's saturation and brightness; a grey takes a clear 60% saturation.
    $("colourHue").addEventListener("input", () => {
      const [, s, v] = parts();
      hold(Number($("colourHue").value), s < .05 ? .6 : s, v);
    });
    // The colour field: across is saturation, up is brightness, at the hue slider's hue.
    const area = $("colourArea");
    const fromArea = (s, v) => hold(Number($("colourHue").value), Math.max(0, Math.min(1, s)), Math.max(0, Math.min(1, v)));
    const pick = event => {
      const box = area.getBoundingClientRect();
      fromArea((event.clientX - box.left) / box.width, 1 - (event.clientY - box.top) / box.height);
    };
    area.addEventListener("pointerdown", event => {
      if (event.button !== 0) return;
      area.setPointerCapture(event.pointerId);
      area.focus({ preventScroll: true });
      pick(event);
    });
    area.addEventListener("pointermove", event => { if (area.hasPointerCapture(event.pointerId)) pick(event); });
    area.addEventListener("keydown", event => {
      const step = event.shiftKey ? .1 : .01;
      const move = { ArrowLeft: [-step, 0], ArrowRight: [step, 0], ArrowUp: [0, step], ArrowDown: [0, -step] }[event.key];
      if (!move) return;
      event.preventDefault();
      const [, s, v] = parts();
      fromArea(s + move[0], v + move[1]);
    });
    function validate() {
      const value = $("colourHex").value;
      if (valid(value)) choose(value.toUpperCase());else {
        $("colourError").textContent = t("Enter a hex colour such as #5B5BD6.");
        $("colourHex").value = editingColour();
      }
    }
    $("colourHex").addEventListener("blur", validate);
    $("colourHex").addEventListener("keydown", e => {
      if (e.key === "Enter") {
        e.preventDefault();
        validate();
      }
    });
    // Back to the defaults for new installs (Graphite and Ember); saved custom colours stay.
    $("accentReset").addEventListener("click", () => {
      theme = darkTheme = defaultTheme;
      palette = defaultPalette;
      write("mora.accent", palette);
      save();
      update();
      document.querySelector("[data-mode=dark]").focus();
    });
    apply();
    update();
  }
  window.MoraAppearance = { mount };
  apply();
})();
