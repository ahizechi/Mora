"use strict";
// What the chat and viewers docks share: the banner, the empty screen and the link to Mora.
// Each dock's own script says what to read and how to show it, through followMora().
const { t, count, number } = window.MoraSurface;
const presentation = window.MoraChatPresentation;
const $ = (id) => document.getElementById(id),
  token = new URLSearchParams(location.search).get("token") || "";
const ICONS = {
  alert: '<path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3"/><path d="M12 9v4"/><path d="M12 17h.01"/>',
  unlinked: '<path d="M9 17H7A5 5 0 0 1 7 7h2"/><path d="M15 7h2a5 5 0 0 1 4 8"/><path d="M8 12h4"/><path d="m2 2 20 20"/>',
};
let dock,
  expired = false,
  busy = false,
  seenReady = false,
  unreachableSince = 0,
  lostPosted = false,
  timer;

const el = (tag, cls, text) => {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (text !== undefined) n.textContent = text;
  return n;
};
const icon = (name) => {
  const node = presentation.svg(ICONS[name], "ic");
  node.setAttribute("viewBox", "0 0 24 24");
  return node;
};
// Written only when its words change, so a screen reader says it once.
function setBanner(title, detail) {
  const banner = $("banner"),
    text = el("div");
  text.append(el("b", "", title), el("span", "", detail));
  banner.hidden = false;
  if (banner.textContent === text.textContent) return;
  banner.replaceChildren(icon("alert"), text);
}
// Takes the place of the dock's content. `mark` is "busy", "unlinked" or nothing.
function setEmpty(title, detail, mark) {
  const box = $("empty"),
    heading = el("h2", "", t(title)),
    parts = [heading];
  if (mark) {
    const sign = el("span", mark === "busy" ? "busy" : "empty-icon");
    sign.setAttribute("aria-hidden", "true");
    if (mark === "busy") heading.prepend(sign);
    else {
      sign.append(icon(mark));
      parts.unshift(sign);
    }
  }
  if (detail) parts.push(el("p", "", t(detail)));
  box.replaceChildren(...parts);
  box.hidden = false;
  for (const id of dock.content) $(id).hidden = true;
}

// Reads one of Mora's dock addresses. A 403 means this dock's link was replaced.
async function ask(path, query) {
  const response = await fetch(path + "?" + new URLSearchParams({ token, ...query }), {
    signal: AbortSignal.timeout(5000),
    cache: "no-store",
  });
  if (response.status === 403) replaced();
  if (!response.ok) throw Error("unreachable");
  return response.json();
}
function replaced() {
  expired = true;
  for (const part of document.querySelectorAll("main > :not(h1)")) part.hidden = true;
  setEmpty(
    "This dock link was replaced",
    "Close OBS, then in Mora open Chat, then Dock, and select Add to OBS. Mora updates this dock for you.",
    "unlinked",
  );
}
function unreachable() {
  unreachableSince ||= Date.now();
  if (!lostPosted && Date.now() - unreachableSince >= 10_000) {
    lostPosted = true;
    parent.postMessage("lost", "*");
  }
  if (seenReady) dock.lost();
  else setEmpty("Can't reach Mora.", "Reconnecting by itself.");
}
async function refresh() {
  if (busy || document.hidden || expired) return;
  busy = true;
  try {
    const data = await dock.read();
    unreachableSince = 0;
    lostPosted = false;
    dock.show(data);
    if (!seenReady) {
      seenReady = true;
      parent.postMessage("ready", "*");
    }
  } catch {
    if (!expired) unreachable();
  } finally {
    busy = false;
    clearTimeout(timer);
    if (!expired) timer = setTimeout(refresh, dock.every);
  }
}
// `every`: milliseconds between reads. `read`: asks Mora. `show`: draws the answer. `lost`: Mora
// stopped answering after it had been shown. `content`: what the empty screen replaces.
function followMora(spec) {
  dock = spec;
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      clearTimeout(timer);
      void refresh();
    }
  });
  void refresh();
}
