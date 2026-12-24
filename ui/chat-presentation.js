"use strict";
// Shared by the desktop preview and the self-contained OBS page. State changes are
// immediate; only presentation fades. The bounded map preserves surviving DOM nodes.
(function () {
  const HEX_COLOUR = /^#[0-9a-f]{6}$/i;
  const IMAGE_KEY = /^(?:ss-[a-fA-F0-9]{32}|n[tk]-[A-Za-z0-9_-]{1,80})$/;
  const IMAGE_URL = /^(?:data:image\/(?:png|gif|webp);base64,[A-Za-z0-9+/=]+|\/(?:tiktok\/)?e\/(?:ss-[a-fA-F0-9]{32}|n[tk]-[A-Za-z0-9_-]{1,80})\?token=[A-Za-z0-9%-]+)$/;
  const BADGE_KEY = /^ss-[a-fA-F0-9]{32}$/;
  const DATA_IMAGE = /^data:image\/(?:png|gif|webp);base64,[A-Za-z0-9+/=]+$/;

  const NS = "http://www.w3.org/2000/svg";
  // The platforms' own marks (shapes from Simple Icons, CC0), scaled from their 24 px grid. No image or network request is made.
  const MARKS = {
    twitch:
      '<path fill-rule="evenodd" transform="scale(.66667)" d="M11.571 4.714h1.715v5.143H11.57zm4.715 0H18v5.143h-1.714zM6 0L1.714 4.286v15.428h5.143V24l4.286-4.286h3.428L22.286 12V0zm14.571 11.143l-3.428 3.428h-3.429l-3 3v-3H6.857V1.714h13.714Z"/>',
    youtube:
      '<path fill-rule="evenodd" transform="scale(.66667)" d="M23.498 6.186a3.016 3.016 0 0 0-2.122-2.136C19.505 3.545 12 3.545 12 3.545s-7.505 0-9.377.505A3.017 3.017 0 0 0 .502 6.186C0 8.07 0 12 0 12s0 3.93.502 5.814a3.016 3.016 0 0 0 2.122 2.136c1.871.505 9.376.505 9.376.505s7.505 0 9.377-.505a3.015 3.015 0 0 0 2.122-2.136C24 15.93 24 12 24 12s0-3.93-.502-5.814zM9.545 15.568V8.432L15.818 12l-6.273 3.568z"/>',
    tiktok:
      '<path fill-rule="evenodd" transform="scale(.66667)" d="M12.525.02c1.31-.02 2.61-.01 3.91-.02.08 1.53.63 3.09 1.75 4.17 1.12 1.11 2.7 1.62 4.24 1.79v4.03c-1.44-.05-2.89-.35-4.2-.97-.57-.26-1.1-.59-1.62-.93-.01 2.92.01 5.84-.02 8.75-.08 1.4-.54 2.79-1.35 3.94-1.31 1.92-3.58 3.17-5.91 3.21-1.43.08-2.86-.31-4.08-1.03-2.02-1.19-3.44-3.37-3.65-5.71-.02-.5-.03-1-.01-1.49.18-1.9 1.12-3.72 2.58-4.96 1.66-1.44 3.98-2.13 6.15-1.72.02 1.48-.04 2.96-.04 4.44-.99-.32-2.15-.23-3.02.37-.63.41-1.11 1.04-1.36 1.75-.21.51-.15 1.07-.14 1.61.24 1.64 1.82 3.02 3.5 2.87 1.12-.01 2.19-.66 2.77-1.61.19-.33.4-.67.41-1.06.1-1.79.06-3.57.07-5.36.01-4.03-.01-8.05.02-12.07z"/>',
    kick:
      '<path fill-rule="evenodd" transform="scale(.66667)" d="M1.333 0h8v5.333H12V2.667h2.667V0h8v8H20v2.667h-2.667v2.666H20V16h2.667v8h-8v-2.667H12v-2.666H9.333V24h-8Z"/>',
  };
  const PLATFORM = {
    twitch: "Twitch",
    youtube: "YouTube",
    tiktok: "TikTok",
    kick: "Kick",
  };
  // Role badges are bundled glyphs keyed by role. Network URLs never reach this view.
  const GLYPH = {
    camera: '<path d="M2 4.5h7.5v7H2zM10.5 7l3.5-2.2v6.4L10.5 9z"/>',
    sword:
      '<path d="M12.8 2 14 3.2 8.4 8.8l1.3 1.3-1 1-1.3-1.3-2 2 .6.7-1 1-2.6-2.6 1-1 .7.6 2-2L4.9 7.3l1-1 1.3 1.3z"/>',
    wrench:
      '<path d="M13.6 4.6 11.4 6.8 9.2 4.6l2.2-2.2A3.5 3.5 0 0 0 7.2 7L2.4 11.8a1.3 1.3 0 0 0 1.8 1.8L9 8.8a3.5 3.5 0 0 0 4.6-4.2z"/>',
    diamond: '<path d="M4.5 2.5h7L14 6l-6 7.5L2 6z"/>',
    star: '<path d="m8 1.8 1.9 3.9 4.3.6-3.1 3 .7 4.3L8 11.6l-3.8 2 .7-4.3-3.1-3 4.3-.6z"/>',
    check:
      '<path fill-rule="evenodd" d="M8 1.5a6.5 6.5 0 1 1 0 13 6.5 6.5 0 0 1 0-13zm3.2 4.2-4 4.3-2-2-.9 1 2.9 2.9 4.9-5.3z"/>',
    gift: '<path d="M2 6h12v2.5H2zm1 3.5h4.3V14H3zm5.7 0H13V14H8.7zM8 5.5C6.6 3 4.2 2.8 4.2 4.2 4.2 5.3 6 5.5 8 5.5zm0 0c1.4-2.5 3.8-2.7 3.8-1.3 0 1.1-1.8 1.3-3.8 1.3z"/>',
    heart: '<path d="M8 14 2.4 8.6A3.3 3.3 0 0 1 8 4a3.3 3.3 0 0 1 5.6 4.6z"/>',
    gem: '<path d="M4 2.5h8L15 6.5 8 14 1 6.5z"/>',
    shield:
      '<path d="M8 1.5 13.5 3.5v4c0 3.3-2.3 5.8-5.5 7-3.2-1.2-5.5-3.7-5.5-7v-4z"/>',
  };
  const BADGE = {
    broadcaster: { glyph: "camera", bg: "#e91916", label: "Broadcaster" },
    moderator: { glyph: "sword", bg: "#00ad03", label: "Moderator" },
    lead_moderator: { glyph: "sword", bg: "#00ad03", label: "Lead moderator" },
    vip: { glyph: "diamond", bg: "#e005b9", label: "VIP" },
    subscriber: {
      glyph: "star",
      bg: "#8a4dff",
      label: (b, locale) => b.value ? locale.count(b.value, "Subscriber, {count} month", "Subscriber, {count} months") : locale.t("Subscriber"),
    },
    founder: { glyph: "star", bg: "#c79a2b", label: "Founder" },
    verified: { glyph: "check", bg: "#6b6e78", label: "Verified" },
    member: {
      glyph: "star",
      bg: "#2ba640",
      label: (b, locale) => b.value ? locale.count(b.value, "Member, {count} month", "Member, {count} months") : locale.t("Member"),
    },
    gifter: { glyph: "gift", bg: "#1f9e8a", label: "Gifted subs" },
    bits: {
      glyph: "gem",
      bg: "#7953bd",
      label: (b, locale) => b.value ? locale.t("Bits, {value}", { value: locale.number(b.value) }) : locale.t("Bits"),
    },
    staff: { glyph: "shield", bg: "#6b6e78", label: "Twitch staff" },
    admin: { glyph: "shield", bg: "#6b6e78", label: "Twitch admin" },
    turbo: { glyph: "star", bg: "#7953bd", label: "Turbo" },
    premium: { glyph: "star", bg: "#7953bd", label: "Prime Gaming" },
    artist: { glyph: "star", bg: "#7953bd", label: "Artist" },
    prediction: { glyph: "gem", bg: "#7953bd", label: "Prediction" },
    og: { text: "OG", bg: "#3a3d44", label: "OG" },
    fan: {
      glyph: "heart",
      bg: "#fe2c55",
      pill: true,
      label: (b, locale) => locale.t("Fan club level {value}", { value: locale.number(b.value) }),
    },
    gifter_level: {
      glyph: "gem",
      bg: "#5b6cff",
      pill: true,
      label: (b, locale) => locale.t("Gifter level {value}", { value: locale.number(b.value) }),
    },
    top: {
      text: "",
      bg: "#b8860b",
      pill: true,
      label: (b, locale) => locale.t("Top viewer No. {value}", { value: locale.number(b.value) }),
    },
  };
  // Platform-specific variants of shared roles.
  const VARIANT = {
    "youtube:moderator": { glyph: "wrench", bg: "#5e84f1" },
    "youtube:broadcaster": { glyph: "camera", bg: "#b08a00" },
    "kick:moderator": { glyph: "sword", bg: "#00a33a" },
    "kick:subscriber": { glyph: "star", bg: "#2e9e0c" },
    "tiktok:moderator": { glyph: "shield", bg: "#6b6e78" },
  };
  // Twitch assigns a default colour to users who never picked one.
  const TWITCH_DEFAULT = [
    "#FF0000",
    "#0000FF",
    "#008000",
    "#B22222",
    "#FF7F50",
    "#9ACD32",
    "#FF4500",
    "#2E8B57",
    "#DAA520",
    "#D2691E",
    "#5F9EA0",
    "#1E90FF",
    "#FF69B4",
    "#8A2BE2",
    "#00FF7F",
  ];
  function svg(inner, cls) {
    const el = document.createElementNS(NS, "svg");
    el.setAttribute("viewBox", "0 0 16 16");
    el.setAttribute("class", cls);
    el.setAttribute("aria-hidden", "true");
    el.innerHTML = inner; // constant local markup only; never message content
    return el;
  }
  function lum(hex) {
    const n = parseInt(hex.slice(1), 16);
    const c = [(n >> 16) & 255, (n >> 8) & 255, n & 255].map((v) => {
      v /= 255;
      return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
  }
  // Keep the chatter's colour but lift it until it reads on the dark pill (4.5:1).
  function readable(hex, light) {
    if (!HEX_COLOUR.test(hex || "")) return null;
    const bg = lum(light ? "#f7f7f9" : "#15161b");
    let [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
    for (let step = 0; step < 20; step++) {
      const h =
        "#" +
        [r, g, b]
          .map((v) => Math.round(v).toString(16).padStart(2, "0"))
          .join("");
      const ratio = light
        ? (bg + 0.05) / (lum(h) + 0.05)
        : (lum(h) + 0.05) / (bg + 0.05);
      if (ratio >= 4.5) return h;
      // Dark overlay: lift toward white. Light overlay: deepen toward black.
      [r, g, b] = [r, g, b].map((v) =>
        light ? v * 0.86 : v + (255 - v) * 0.12,
      );
    }
    return light ? "#000000" : "#ffffff";
  }
  function nameColour(m, light) {
    if (m.source === "twitch") {
      if (m.color) return readable(m.color, light);
      let h = 0;
      for (const ch of m.author) h = (h * 31 + ch.charCodeAt(0)) >>> 0;
      return readable(TWITCH_DEFAULT[h % TWITCH_DEFAULT.length], light);
    }
    if (m.source === "kick") return readable(m.color || "#8d9099", light);
    const kinds = (m.badges || []).map((b) => b.kind);
    if (m.source === "youtube") {
      if (kinds.includes("broadcaster")) return light ? "#8a6d00" : "#ffd600";
      if (kinds.includes("moderator")) return light ? "#3656cf" : "#7f9cf5";
      if (kinds.includes("member")) return light ? "#1b7a30" : "#3fc05a";
      return light ? "#55575f" : "#b9bbc3";
    }
    return light ? "#4a4d57" : "#c9ccd6"; // TikTok has no chosen name colour
  }
  const imageKey = value => typeof value === "string" && IMAGE_KEY.test(value);
  const imageUrl = value => typeof value === "string" && IMAGE_URL.test(value);
  function badgeLabel(b, def, locale) {
    if (typeof b.title === "string" && b.title.trim()) return b.title.slice(0, 160);
    return typeof def?.label === "function" ? def.label(b, locale) : locale.t(def?.label || "Twitch badge");
  }
  function badgeNode(source, b, loadImage = null, locale = window.MoraLocale.messages(document.documentElement.lang)) {
    if (typeof b.image === "string" && BADGE_KEY.test(b.image) && loadImage) {
      const fallback = badgeNode(source, {...b, image: null}, null, locale);
      if (!fallback) return null;
      Promise.resolve().then(() => loadImage(b.image)).then(url => {
        if (!imageUrl(url)) return;
        const img = document.createElement("img");img.alt = "";img.width = img.height = 15;
        img.onload = () => { fallback.className = "chat-badge art";fallback.style.background = "";fallback.replaceChildren(img); };
        img.src = url;
      }).catch(() => {});
      return fallback;
    }
    if (
      typeof b.image === "string" &&
      DATA_IMAGE.test(b.image) &&
      b.image.length < 90000
    ) {
      const el = document.createElement("span");
      el.className = "chat-badge art";
      const label = badgeLabel(b, BADGE[b.kind], locale);
      el.title = label;
      el.setAttribute("role", "img");
      el.setAttribute("aria-label", label);
      const img = document.createElement("img");
      img.onerror = () => {
        const fallback = badgeNode(source, {...b, image: null}, null, locale);
        if (fallback) el.replaceWith(fallback);
        else el.remove();
      };
      img.alt = "";
      img.width = 15;
      img.height = 15;
      el.append(img);
      img.src = b.image;
      return el;
    }
    const base = BADGE[b.kind];
    if (!base) return null;
    const def = Object.assign({}, base, VARIANT[source + ":" + b.kind] || {});
    const el = document.createElement("span");
    el.className = "chat-badge" + (def.pill ? " pill" : "");
    el.style.background = def.bg;
    const label = badgeLabel(b, def, locale);
    el.title = label;
    el.setAttribute("role", "img");
    el.setAttribute("aria-label", label);
    if (def.glyph) el.append(svg(GLYPH[def.glyph], "chat-badge-glyph"));
    if (def.text) el.append(def.text);
    if (def.pill && b.kind === "top") el.append(locale.t("No.{value}", { value: locale.number(b.value) }));
    else if (def.pill) el.append(String(b.value));
    return el;
  }

  // A chat GIF reads as its caption until the guarded local copy loads. It always plays, like
  // animated emotes: Windows animations may be off while chat GIFs still move.
  function gifNode(part, loadImage, onShown) {
    const caption = String(part.text || "");
    const node = document.createElement("span");
    node.className = "chat-gif";
    node.textContent = caption;
    if (!imageKey(part.key) || !loadImage) return node;
    const label = caption.replace(/^\[([^]*)\]$/, "$1").trim() || caption;
    Promise.resolve().then(() => loadImage(part.key)).catch(() => null).then(url => {
      if (!imageUrl(url)) return;
      const img = document.createElement("img");
      img.alt = label;
      img.decoding = "async";
      img.onload = () => {
        node.title = label;
        node.classList.add("loaded");
        node.replaceChildren(img);
        if (onShown) onShown(node);
      };
      img.src = url;
    });
    return node;
  }

  // An emote reads as its name until its picture, fetched by opaque key, loads.
  function emoteNode(part, {locale, providers = {}, loadImage = null}) {
    const emote = document.createElement("span");
    emote.className = "chat-emote" + (part.zero_width ? " zero" : "");
    emote.textContent = String(part.text || "");
    emote.title = `${part.text || locale.t("Emote")} · ${part.provider || locale.t("platform")}`;
    const setting = ["7tv", "bttv", "ffz"].includes(part.provider) ? part.provider : "native";
    if (providers[setting] === false || !imageKey(part.key) || !loadImage) return emote;
    Promise.resolve().then(() => loadImage(part.key)).catch(() => null).then(url => {
      if (!imageUrl(url)) return;
      const img = document.createElement("img");
      img.alt = String(part.text || "");
      img.width = img.height = 28;
      img.onload = () => emote.replaceChildren(img);
      img.onerror = () => img.remove();
      img.src = url;
    });
    return emote;
  }

  // The message text with its emotes and GIFs, for both the dock and the on-stream stack.
  function bodyNodes(message, emote, gif) {
    if (!Array.isArray(message.parts)) return [document.createTextNode(String(message.text || ""))];
    return message.parts.map(part =>
      part.kind === "emote" ? emote(part) : part.kind === "gif" ? gif(part) : document.createTextNode(String(part.text || "")));
  }

  // Chat events arrive as a code and its fields; each page words them in the viewer's language.
  const EVENT = {
    sub: "Subscribed", resub: "Resubscribed",
    giftupgrade: "Continued their gifted sub", primeupgrade: "Switched from Prime to a paid sub",
    announcement: "Announcement", viewermilestone: "Viewer milestone",
    superchat: "Super Chat", sticker: "Super Sticker", membership: "Membership",
    member: "Became a member", member_upgrade: "Upgraded their membership",
    gift_received: "Received a gifted membership", follow: "Followed", share: "Shared the LIVE", join: "Joined the LIVE", like: "Liked the LIVE",
  };
  const WITH_TIER = new Set(["sub", "resub", "member", "member_upgrade", "milestone", "giftmember", "gift_received"]);
  const TWITCH_TIER = /^(?:Prime|Tier [1-3])$/;
  function eventLabel(event, locale) {
    const {t, count} = locale, n = Number(event.count) || 0;
    let text = {
      resub: () => event.months ? count(event.months, "Subscribed for {count} month", "Subscribed for {count} months") : t("Resubscribed"),
      bits: () => count(n, "Cheered {count} bit", "Cheered {count} bits"),
      subgift: () => t("Gifted a sub to {recipient}", {recipient: event.recipient || ""}),
      submysterygift: () => count(n, "Gifted {count} sub", "Gifted {count} subs"),
      raid: () => count(n, "Raided with {count} viewer", "Raided with {count} viewers"),
      watchstreak: () => n ? count(n, "Watched {count} stream in a row", "Watched {count} streams in a row") : t("Watch streak"),
      bitsbadgetier: () => n ? count(n, "Earned the {count} bit badge", "Earned the {count} bits badge") : t("Bits milestone"),
      milestone: () => event.months ? count(event.months, "Member for {count} month", "Member for {count} months") : t("Member milestone"),
      giftmember: () => n ? count(n, "Gifted {count} membership", "Gifted {count} memberships") : t("Gift memberships"),
      gift: () => t("Sent {gift}", {gift: event.item || t("Gift")}),
    }[event.code]?.() ?? (EVENT[event.code] ? t(EVENT[event.code]) : "");
    if ((event.code === "gift" || event.code === "like") && n > 1) text += " ×" + locale.number(n);
    const details = [];
    if (WITH_TIER.has(event.code) && event.tier) details.push(TWITCH_TIER.test(event.tier) ? t(event.tier) : event.tier);
    if (event.amount) details.push(event.amount);
    return [text, ...details].filter(Boolean).join(" · ");
  }

  window.MoraChatPresentation = {MARKS, PLATFORM, nameColour, badgeNode, gifNode, emoteNode, bodyNodes, eventLabel, imageKey, imageUrl, svg};
})();
