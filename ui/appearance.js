"use strict";

// Applied synchronously before styles load; only control-panel tokens are changed.
(() => {
  const HEX_COLOUR = /^#[0-9a-fA-F]{6}$/;

  const themes = {
    graphite: ["Graphite", "#141416"],
    black: ["Black", "#09090a"],
    slate: ["Slate", "#151c26"],
    plum: ["Plum", "#221928"],
    pine: ["Pine", "#15231f"],
    mocha: ["Mocha", "#261e19"],
    light: ["Light", "#fafafa"]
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
    themeCustom = read("mora.themeCustom") || "#253047",
    editing = "accent";
  // Older saved presets resolve to their remaining equivalent without rewriting preferences.
  if (Object.hasOwn(oldThemes, theme)) theme = oldThemes[theme];
  if (Object.hasOwn(oldPalettes, palette)) palette = oldPalettes[palette];
  if (theme !== "system" && theme !== "custom" && !Object.hasOwn(themes, theme)) theme = defaultTheme;
  if (palette !== "custom" && !Object.hasOwn(palettes, palette)) palette = defaultPalette;
  const valid = value => HEX_COLOUR.test(value);
  if (!valid(custom)) custom = "#E8915A";
  if (!valid(themeCustom)) themeCustom = "#253047";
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
  function apply() {
    const actual = theme === "system" ? (media.matches ? defaultTheme : "light") : theme;
    const root = document.documentElement,
      bg = actual === "custom" ? themeCustom : themes[actual][1],
      raw = palette === "custom" ? custom : palettes[palette][1];
    root.dataset.theme = actual;
    root.dataset.palette = palette;
    // Derive readable surface tokens for preset and arbitrary custom colours.
    const dark = luminance(bg) < .179;
    const [h, s, l] = hsl(bg);
    const candidateField = actual === defaultTheme ? "#222226" : fromHsl(h, s * .85, Math.max(0, Math.min(1, l + (dark ? .055 : -.055))));
    const foreground = dark ? "#FFFFFF" : "#000000";
    const field = contrast(foreground, candidateField) >= Math.min(7, contrast(foreground, bg)) ? candidateField : fromHsl(h, s * .85, Math.max(0, Math.min(1, l + (dark ? -.035 : .035))));
    root.style.colorScheme = dark ? "dark" : "light";
    root.dataset.tone = dark ? "dark" : "light";
    root.style.setProperty("--bg", bg);
    root.style.setProperty("--field", field);
    const surface = actual === defaultTheme ? "#1B1B1E" : hex(rgb(bg).map((v, i) => (v + rgb(field)[i]) / 2));
    root.style.setProperty("--surface", surface);
    // Hover/panel tint sits one step further from the page than a field, so a field
    // inside a tinted panel stays visible (it previously equalled --field).
    const fieldL = hsl(field)[2],
      away = fieldL >= l ? 1 : -1;
    root.style.setProperty("--hover", fromHsl(h, s * .85, Math.max(0, Math.min(1, fieldL + away * .035))));
    const surfaces = [bg, field];
    const minimumContrast = colour => Math.min(...surfaces.map(surface => contrast(colour, surface)));
    // Use three distinct neutral levels. Near middle-grey the available contrast
    // range is narrow, so secondary levels converge towards the foreground.
    const worst = Math.min(contrast(foreground, bg), contrast(foreground, field));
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
    root.style.setProperty("--text", actual === defaultTheme ? "#EDEDEF" : foreground);
    root.style.setProperty("--muted", neutral(Math.min(7, (worst + 4.5) / 2)));
    const faint = neutral(4.5);
    for (const token of ["faint", "off", "edge"]) root.style.setProperty("--" + token, faint);
    // Input outlines meet the 3:1 non-text minimum; dividers stay quiet.
    root.style.setProperty("--field-border", neutral(3));
    root.style.setProperty("--line", actual === defaultTheme ? "#2C2C31" : neutral(1.45));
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
      if (contrast(colour, field) < 4.5) colour = readable(colour, field, 4.5, dark ? 1 : -1);
      return colour;
    }
    const air = signal(-20, 20);
    root.style.setProperty("--air", air);
    root.style.setProperty("--danger", signal(320, 345));
    root.style.setProperty("--warn", signal(25, 65));
    root.style.setProperty("--good", signal(135, 155));
    // Keep each platform's hue, adjusting lightness against its actual tinted tile.
    // This runs on appearance changes, never on status ticks or per rendered row.
    for (const [platform, original] of Object.entries({ twitch: "#bd91ff", youtube: "#ff7770", tiktok: "#25f4ee", kick: "#53fc18" })) {
      const [hue, saturation, lightness] = hsl(original);
      let colour = original;
      for (let step = 0; step <= 100; step++) {
        colour = fromHsl(hue, saturation, Math.max(0, Math.min(1, lightness + (dark ? 1 : -1) * step / 100)));
        const tint = hex(rgb(colour).map((value, index) => value * .18 + rgb(bg)[index] * .82));
        if (contrast(colour, tint) >= 3.05) break;
      }
      root.style.setProperty("--brand-" + platform, colour);
    }
    let ink = readable(raw, bg);
    if (contrast(ink, field) < 4.5) ink = readable(ink, field);
    root.style.setProperty("--iris", ink);
    root.style.setProperty("--focus", ink);
    const primary = readable(raw, bg, 3);
    root.style.setProperty("--primary", primary);
    root.style.setProperty("--on-primary", contrast(primary, "#FFFFFF") >= contrast(primary, "#000000") ? "#FFFFFF" : "#000000");
    root.style.setProperty("--iris-soft", raw + "20");
    document.querySelectorAll("[data-theme-choice]").forEach(e => e.setAttribute("aria-pressed", String(e.dataset.themeChoice === theme)));
    document.querySelectorAll("[data-accent]").forEach(e => e.setAttribute("aria-pressed", String(e.dataset.accent === palette)));
    const picker = document.getElementById("colourPicker");
    if (picker) {
      picker.hidden = editing === "theme" ? theme !== "custom" : palette !== "custom";
      const row = document.getElementById(editing === "theme" ? "appearance" : "accentChoices");
      // Re-inserting the slider while it is dragged cancels the drag.
      // Move the shared editor only when switching between Theme and Accent.
      if (picker.previousElementSibling !== row) row.after(picker);
      document.getElementById("colourHue").setAttribute("aria-label", translate(editing === "theme" ? "Theme colour" : "Accent colour"));
    }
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
    function swatch(parent, id, label, colour, kind) {
      const b = document.createElement("button");
      b.type = "button";
      b.dataset[kind] = id;
      label = t(label);
      b.setAttribute("aria-label", label);
      b.title = label;
      const dot = document.createElement("span");
      dot.className = "swatch";
      dot.style.background = colour;
      b.append(dot, document.createTextNode(label));
      parent.append(b);
      return b;
    }
    const all = {
      ...themes,
      system: ["System", "linear-gradient(90deg,#fafafa 50%,#141416 50%)"],
      custom: ["Custom", "conic-gradient(red,yellow,lime,cyan,blue,magenta,red)"]
    };
    for (const [id, [label, bg]] of Object.entries(all)) swatch($("appearance"), id, label, bg, "themeChoice").addEventListener("click", () => {
      theme = id;
      editing = "theme";
      write("mora.appearance", theme);
      apply();
      update();
    });
    for (const [id, [label, colour]] of Object.entries({
      ...palettes,
      custom: ["Custom", "conic-gradient(red,yellow,lime,cyan,blue,magenta,red)"]
    })) swatch($("accentChoices"), id, label, colour, "accent").addEventListener("click", () => {
      palette = id;
      editing = "accent";
      write("mora.accent", palette);
      apply();
      update();
    });
    function update() {
      const colour = editing === "theme" ? themeCustom : custom;
      const [h, s, v] = hsv(colour);
      $("colourHex").value = colour.toUpperCase();
      $("colourBrightness").value = Math.round(v * 100);
      // A grey has no hue; keep the slider where it was instead of jumping to red.
      if (s >= .05) $("colourHue").value = Math.round(h);
      const name = s < .1 ? v < .2 ? "near black" : v > .9 ? "white" : "grey" : h < 15 || h >= 345 ? "red" : h < 45 ? "orange" : h < 80 ? "yellow" : h < 160 ? "green" : h < 210 ? "cyan" : h < 260 ? "blue" : h < 295 ? "purple" : "pink";
      const label = colour.toUpperCase() + " · " + t(name);
      $("colourValue").textContent = label;
      $("colourHue").setAttribute("aria-valuetext", label);
      $("colourPreview").style.background = colour;
    }
    function choose(value) {
      if (editing === "theme") {
        themeCustom = value;
        theme = "custom";
        write("mora.themeCustom", themeCustom);
        write("mora.appearance", theme);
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
      const [, s, v] = hsv(editing === "theme" ? themeCustom : custom);
      choose(fromHsv(Number($("colourHue").value), s < .05 ? .6 : s, v));
    });
    $("colourBrightness").addEventListener("input", () => {
      const [h, s] = hsv(editing === "theme" ? themeCustom : custom);
      choose(fromHsv(h, s, Number($("colourBrightness").value) / 100));
    });
    function validate() {
      const value = $("colourHex").value;
      if (valid(value)) choose(value.toUpperCase());else {
        $("colourError").textContent = t("Enter a hex colour such as #5B5BD6.");
        $("colourHex").value = editing === "theme" ? themeCustom : custom;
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
      theme = defaultTheme;
      palette = defaultPalette;
      write("mora.appearance", theme);
      write("mora.accent", palette);
      apply();
      update();
    });
    if (theme === "custom") editing = "theme";
    apply();
    update();
  }
  window.MoraAppearance = { mount };
  apply();
})();
