"use strict";
// Lucide 0.468.0, ISC. Only the used SVG paths are bundled; see THIRD-PARTY-NOTICES.
(() => {
  const paths = {
  "arrow-up-right": '<path d="M6 18 18 6M6 6h12v12"/>',
  "monitor": "<rect width=\"20\" height=\"14\" x=\"2\" y=\"3\" rx=\"2\" />\n  <line x1=\"8\" x2=\"16\" y1=\"21\" y2=\"21\" />\n  <line x1=\"12\" x2=\"12\" y1=\"17\" y2=\"21\" />",
  "smartphone": "<rect width=\"14\" height=\"20\" x=\"5\" y=\"2\" rx=\"2\" ry=\"2\" />\n  <path d=\"M12 18h.01\" />",
  "radio": "<path d=\"M4.9 19.1C1 15.2 1 8.8 4.9 4.9\" />\n  <path d=\"M7.8 16.2c-2.3-2.3-2.3-6.1 0-8.5\" />\n  <circle cx=\"12\" cy=\"12\" r=\"2\" />\n  <path d=\"M16.2 7.8c2.3 2.3 2.3 6.1 0 8.5\" />\n  <path d=\"M19.1 4.9C23 8.8 23 15.1 19.1 19\" />",
  "chevron-right": "<path d=\"m9 18 6-6-6-6\" />",
  "check": "<path d=\"M20 6 9 17l-5-5\" />",
  "timer": "<line x1='10' x2='14' y1='2' y2='2'/><line x1='12' x2='15' y1='14' y2='11'/><circle cx='12' cy='14' r='8'/>",
  "triangle-alert": "<path d='m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3'/><path d='M12 9v4'/><path d='M12 17h.01'/>",
  "x": "<path d='M18 6 6 18'/><path d='m6 6 12 12'/>",
  "plus": "<path d='M5 12h14'/><path d='M12 5v14'/>",
  "minus": "<path d='M5 12h14'/>",
  "chevron-left": "<path d='m15 18-6-6 6-6'/>",
  "scissors": "<circle cx='6' cy='6' r='3'/><path d='M8.12 8.12 12 12'/><path d='M20 4 8.12 15.88'/><circle cx='6' cy='18' r='3'/><path d='M14.8 14.8 20 20'/>",
  "info": "<circle cx='12' cy='12' r='10'/><path d='M12 16v-4'/><path d='M12 8h.01'/>",
};
  // The solid shapes on tiles; every other icon is an outline.
  const solid = {
    monitor: '<rect x="2" y="3" width="20" height="14" rx="3"/><rect x="7" y="19" width="10" height="2.4" rx="1.2"/>',
    smartphone: '<path fill-rule="evenodd" d="M8.5 1.5h7a3 3 0 0 1 3 3v15a3 3 0 0 1-3 3h-7a3 3 0 0 1-3-3v-15a3 3 0 0 1 3-3zm1.7 16.7a1 1 0 0 0 0 2h3.6a1 1 0 0 0 0-2z"/>',
    radio: '<circle cx="12" cy="12" r="2.6"/><path fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" d="M7.6 16.4a6.2 6.2 0 0 1 0-8.8M16.4 7.6a6.2 6.2 0 0 1 0 8.8M4.5 19.5a10.6 10.6 0 0 1 0-15M19.5 4.5a10.6 10.6 0 0 1 0 15"/>',
    timer: '<path fill-rule="evenodd" d="M10 1h4a1.25 1.25 0 0 1 0 2.5h-4A1.25 1.25 0 0 1 10 1zm2 4a9 9 0 1 1 0 18 9 9 0 0 1 0-18zm-1.2 4v5.2a1.2 1.2 0 0 0 .5 1l3 2a1.2 1.2 0 0 0 1.3-2l-2.4-1.65V9a1.2 1.2 0 0 0-2.4 0z"/>',
  };
  function icon(name, filled = false) {
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    filled = filled && name in solid;
    svg.setAttribute("fill", filled ? "currentColor" : "none");
    svg.setAttribute("stroke", filled ? "none" : "currentColor");
    svg.setAttribute("stroke-width", "1.75");
    svg.setAttribute("stroke-linecap", "round");
    svg.setAttribute("stroke-linejoin", "round");
    svg.setAttribute("class", "ui-icon");
    svg.setAttribute("aria-hidden", "true");
    svg.setAttribute("focusable", "false");
    svg.innerHTML = filled ? solid[name] : paths[name] || paths.radio;
    return svg;
  }
  function tile(platform, fallback = "radio") {
    const tile = document.createElement("span");
    tile.className = "identity-tile";
    tile.setAttribute("aria-hidden", "true");
    const mark = window.MoraChatPresentation.MARKS[platform];
    if (mark) {
      tile.dataset.platform = platform;
      // TikTok's mark carries its cyan and red edges; the others are one colour.
      const edge = (colour, x, y) => `<g fill="${colour}" transform="translate(${x} ${y})">${mark}</g>`;
      const svg = window.MoraChatPresentation.svg(platform === "tiktok" ? edge("#25f4ee", -.45, -.35) + edge("#fe2c55", .45, .35) + mark : mark, "ui-icon platform-mark");
      svg.setAttribute("focusable", "false");
      tile.append(svg);
    } else tile.append(icon(fallback, true));
    return tile;
  }
  window.MoraIcons = { icon, tile };
})();
