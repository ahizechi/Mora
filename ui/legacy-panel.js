"use strict";

// Read older WebView preferences without changing them. The native store owns validation,
// runtime application and the one-time commit, even if a WebView reloads. Process exit before the write leaves the full import eligible next time.
window.MoraLegacyPanel = function legacyPanel(read, actions) {
  const max = Number(read("mora.maxDelay")), delay = Number(read("mora.delay"));
  const shortcuts = {};
  for (const action of actions) {
    const value = read("mora.sc." + action);
    if (value !== null) shortcuts[action] = value;
  }
  return {
    maxDelay: [60, 120, 180, 300].includes(max) ? Math.min(max, 180) : null,
    shortcuts,
    badge: read("mora.overlay") === "1",
    startDelay: Number.isInteger(delay) && delay >= 0 && delay <= 300 && delay % 2 === 0 ? Math.min(delay, 180) : 0,
    setupSeen: read("mora.setup.obs") === "1",
    encoder: read("mora.setup.app") === "slobs" ? "slobs" : "obs",
  };
};
