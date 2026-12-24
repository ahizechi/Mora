"use strict";
(async () => {
  const TRAILING_SLASHES = /\/+$/,
    RTMP_SERVER = /^(rtmps?):\/\/([^\s/:]+)(:\d+)?(\/\S*)?$/i,
    KICK_INGEST_HOST = /\.global-contribute\.live-video\.net$/i,
    YOUTUBE_VIDEO_ID = /^[A-Za-z0-9_-]{11}$/,
    NON_DIGITS = /\D/g,
    LEADING_AT = /^@/,
    KEY_CODE = /Key([A-Z])/g,
    DIGIT_CODE = /Digit([0-9])/g,
    OBS_PORT = /^\d{1,5}$/;
  const $ = (id) => document.getElementById(id),
    TA = window.__TAURI__;
  const invoke = (command, args = {}) =>
    TA?.core?.invoke
      ? TA.core.invoke(command, args)
      : Promise.reject("Mora desktop connection is unavailable.");
  const native = TA?.window?.getCurrentWindow?.();
  const store = (key, value) => {
    try {
      if (value !== undefined) localStorage.setItem(key, value);
      return localStorage.getItem(key);
    } catch {
      return null;
    }
  };
  const panelRequest = invoke("get_panel_settings");
  const initialPanel = await panelRequest.catch(() => null);
  const locale = window.MoraLocale.start(
    await window.MoraLocale.load(initialPanel?.launch_language ?? initialPanel?.settings.language),
    value => invoke("set_panel_preferences", { language: value }),
    status => { if (status.textContent) reveal(status, 0); else status.getAnimations().forEach(a => a.cancel()); },
    initialPanel?.settings.language,
  );
  const { t, count: translatedCount, number, language, nativeMessage } = locale;
  const decimal = new Intl.NumberFormat(language, { minimumFractionDigits: 1, maximumFractionDigits: 1 });
  const text = (id, value) => {
    const el = $(id),
      next = String(value ?? "");
    if (el.textContent !== next) el.textContent = next;
  };
  const node = (tag, className, value) => {
    const el = document.createElement(tag);
    if (className) el.className = className;
    if (value !== undefined) el.textContent = value;
    return el;
  };
  const button = (label, className, action) => {
    const el = node("button", className, label);
    el.type = "button";
    el.addEventListener("click", action);
    return el;
  };
  const { icon, tile } = window.MoraIcons;
  function browserLink(el, label, accessible = label) {
    if (el.dataset.browserLabel !== label) {
      el.replaceChildren(document.createTextNode(label), icon("arrow-up-right"));
      el.dataset.browserLabel = label;
    }
    if (!el.hasAttribute("data-live-center"))
      el.setAttribute("aria-label", t("{label}, opens in your browser", { label: accessible }));
  }
  for (const el of document.querySelectorAll(".external-link")) {
    const label = el.textContent.trim();
    if (label) browserLink(el, label, el.getAttribute("aria-label") || label);
  }
  const reducedMotion = matchMedia("(prefers-reduced-motion: reduce)");
  function reveal(el, offset = 3) {
    if (!el || el.hidden || reducedMotion.matches) return;
    el.getAnimations().forEach(animation => animation.cancel());
    const duration = parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--motion")) || 140;
    const frames = offset ? [{ opacity: .45, transform: `translateY(${offset}px)` }, { opacity: 1, transform: "none" }] : [{ opacity: .45 }, { opacity: 1 }];
    el.animate(frames, { duration, easing: "ease-out" });
  }
  function moveIndicator(host, selected) {
    if (!host || !selected) return;
    let indicator = host.querySelector(":scope > .tab-indicator");
    const previous = indicator?.getBoundingClientRect();
    if (!indicator) {
      indicator = node("span", "tab-indicator");
      indicator.setAttribute("aria-hidden", "true");
      host.append(indicator);
    }
    indicator.getAnimations().forEach(animation => animation.cancel());
    const box = selected.getBoundingClientRect(), parent = host.getBoundingClientRect();
    indicator.style.left = `${box.left - parent.left}px`;
    indicator.style.top = `${box.top - parent.top}px`;
    indicator.style.width = `${box.width}px`;
    indicator.style.height = `${box.height}px`;
    if (previous?.width && !reducedMotion.matches) indicator.animate([
      { transform: `translate(${previous.left - box.left}px, ${previous.top - box.top}px) scaleX(${previous.width / box.width})` },
      { transform: "none" },
    ], { duration: 160, easing: "ease-out" });
  }
  // Tiles mark entities (outputs, chats, inputs). Settings lists carry none, so titles share one edge.
  document.querySelectorAll("details > summary").forEach(summary => summary.append(icon("chevron-right")));
  $("lastStreamEmpty").prepend(icon("inbox"));
  reducedMotion.addEventListener("change", event => {
    if (event.matches) document.getAnimations().forEach(animation => animation.cancel());
  });
  function syncIndicators() {
    moveIndicator($("navigation"), document.querySelector("#navigation [aria-current=page]"));
    document.querySelectorAll(".tabs[role=tablist]").forEach(host => {
      if (host.getClientRects().length) moveIndicator(host, host.querySelector("[aria-selected=true]"));
    });
  }
  window.addEventListener("resize", syncIndicators);
  // The first view is shown without show(), and Geist can finish loading after it.
  syncIndicators();
  void document.fonts.ready.then(syncIndicators);
  const labels = {
    twitch: "Twitch",
    youtube: "YouTube",
    tiktok: "TikTok",
    kick: "Kick",
  };
  const regions = window.MoraProviders.regions;
  // Message arrivals stay still in the panel; the on-stream overlay keeps its fades.
  const preview = new MoraChatView($("chatMessages"), { motion: false, locale, keep: 9 });
  preview.setEmoteLoader((key) => invoke("audience_emote_image", { key }));
  // Sample messages demonstrate the chosen look without displaying live comments.
  const SAMPLE_PEOPLE = [
    ["twitch", "mod_kira", "#1E90FF", [{ kind: "moderator" }, { kind: "subscriber", value: 26 }]],
    ["youtube", "Sam Rivera", null, [{ kind: "member", value: 5 }]],
    ["tiktok", "sunny.clips", null, [{ kind: "moderator" }, { kind: "fan", value: 18 }]],
    ["kick", "k_rogue", "#FF9D00", [{ kind: "og" }, { kind: "subscriber", value: 8 }]],
    ["twitch", "clutchfan", "#9ACD32", [{ kind: "vip" }, { kind: "subscriber", value: 12 }]],
    ["youtube", "Alex T.", null, [{ kind: "moderator" }]],
    ["kick", "vex_on_kick", "#72ACED", [{ kind: "moderator" }]],
    ["tiktok", "tt_marco", null, [{ kind: "top", value: 1 }, { kind: "gifter_level", value: 22 }]],
    ["twitch", "nightowl_77", "#FF4500", [{ kind: "subscriber", value: 3 }]],
    ["youtube", "Priya S.", null, [{ kind: "verified" }]],
    ["twitch", "pixelpaws", "#FF69B4", []],
    ["kick", "mintyk", "#DEB2FF", [{ kind: "gifter" }]],
    ["tiktok", "ella.plays", null, [{ kind: "fan", value: 4 }]],
  ];
  const SAMPLE_LINES = [
    "delay is on right?", "hello from the UK", "watching from TikTok, hi all",
    "that clutch was unreal", "W stream", "no stream sniping pls", "gg",
    "first time here 👋", "what rank is this?", "audio sounds great today",
    "came from the clip!", "🔥🔥🔥", "one more game!", "that timing was insane",
    "how long have you played?", "mods are on it today", "chat is moving today",
  ];
  const sampleChat = { messages: [], next: 0, timer: 0 };
  let testLivePreview = false;
  function sampleMessage() {
    const i = sampleChat.next++;
    const [source, author, color, badges] = SAMPLE_PEOPLE[i % SAMPLE_PEOPLE.length];
    return {
      seq: i - 1e9,
      source,
      author,
      color,
      badges,
      text: SAMPLE_LINES[(i * 7) % SAMPLE_LINES.length],
      at: 0,
    };
  }
  // Eight lines show; one more waits above the box so the next arrival scrolls a whole line.
  for (let i = 0; i < 9; i++) sampleChat.messages.push(sampleMessage());
  function sampleRunning() {
    return state.view === "chat" && !document.hidden && !$("chatMessagesPanel").hidden && (!testLivePreview || !state.messages.length);
  }
  function tickSample() {
    sampleChat.timer = 0;
    if (!sampleRunning()) return;
    sampleChat.messages.push(sampleMessage());
    sampleChat.messages = sampleChat.messages.slice(-9);
    renderMessages();
  }
  function scheduleSample() {
    if (sampleChat.timer || !sampleRunning()) return;
    // 0.9-2.4 s, from a fixed pattern rather than randomness.
    const wait = 900 + ((sampleChat.next * 617) % 1500);
    sampleChat.timer = setTimeout(tickSample, wait);
  }
  // Saved by the backend (chat-settings.json); see loadChatLook.
  let nameStyle = "platform";
  let bubbleLook = "dark";
  let twitchIdentity = { available: false, state: "unavailable", message: "" };
  let twitchTimer = null;
  let twitchBusy = false;
  let twitchBadgeStatus = "";
  function stripAction(label, action) {
    const el = button(t(label), "link", async () => {
      if (twitchBusy) return;
      twitchBusy = true;
      try { await action(); } catch (error) { toast(errorText(error)); }
      finally { twitchBusy = false; renderTwitchStrip(); }
    });
    if (label === "Open Twitch") {
      el.className = "external-link";
      browserLink(el, t(label));
    }
    el.disabled = twitchBusy;
    return el;
  }
  function renderTwitchStrip() {
    const strip = $("twitchBadgeRow"), unavailable = $("twitchBadgeUnavailable");
    const platformStyle = nameStyle === "original";
    strip.hidden = !platformStyle || !twitchIdentity.available;
    unavailable.hidden = !platformStyle || twitchIdentity.available;
    if (strip.hidden) return;
    strip.dataset.state = twitchIdentity.state;
    const actions = $("twitchBadgeActions"), status = $("twitchBadgeStatus");
    const message = nativeMessage(twitchIdentity.message || twitchBadgeStatus);
    if (twitchIdentity.state === "signed_in") {
      status.textContent = [t("Signed in as {login}", { login: twitchIdentity.login }), message].filter(Boolean).join(" · ");
      if (actions.firstElementChild?.textContent !== t("Sign out")) actions.replaceChildren(stripAction("Sign out", async () => {
        clearTimeout(twitchTimer);
        twitchIdentity = await invoke("twitch_identity_sign_out");
        twitchBadgeStatus = "";
        await pollChat(true);
      }));
    } else if (twitchIdentity.state === "waiting") {
      const code = node("span", "mono", twitchIdentity.user_code || "");
      status.replaceChildren(t("Enter this code at twitch.tv/activate"), " ", code, " · ", t("Waiting for Twitch…"), message ? " · " + message : "");
      if (actions.firstElementChild?.textContent !== t("Open Twitch")) actions.replaceChildren(stripAction("Open Twitch", () => invoke("twitch_identity_open")), stripAction("Cancel", async () => {
        clearTimeout(twitchTimer);
        twitchIdentity = await invoke("twitch_identity_cancel");
      }));
    } else {
      status.textContent = t(message);
      if (actions.firstElementChild?.textContent !== t("Sign in")) actions.replaceChildren(stripAction("Sign in", async () => {
        twitchIdentity = await invoke("twitch_identity_start");
        twitchTimer = setTimeout(() => void pollTwitchIdentity(), Math.max(5, twitchIdentity.interval || 5) * 1000);
      }));
    }
    for (const action of actions.querySelectorAll("button")) action.disabled = twitchBusy;
    status.hidden = !status.textContent;
    status.title = status.textContent;
  }
  async function pollTwitchIdentity() {
    clearTimeout(twitchTimer);
    if (twitchIdentity.state !== "waiting") return;
    try {
      twitchIdentity = await invoke("twitch_identity_poll");
      renderTwitchStrip();
    } catch (error) {
      toast(errorText(error));
    }
    if (twitchIdentity.state === "waiting")
      twitchTimer = setTimeout(
        () => void pollTwitchIdentity(),
        Math.max(5, twitchIdentity.interval || 5) * 1000,
      );
    else void pollChat(true);
  }
  // The example chat sits on the panel background, so its names are coloured for the panel's
  // tone; the on-stream bubble look only applies to the overlay.
  const panelTone = () => (document.documentElement.dataset.tone === "light" ? "light" : "dark");
  new MutationObserver(() => preview.setLook(panelTone())).observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-tone"],
  });
  function applyChatPresentation() {
    preview.setMode(nameStyle);
    preview.setLook(panelTone());
    document.querySelectorAll("[data-chat-style]").forEach((choice) => {
      choice.setAttribute(
        "aria-pressed",
        String(choice.dataset.chatStyle === nameStyle),
      );
    });
    document.querySelectorAll("[data-chat-look]").forEach((choice) => {
      choice.setAttribute(
        "aria-pressed",
        String(choice.dataset.chatLook === bubbleLook),
      );
    });
  }
  applyChatPresentation();
  $("chatMessagesPanel").addEventListener("click", (event) => {
    const choice = event.target.closest("[data-chat-style]");
    if (!choice) return;
    nameStyle = choice.dataset.chatStyle;
    applyChatPresentation();
    renderTwitchStrip();
    void invoke("audience_presentation", { nameStyle, bubbleLook }).catch(
      (error) => toast(errorText(error)),
    );
  });
  $("chatStreamPanel").addEventListener("click", (event) => {
    const choice = event.target.closest("[data-chat-look]");
    if (!choice) return;
    bubbleLook = choice.dataset.chatLook;
    applyChatPresentation();
    void invoke("audience_presentation", { nameStyle, bubbleLook }).catch(
      (error) => toast(errorText(error)),
    );
  });
  window.MoraAppearance.mount(t);
  // "Mora" then the version in mono, as one heading.
  const showVersion = version => $("installedVersion").replaceChildren("Mora ", node("span", "mono version", version));
  TA?.app?.getVersion?.().then(showVersion).catch(() => {});
  const notesDialog = $("releaseNotesDialog");
  let releaseNotes = null, notesTask = null, notesPhase = "loading";
  function renderReleaseNotes() {
    text("releaseNotesTitle", releaseNotes
      ? t("What's new in {version}", { version: releaseNotes.version }) : t("What's new"));
    text("releaseNotesStatus", notesPhase === "loading" ? t("Loading release notes…")
      : notesPhase === "error" ? t("Could not load release notes. Try again.")
      : !releaseNotes.notes.length ? t("Release notes are not available for this version.") : "");
    $("releaseNotesStatus").hidden = !$("releaseNotesStatus").textContent;
    $("retryReleaseNotes").hidden = notesPhase !== "error";
    $("releaseNotesList").replaceChildren(...(releaseNotes?.notes || []).map(note => node("li", "", t(note))));
  }
  function openReleaseNotes() {
    renderReleaseNotes();
    if (!notesDialog.open) {
      notesDialog.showModal();
    }
  }
  function maybeShowReleaseNotes() {
    if (notesPhase !== "ready" || !releaseNotes.notes.length || !state.snap
      || state.snap.broadcasting || state.update.blocking || document.hidden
      || document.querySelector("dialog[open]")) return;
    const seen = store("mora.whatsNewSeen");
    if (seen !== null && seen !== releaseNotes.version) openReleaseNotes();
  }
  function loadReleaseNotes() {
    if (notesTask || notesPhase === "ready") return notesTask;
    notesPhase = "loading";
    renderReleaseNotes();
    notesTask = invoke("get_release_notes").then(notes => {
      if (!notes || typeof notes.version !== "string" || !Array.isArray(notes.notes)
        || notes.notes.some(note => typeof note !== "string")) throw Error("Invalid release notes");
      releaseNotes = notes;
      showVersion(notes.version);
      notesPhase = "ready";
      if (store("mora.whatsNewSeen") === null) store("mora.whatsNewSeen", notes.version);
      renderReleaseNotes();
      maybeShowReleaseNotes();
    }).catch(() => {
      notesPhase = "error";
      renderReleaseNotes();
    }).finally(() => { notesTask = null; });
    return notesTask;
  }
  $("whatsNew").addEventListener("click", () => { openReleaseNotes(); void loadReleaseNotes(); });
  $("retryReleaseNotes").addEventListener("click", () => void loadReleaseNotes());
  function acknowledgeReleaseNotes() {
    if (releaseNotes) store("mora.whatsNewSeen", releaseNotes.version);
  }
  notesDialog.querySelector("form").addEventListener("submit", acknowledgeReleaseNotes);
  notesDialog.addEventListener("cancel", acknowledgeReleaseNotes);
  async function loadPanelSettings() {
    let panel = await panelRequest;
    if (panel.load_error) {
      text("panelLoadError", t(panel.load_error));
    } else if (!panel.saved) {
      try {
        const legacy = window.MoraLegacyPanel(store, Object.keys(shortcutIds));
        const warnings = await invoke("import_legacy_panel", { legacy });
        if (warnings.length) text("settingsError", t("Some older settings could not be restored. {details}", { details: warnings.map(errorText).join(" ") }));
      } catch (error) { text("settingsError", errorText(error)); }
      panel = await invoke("get_panel_settings");
    }
    const s = panel.settings;
    state.max = panel.max_delay; // Rust loads a saved value as one of the listed choices
    state.rateWarnBytes = panel.rate_warn_bytes;
    state.preview = s.start_delay;
    state.seen = s.setup_seen;
    state.encoder = s.encoder === "slobs" ? "slobs" : "obs";
    for (const action of Object.keys(shortcutIds)) shortcuts[action] = s.shortcuts[action] ?? "";
  }
  // Chat names, bubbles and the dock look are saved with the chat settings. Older versions
  // kept them in browser storage: import each one once, when the backend has none yet.
  async function loadChatLook() {
    const look = await invoke("audience_look");
    if (look.name_style && look.bubble_look) {
      nameStyle = look.name_style;
      bubbleLook = look.bubble_look;
    } else {
      nameStyle = store("mora.chatNames") === "original" ? "original" : "platform";
      bubbleLook = store("mora.chatBubbles") === "light" ? "light" : "dark";
      await invoke("audience_presentation", { nameStyle, bubbleLook });
    }
    if (look.dock_look) state.dockLook = look.dock_look;
    else {
      state.dockLook = store("mora.dockLook") === "light" ? "light" : "dark";
      await invoke("audience_dock_look", { look: state.dockLook });
    }
    applyChatPresentation();
  }
  const savePreferences = (preferences) =>
    invoke("set_panel_preferences", preferences).catch((error) => toast(errorText(error)));
  // Backend order of audience_snapshot's `remembered` channels.
  const chatSources = ["twitch", "youtube", "tiktok", "kick"];
  const state = {
    view: "live",
    snap: null,
    rateWarnBytes: Infinity, // from get_panel_settings
    update: { phase: "idle", blocking: false },
    providers: [],
    remembered: [],
    chatOverlayOn: false,
    dock: null,
    dockLook: "dark",
    dockAdded: false,
    messages: [],
    chatSettings: null,
    emoteStatus: {},
    alerts: null,
    obs: { state: "waiting", version: "", scenes: [], current: null, settings: { enabled: false, port: 4455, rules: [], other: "keep" } },
    cursor: null,
    identityRevision: null,
    max: 120,
    selected: 30,
    preview: 0,
    undo: null,
    change: null,
    showSetup: false,
    seen: false,
    encoder: "obs",
    stopped: false,
    lastStream: null,
    aitum: { state: "checking", version: "" },
  };
  let aitumPending = false, aitumSettingUp = false, aitumError = "", aitumActionError = false;
  const inputRows = () => state.snap?.inputs || [];
  // An input matters when an enabled output uses its orientation, or while it carries media.
  const inputUsed = (i) => i.connected || i.state === "ending" ||
    (state.snap?.destinations || []).some(d => d.enabled && (d.orientation || "landscape") === i.orientation);
  const inputName = (orientation) => t(orientation === "vertical" ? "Vertical" : "Landscape");
  const inputWaitText = (i) => i.state === "error" ? "Error" : i.orientation === "vertical" ? "Waiting for vertical video" : "Waiting for your stream";
  const ENDING_TEXT = "Sending the last seconds";
  function inputWaiting(d) {
    const input = inputRows().find(i => i.orientation === (d.orientation || "landscape"));
    return input && !input.connected && input.state === "waiting";
  }
  async function refreshAitum() {
    if (aitumPending) return;
    aitumPending = true; renderAitum();
    try { state.aitum = await invoke("aitum_status"); if (!aitumActionError) aitumError = ""; }
    catch (error) { state.aitum = { state: "error" }; if (!aitumActionError) aitumError = errorText(error); }
    finally { aitumPending = false; renderAitum(); }
  }
  // One checklist row: its state word, a dot by kind (done, todo, idle) and a ring that turns into a check.
  function setCheck(id, label, kind) {
    const el = $(id);
    el.textContent = label;
    el.dataset.state = kind;
    const ring = el.parentElement.querySelector(".check-number");
    ring.dataset.n ||= ring.textContent.trim();
    const done = kind === "done";
    if (ring.classList.contains("done") === done) return;
    ring.classList.toggle("done", done);
    ring.replaceChildren(done ? icon("check") : ring.dataset.n);
  }
  function renderAitum() {
    text("verticalSetupTitle", t(state.encoder === "slobs" ? "Vertical video with OBS and Aitum" : "Vertical video"));
    const phase = aitumError ? "error" : state.aitum?.state;
    const installed = ["detected", "waiting", "setup"].includes(phase);
    if (aitumPending) setCheck("aitumState", t(aitumSettingUp ? "Setting up…" : "Checking…"), "idle");
    else if (installed) setCheck("aitumState", t("Installed"), "done");
    else if (["offline", "auth"].includes(phase)) setCheck("aitumState", t("Needs OBS connection"), "idle");
    else setCheck("aitumState", t(({ missing: "Not detected", error: "Error" })[phase] || "Checking…"), ["missing", "error"].includes(phase) ? "todo" : "idle");
    $("getAitum").hidden = installed;
    $("aitumSetup").disabled = aitumPending;
    $("aitumError").hidden = !aitumError; text("aitumError", aitumError);
    const s = state.snap || {};
    const input = inputRows().find((i) => i.orientation === "vertical");
    const receiving = Boolean(input?.connected) || phase === "setup";
    setCheck("verticalStreamState", t(receiving ? "Receiving" : phase === "waiting" ? "Waiting for vertical stream" : "Not yet"), receiving ? "done" : "todo");
    $("copyVerticalKey").disabled = !s.vertical_publish_token;
    $("copyVerticalServer").disabled = !s.ingest_url;
    const gop = input?.connected ? input.gop_ms || 0 : 0;
    setCheck("verticalKeyframesState", gop ? t("Every {seconds} s", { seconds: decimal.format(gop / 1000) }) : t("Not yet"), gop ? gop > 4000 ? "todo" : "done" : "idle");
    const verticalOutputs = (s.destinations || []).filter((d) => d.orientation === "vertical");
    setCheck("verticalOutputState", verticalOutputs.length ? verticalOutputs.map((d) => d.name).join(", ") : t("None"), verticalOutputs.length ? "done" : "todo");
    $("verticalOutputsLink").hidden = verticalOutputs.length > 0;
  }
  function renderInputs() {
    const rows = inputRows().filter(inputUsed);
    $("liveInputStates").hidden = state.view !== "live" || state.showSetup || !rows.length || !state.snap?.running;
    $("liveInputStates").replaceChildren(...rows.map(i => {
      const row = node("span", i.connected ? "" : "input-wait");
      row.append(node("strong", "", inputName(i.orientation) + " · "), document.createTextNode(t(i.connected ? "Connected" : i.state === "ending" ? ENDING_TEXT : inputWaitText(i))));
      if (i.orientation === "vertical" && !i.connected && i.state !== "ending") {
        const setup = node("button", "link primary-link", t("Set up"));
        setup.type = "button";
        setup.addEventListener("click", () => show("setup"));
        row.append(" · ", setup);
      }
      return row;
    }));
  }
  let lastStreamPending = null;
  const formatStreamSummary = window.MoraStreamSummary({ t, count: translatedCount, language });
  function renderLastStream(id) {
    const host = $(id), summary = state.lastStream;
    $("lastStreamEmpty").hidden = Boolean(summary);
    host.hidden = !summary || (id === "lastStreamLive" && Boolean(state.snap?.broadcasting));
    if (!summary) { host.replaceChildren(); return; }
    const key = JSON.stringify(summary);
    if (host.dataset.summaryKey === key) return;
    host.dataset.summaryKey = key;
    const formatted = formatStreamSummary(summary);
    const dismiss = button(id === "lastStreamHistory" ? t("Dismiss") : "×", id === "lastStreamHistory" ? "link" : "clear", async () => {
      try {
        await invoke("dismiss_last_stream");
        state.lastStream = null;
        for (const target of [$("lastStreamLive"), $("lastStreamHistory")]) {
          target.dataset.summaryKey = "";
          target.hidden = true;
          target.replaceChildren();
        }
        $("lastStreamEmpty").hidden = false;
        (state.view === "live" ? (!$("goLive").hidden ? $("goLive") : document.querySelector('nav [data-goto="live"]')) : $("tabLastStream")).focus();
      } catch (error) { toast(errorText(error)); }
    });
    dismiss.setAttribute("aria-label", t("Dismiss last stream summary"));
    if (id === "lastStreamLive") {
      const view = button(t("View"), "link", () => {
        renderLastStream("lastStreamHistory"); show("health"); selectHealth("tabLastStream"); $("tabLastStream").focus();
      });
      host.replaceChildren(node("span", "", formatted.brief), view, dismiss);
      return;
    }
    const stats = node("div", "stats");
    stats.setAttribute("role", "list");
    for (const [index, [label, value]] of formatted.stats.entries()) {
      const stat = node("div", "stat");
      stat.setAttribute("role", "listitem");
      const figure = node("span", "stat-value num", value);
      if (index === 3 && formatted.problems) figure.classList.add("warn");
      stat.append(node("span", "stat-label", label), figure);
      stats.append(stat);
    }
    const heading = node("h2", "last-stream-title", t("Details"));
    const details = node("div", "list last-stream-lines");
    details.tabIndex = 0;
    details.setAttribute("role", "region");
    details.setAttribute("aria-label", t("Last stream details"));
    const rows = node("dl");
    for (const [label, value, problem] of formatted.rows) {
      const row = node("div", "item xs last-stream-row");
      row.append(node("dt", "", label), node("dd", problem ? "grow warn" : "grow", value));
      rows.append(row);
    }
    details.append(rows);
    const actions = node("div", "last-stream-actions");
    actions.append(button(t("Copy summary"), "link", () => void copy([
      formatted.title, ...formatted.rows.map(([label, value]) => t("{label}: {value}", { label, value: value.replaceAll("\n", "; ") })),
    ].join("\n"))), dismiss);
    host.replaceChildren(stats, heading, details, actions);
  }
  async function refreshLastStream() {
    if (lastStreamPending) return lastStreamPending;
    lastStreamPending = invoke("last_stream").then((summary) => {
      if (JSON.stringify(state.lastStream) !== JSON.stringify(summary)) {
        state.lastStream = summary;
        $("lastStreamLive").dataset.summaryKey = "";
        $("lastStreamHistory").dataset.summaryKey = "";
        renderLastStream("lastStreamLive");
        renderLastStream("lastStreamHistory");
      }
    }).catch(() => {}).finally(() => { lastStreamPending = null; });
    return lastStreamPending;
  }
  const outputNodes = new Map(),
    chatNodes = new Map(),
    outputDrafts = new Map(),
    chatDrafts = new Map(),
    changedOutputs = new Set(), changedChats = new Set();
  let outputEditing = null,
    outputService = "twitch",
    outputTrigger = null,
    outputBusy = false,
    chatEditing = null,
    chatTrigger = null,
    chatBusy = false,
    chatActionError = "";
  let tiktokManual = false, tiktokStatus = null, tiktokRead = null,
    tiktokOperation = null, tiktokCancelling = false, tiktokActionError = "", tiktokStatusError = "",
    gamePending = false, outputRevision = 0;
  let mainPromise = null,
    chatPromise = null,
    chatTimer = null,
    chatRevision = 0,
    delayQueue = Promise.resolve(),
    delayPending = 0,
    history = [];
  let dockBusy = false;
  let toastTimer,
    mainTimer,
    recording = null,
    restoreFocus = null;
  const shortcuts = { add: "Ctrl+Alt+KeyD", p60: "", p120: "", remove: "Ctrl+Alt+KeyR", ahead10: "", ahead30: "" };
  const shortcutIds = { add: "shortcutAdd", p60: "shortcutP60", p120: "shortcutP120", remove: "shortcutRemove", ahead10: "shortcutAhead10", ahead30: "shortcutAhead30" };
  const shortcutNames = { add: "Apply 30 s delay", p60: "Apply 60 s delay", p120: "Apply 2 min delay", remove: "Back to live", ahead10: "Skip 10 s", ahead30: "Skip 30 s" };
  const errorText = (error) => error?.fields && typeof error.message === "string" ? t(error.message, error.fields) :
    nativeMessage(typeof error === "string" ? error : typeof error?.message === "string" ? error.message : "The operation failed. Try again.");
  const toast = (message) => {
    text("toast", message);
    $("toast").classList.add("show");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => $("toast").classList.remove("show"), 4500);
  };
  async function copy(value) {
    if (!value) throw Error("No value");
    await navigator.clipboard.writeText(value);
    toast(t("Copied"));
  }
  function clock(ms) {
    const seconds = Math.max(0, Math.floor((ms || 0) / 1000));
    return [
      Math.floor(seconds / 3600),
      Math.floor(seconds / 60) % 60,
      seconds % 60,
    ]
      .map((n, i) => (i ? String(n).padStart(2, "0") : String(n)))
      .join(":");
  }
  function cap() {
    return state.snap?.running
      ? Math.max(
          0,
          Math.floor(
            (state.snap.achievable_max_delay_ms ?? state.max * 1000) / 1000,
          ),
        )
      : state.max;
  }
  function applied() {
    return state.snap?.running
      ? Math.max(0, (state.snap.target_ms || 0) / 1000)
      : state.preview;
  }
  // Bitrate in OBS's unit, to the nearest 100 kbps so a live reading does not flicker.
  function kbps(bytesPerSecond) {
    return number(Math.round((bytesPerSecond * 8) / 1e5) * 100);
  }
  function seconds(ms) {
    return Math.max(0, Math.ceil((Number(ms) || 0) / 1000));
  }
  function ending() {
    return state.snap?.conn === "ending";
  }
  const namedOutputStates = {
    Off: "{name} is off", Failed: "{name} failed", Ending: "{name} is ending",
    Connect: "Connect {name}", Waiting: "{name} is waiting", Live: "{name} is live",
    Reconnecting: "{name} is reconnecting", Connecting: "{name} is connecting", Ready: "{name} is ready",
  };
  function outputState(d) {
    if (!d.enabled) return "Off";
    if (d.tiktok && d.error) return "Failed";
    if (d.state === "ending" || (d.tiktok && d.state === "live" && state.snap?.broadcasting && state.snap?.conn === "ending")) return "Ending";
    if (d.tiktok && tiktokStatus && !tiktokStatus.username) return "Connect";
    // Before a broadcast the input line already says it waits for OBS; the output is ready.
    if (state.snap?.broadcasting && inputWaiting(d)) return "Waiting";
    if (d.state === "live") return "Live";
    if (d.state === "retrying" || d.state === "reconnecting")
      return "Reconnecting";
    if (d.state === "connecting") return "Connecting";
    if (d.error) return "Failed";
    return "Ready";
  }
  // The TikTok access messages point at controls inside the output editor. A closed row and
  // Health say where to act instead.
  const TIKTOK_ACCESS_ELSEWHERE = {
    "TikTok LIVE access through Streamlabs is not enabled for this account. Apply for access below, then check again after TikTok approves.": {
      row: "No TikTok LIVE access through Streamlabs yet. Open Edit to apply.",
      health: "No TikTok LIVE access through Streamlabs yet. Apply in Outputs.",
    },
    "Streamlabs needs you to sign in to TikTok again. Reconnect, then Mora checks your access.": {
      row: "Streamlabs needs you to sign in to TikTok again. Open Edit to reconnect.",
      health: "Streamlabs needs you to sign in to TikTok again. Reconnect in Outputs.",
    },
    "TikTok approved this account for stream keys only, not through Streamlabs. Switch this output to Stream key.": {
      row: "TikTok approved this account for stream keys only. Open Edit to switch to Stream key.",
      health: "TikTok approved this account for stream keys only. Switch to Stream key in Outputs.",
    },
  };
  function outputError(d, place) {
    if (!d.error) return "";
    const elsewhere = TIKTOK_ACCESS_ELSEWHERE[d.error]?.[place];
    return elsewhere ? t(elsewhere) : nativeMessage(d.error);
  }
  function outputProblem(d, place = "row") {
    if (!d.enabled) return "";
    const retrying = !d.key_rejected && ["retrying", "reconnecting"].includes(d.state);
    return [outputError(d, place), retrying ? t("Retrying automatically.") : ""].filter(Boolean).join(" ");
  }
  function hasReader() {
    return state.providers.some(
      (p) => p.state === "connecting" || p.state === "connected" || (p.source === "tiktok" && p.state === "waiting"),
    );
  }
  function configured(p) {
    return Boolean(p?.channel || (p && p.state !== "disconnected"));
  }
  function show(view, focus = true) {
    if (reducedMotion.matches) document.getAnimations().forEach(animation => animation.cancel());
    if (
      ![
        "live",
        "outputs",
        "chat",
        "health",
        "setup",
        "settings",
      ].includes(view)
    )
      return;
    // Setup is its own tab but shares the Live view, which also shows it on first run.
    const tab = view;
    const changed = (state.showSetup ? "setup" : state.view) !== view;
    state.showSetup = view === "setup";
    if (view === "setup") {
      view = "live";
      void refreshAitum(true);
    }
    if (view === "settings" && !$("settingsFlag").hidden) selectSettings("settingsTabAbout");
    state.view = view;
    if (view !== "outputs") { $("tiktokToken").value = ""; $("tiktokTokenFallback").open = false; }
    preview.setActive(view === "chat" && !$("chatMessagesPanel").hidden);
    if (view !== "chat")
      $("chatEditor")
        .getAnimations()
        .forEach((animation) => animation.cancel());
    document
      .querySelectorAll(".view")
      .forEach((el) => {
        el.hidden = el.id !== "view-" + view;
        if (el.hidden) el.getAnimations({ subtree: true }).forEach(animation => animation.cancel());
      });
    document.querySelectorAll("#navigation [data-goto]").forEach((el) => {
      if (el.dataset.goto === tab) el.setAttribute("aria-current", "page");
      else el.removeAttribute("aria-current");
    });
    render();
    moveIndicator($("navigation"), document.querySelector("#navigation [aria-current=page]"));
    $("view-" + view).querySelectorAll(".tabs[role=tablist]").forEach(host => moveIndicator(host, host.querySelector("[aria-selected=true]")));
    if (changed) reveal($("view-" + view), 0);
    if (focus) {
      const title = $("view-" + view).querySelector("h1,h2");
      title.tabIndex = -1;
      title.focus({ preventScroll: true });
    }
    if (view === "chat") {
      void pollChat(true);
      if (!$("chatDockPanel").hidden) void checkDockInObs();
    } else scheduleChat();
    if (view === "health") { void refreshHistory(); void refreshLastStream(); }
    if (view === "outputs" && (state.snap?.destinations || []).some(d => d.tiktok)) void refreshTikTok();
  }
  function renderTop() {
    const s = state.snap || {},
      on = Boolean(s.broadcasting),
      delivering = (s.destinations || []).some(
        (d) => d.enabled && d.state === "live",
      );
    const airing = on && delivering && s.output_started,
      label =
        s.conn === "starting"
          ? t("Starting in {delay} s", { delay: seconds(s.starting_in_ms) })
          : s.conn === "ending"
            ? t("Ending in {delay} s", { delay: seconds(s.ending_in_ms) })
            : on
              ? airing
                ? "On air"
                : "Connecting outputs"
              : s.running
                ? "Waiting for stream"
                : "Off";
    text("airLabel", t(label));
    text("airTime", on ? clock(s.elapsed_ms) : "");
    $("airLabel").parentNode.classList.toggle("on-air", airing);
    $("airDot").className =
      "dot" + (airing ? " on-air" : on ? " warning" : "");
    $("stopBroadcast").hidden = !on;
    text("stopBroadcast", t(ending() ? "End now" : "Stop"));
    $("stopBroadcast").setAttribute(
      "aria-description",
      t(ending()
        ? "End the broadcast now without the last delayed seconds"
        : "Stop Mora"),
    );
    $("topDelay").hidden = !airing || state.view === "live";
    text("topDelay", "· " + Math.round((s.delay_ms || 0) / 1000) + " s");
    $("outputsFlag").hidden = !(s.destinations || []).some(
      (d) =>
        d.enabled &&
        (d.error || ["retrying", "reconnecting"].includes(d.state)),
    );
    $("chatFlag").hidden = !state.providers.some((p) =>
      ["error", "paused"].includes(p.state),
    );
    $("healthFlag").hidden =
      !s.error && !(s.input_bytes_per_sec > state.rateWarnBytes) && !s.forced_cuts &&
      !s.timing_resets && !s.dropped_total && !s.catch_up_skips_total;
    const noUpdate = state.update.phase !== "deferred" && state.update.phase !== "error";
    $("settingsFlag").hidden = noUpdate;
    // About sits in a hidden view most of the time: write it only when it changes.
    if ($("aboutFlag").hidden !== noUpdate) $("aboutFlag").hidden = noUpdate;
  }
  function observedChecks() {
    const s = state.snap || {},
      checks = [];
    if (s.error) checks.push({ message: nativeMessage(s.error), kind: "warn" });
    // Only what Mora has measured; step 1 already gives the encoder settings to use.
    // With Aitum's vertical feed live too, name each input: they come from different encoders.
    const live = inputRows().filter((i) => i.connected && i.gop_ms > 0);
    const gops = live.length > 1
      ? live.map((i) => [inputName(i.orientation) + " · ", i.gop_ms])
      : s.gop_ms > 0 ? [["", s.gop_ms]] : [];
    for (const [label, gop] of gops)
      checks.push({
        message: label + t("Keyframes every {seconds} s", { seconds: decimal.format(gop / 1000) }),
        kind: gop > 4000 ? "warn" : "observed",
      });
    if (s.input_bytes_per_sec > 0)
      checks.push({
        message: t("Bitrate: {rate} Mbps", { rate: decimal.format(s.input_bytes_per_sec * 8 / 1e6) }),
        kind: s.input_bytes_per_sec > state.rateWarnBytes ? "warn" : "observed",
      });
    return checks;
  }
  let publishShown = false, readyError = "";
  function renderLive() {
    if (state.view !== "live") return;
    const s = state.snap || {},
      // Setup has its own tab (opened on first launch); Live always shows the delay.
      first = state.showSetup,
      on = Boolean(s.broadcasting),
      effective = applied(),
      actual = Math.max(0, Math.round((s.delay_ms || 0) / 1000));
    $("setupPanel").hidden = !first;
    $("delayPanel").hidden = first;
    $("liveSummary").hidden = first;
    const encoder = state.encoder === "slobs" ? "Streamlabs" : "OBS";
    text("setupPointTitle", t("Send {encoder} to Mora", { encoder }));
    text(
      "encoderPath",
      t(state.encoder === "slobs"
        ? "Settings → Stream → Stream to custom ingest"
        : "Settings → Stream → Service: Custom"),
    );
    document
      .querySelectorAll("[data-encoder]")
      .forEach((el) =>
        el.setAttribute(
          "aria-pressed",
          String(el.dataset.encoder === state.encoder),
        ),
      );
    text("ingestUrl", s.ingest_url || t("Loading server…"));
    // The key stays masked on a page streamers often capture; Copy always copies the real key.
    text("publishToken", s.publish_token ? (publishShown ? s.publish_token : "•".repeat(16)) : t("Loading key…"));
    $("showPublish").disabled = !s.publish_token;
    $("showPublish").setAttribute("aria-pressed", String(publishShown));
    text("showPublish", t(publishShown ? "Hide" : "Show"));
    renderAitum(); renderInputs(); renderObsConnection();
    $("copyServer").disabled = !s.ingest_url;
    $("copyPublish").disabled = !s.publish_token;
    const enabled = (s.destinations || []).filter((d) => d.enabled);
    text("setupOutputs", t(enabled.length ? "Outputs" : "Add an output"));
    $("setupOutputs").classList.toggle("primary-link", !enabled.length);
    $("setupOutputNames").hidden = !enabled.length;
    text("setupOutputNames", enabled.map((d) => d.name).join(", "));
    // A step's ring turns into a check once Mora has seen it done.
    const landscape = inputRows().find((i) => i.orientation === "landscape");
    const done = [Boolean(landscape?.connected || on), enabled.length > 0,
      on && !observedChecks().some((check) => check.kind === "warn")];
    document.querySelectorAll("#setupPanel .step-number").forEach((ring, index) => {
      if (ring.classList.contains("done") === done[index]) return;
      ring.classList.toggle("done", done[index]);
      ring.replaceChildren(done[index] ? icon("check") : String(index + 1));
    });
    text("setupStartTitle", t("Check {encoder} settings", { encoder }));
    // The targets show until Mora measures the landscape stream, then the measured values.
    const landscapeGop = landscape?.connected ? landscape.gop_ms || 0 : 0;
    const checks = [
      landscapeGop
        ? [t("Keyframes {seconds} s", { seconds: decimal.format(landscapeGop / 1000) }), landscapeGop > 4000 ? "warn" : "observed"]
        : [t("Keyframes 2 s"), "target"],
      s.input_bytes_per_sec > 0
        ? [t("{rate} kbps", { rate: kbps(s.input_bytes_per_sec) }), s.input_bytes_per_sec > state.rateWarnBytes ? "warn" : "observed"]
        : [t("CBR"), "target"],
      [t("H.264 + AAC"), landscape?.connected ? "observed" : "target"],
    ];
    $("setupChecks").replaceChildren(...checks.map(([message, kind]) => node("li", kind, message)));
    text("encoderOutput", t("Enhanced Broadcasting off"));
    $("encoderOutput").hidden = Boolean(landscape?.connected);
    // A relay error, or Mora failing to start, shows under step 3 until it clears.
    if (s.running) readyError = "";
    const setupProblem = s.error ? nativeMessage(s.error) : readyError;
    $("setupStatus").hidden = !setupProblem;
    text("setupStatus", setupProblem);
    const delayChanged = $("delayValue").textContent !== String(Math.round(effective));
    text("delayValue", Math.round(effective));
    if (delayChanged && state.view === "live") reveal($("delayValue").parentElement, 2);
    // While the last delayed seconds air after OBS stopped, the delay can no longer change
    // what viewers get; the next stream starts with the value shown.
    const locked = state.update.blocking || ending();
    document.querySelectorAll("[data-delay]").forEach((el) => {
      const n = Number(el.dataset.delay);
      el.disabled = n > cap() || locked;
      el.setAttribute("aria-pressed", String(n === effective));
    });
    $("decreaseDelay").disabled = effective <= 0 || locked;
    $("increaseDelay").disabled = effective + 2 > cap() || locked;
    const target = Math.round(effective);
    let sentence;
    if (s.conn === "ending")
      sentence = t("Stream stopped. Sending the last {delay} s to viewers.", { delay: seconds(s.ending_in_ms) });
    else if (s.conn === "starting")
      sentence = t("Viewers see nothing yet. Your stream starts in {start} s, {target} seconds behind.", { start: seconds(s.starting_in_ms), target });
    else if (on && s.output_started) {
      sentence = t("Viewers are {delay} seconds behind.", { delay: actual });
      if (target - actual > 2) {
        const wait = seconds((s.target_ms || 0) - (s.reachable_ms || 0));
        sentence +=
          wait > 2
            ? " " + t("Reaching {target} s in {wait} s.", { target, wait })
            : " " + t("Moving to {target} s.", { target });
      }
    } else
      sentence =
        effective === 0
          ? t("Starts with no delay")
          : t("Viewers will be {delay} seconds behind.", { delay: target });
    if (state.change && Date.now() - state.change.at < 10000)
      sentence = state.change.message;
    text("delaySentence", sentence);
    $("undoDelay").hidden = state.undo === null;
    const rate = Number(s.input_bytes_per_sec) || 0,
      limited = s.running && cap() < state.max;
    text(
      "delayLimit",
      limited
        ? t("Limited to {seconds} s. Your stream is {rate} kbps; set your bitrate to 8,000 kbps.", { seconds: cap(), rate: kbps(rate) })
        : rate > state.rateWarnBytes
          ? t("Up to {seconds} s. Your stream is {rate} kbps, above Twitch's 8,500 kbps limit. Set 8,000 kbps.", { seconds: cap(), rate: kbps(rate) })
          // Whole minutes read like the presets and the Longest delay choice ("2 min").
          : cap() % 60 === 0 ? t("Up to {minutes} min", { minutes: cap() / 60 }) : t("Up to {delay} s", { delay: cap() }),
    );
    $("delayLimit").classList.toggle("warn", limited || rate > state.rateWarnBytes);
    const problem =
      s.error || (inputRows().some(i => i.error) ? "An input needs attention. Open Health for recovery." : "") ||
      (!enabled.length ? "Add and switch on an output to go live." : "");
    text("liveProblem", t(problem));
    $("liveProblem").hidden = !problem;
    // OBS starts the broadcast; Mora only needs to be listening. The button exists solely to
    // turn Mora back on after Stop or a failed start, and says exactly that.
    const off = !on && !s.running && enabled.length > 0;
    $("goLive").hidden = !off;
    $("goLive").disabled = state.update.blocking;
    const hint = on || problem ? "" : off ? "Mora is off. Start it, then start streaming in OBS."
      : s.running ? "Start streaming in OBS to go live." : "";
    text("liveHint", t(hint));
    $("liveHint").hidden = !hint;
    $("lastStreamLive").hidden = first || on || !state.lastStream;
    if (!first && !on) renderLastStream("lastStreamLive");
    $("summaryOutputs").replaceChildren(
      ...(enabled.length
        ? enabled.map((d) => {
            const b = button(
              outputState(d) === "Live" ? d.name : t(namedOutputStates[outputState(d)], { name: d.name }),
              "",
              () => show("outputs"),
            );
            const dot = node(
              "span",
              "dot" + (d.error || d.state === "retrying" ? " warning" : ""),
            );
            dot.dataset.state = outputState(d).toLowerCase();
            dot.setAttribute("aria-hidden", "true");
            b.prepend(dot);
            return b;
          })
        : [button(t("Add output"), "", () => show("outputs"))]),
    );
    const added = state.providers.filter(configured),
      paused = added.filter((p) => p.state === "paused");
    text(
      "summaryChats",
      translatedCount(added.length, "{count} chat", "{count} chats") +
        (paused.length ? " · " + translatedCount(paused.length, "{count} paused", "{count} paused chats") : ""),
    );
    $("summaryUpdate").hidden = state.update.phase !== "deferred";
  }
  async function applyDelay(value, isUndo = false, relative = false) {
    delayPending++;
    delayQueue = delayQueue
      .catch(() => {})
      .then(async () => {
        if (state.update.blocking) return;
        await refresh();
        const before = applied(),
          n = Math.max(
            0,
            Math.min(
              cap(),
              Math.round((relative ? before + value : value) / 2) * 2,
            ),
          );
        if (n > 0) {
          await invoke("set_target", { secs: n });
          state.selected = n;
        }
        const shown = Math.max(0, Math.round((state.snap?.delay_ms || 0) / 1000));
        if (state.snap?.running) await invoke("set_delay", { secs: n });
        else state.preview = n;
        await savePreferences({ startDelay: n });
        await refresh();
        const after = applied();
        if (after !== before) {
          state.undo = isUndo ? null : before;
          state.change = {
            at: Date.now(),
            message: changeMessage(shown, after),
          };
        }
      })
      .catch((e) => toast(errorText(e)))
      .finally(() => {
        delayPending--;
        renderLive();
      });
    return delayQueue;
  }
  // What a delay change does for viewers, from the relay state after the change. `shown` is
  // the delay viewers had before it.
  function changeMessage(shown, after) {
    const s = state.snap || {};
    const target = Math.round(after);
    if (!s.broadcasting || !s.output_started)
      return after === 0
        ? t("Viewers will see you live.")
        : t("Viewers will be {delay} seconds behind.", { delay: target });
    if (after < shown) return t("Viewers skipped {seconds} s.", { seconds: shown - target });
    if (after > shown) {
      const wait = seconds((s.target_ms || 0) - (s.reachable_ms || 0));
      return wait > 2
        ? t("Reaching {target} s in {wait} s. Viewers will then see the last {seconds} s again.", { target, wait, seconds: target - shown })
        : t("Replaying the last {seconds} s to viewers.", { seconds: target - shown });
    }
    return t("Viewers are {delay} seconds behind.", { delay: shown });
  }
  let readyPromise = null;
  async function ensureReady() {
    if (readyPromise) return readyPromise;
    readyPromise = startReady().finally(() => {
      readyPromise = null;
    });
    return readyPromise;
  }
  async function startReady() {
    if (state.snap?.running || state.update.blocking) return;
    if (!(state.snap?.destinations || []).some((d) => d.enabled)) return;
    const wanted = state.preview;
    // Start with the delay already set, so a publish that arrives first is held for it.
    await invoke("start_saved", { maxDelay: state.max, delay: wanted });
    if (wanted > 0) await invoke("set_delay", { secs: wanted });
    await refresh();
  }
  async function refresh() {
    if (mainPromise) return mainPromise;
    mainPromise = (async () => {
      const obs = state.showSetup
        ? invoke("obs_scene_status").then(value => { state.obs = value; renderObsConnection(); })
            .catch(error => text("obsSceneLoadError", errorText(error)))
        : Promise.resolve();
      const tiktok = state.view === "outputs" && (managedEditor() || (state.snap?.destinations || []).some(d => d.tiktok))
        ? refreshTikTok() : Promise.resolve();
      try {
        const s = await invoke("get_state");
        const previous = state.snap;
        state.snap = s;
        if (!s.broadcasting && (!previous || previous.broadcasting)) void refreshLastStream();
        const verticalConnected = snapshot => snapshot?.inputs?.some(input => input.orientation === "vertical" && input.connected);
        if (!previous || (verticalConnected(s) && !verticalConnected(previous))) void refreshAitum();
        state.selected = Number(s.target_setting_secs) || state.selected;
        if (s.broadcasting) {
          if (!state.seen) void savePreferences({ setupSeen: true });
          state.seen = true;
        }
        if (s.running) state.preview = Math.max(0, (s.target_ms || 0) / 1000);
        render();
        followCloseAfterDrain();
        maybeShowReleaseNotes();
      } finally { await Promise.all([obs, tiktok]); }
    })()
      .catch(() => {
        text("liveProblem", t("Cannot read Mora status. Retrying…"));
        $("liveProblem").hidden = false;
      })
      .finally(() => {
        mainPromise = null;
      });
    return mainPromise;
  }
  function renderOutputs() {
    if (state.view !== "outputs") return;
    const rows = state.snap?.destinations || [];
    const removed = editingRemovedOutput();
    $("outputEditor").setAttribute("aria-busy", String(outputBusy));
    for (const id of ["cancelOutput", "removeOutput", "confirmOutputRemove"])
      $(id).disabled = outputBusy;
    for (const id of ["saveOutput", "keepOutput", "outputOrientation", "outputServer", "outputRegion", "tiktokAutomatic", "tiktokManual"])
      $(id).disabled = outputBusy || removed;
    $("outputName").disabled = outputBusy || removed;
    $("outputKey").disabled = outputBusy || removed || managedEditor();
    if (outputEditing !== null) renderOutputLiveWarn();
    document.querySelectorAll("[data-service]").forEach(button => { button.disabled = outputBusy || removed; });
    for (const [id, row] of outputNodes)
      if (!rows.some((d) => d.id === id)) {
        row.remove();
        reveal($("outputList"), 0);
        outputNodes.delete(id);
      }
    for (const d of rows) {
      let row = outputNodes.get(d.id);
      if (!row) {
        row = node("div", "item output-row");
        row.dataset.id = d.id;
        const toggle = button("", "switch", () => toggleOutput(d.id));
        toggle.setAttribute("role", "switch");
        const info = node("div", "grow output-copy");
        info.append(
          node("h2", "row-title output-name"),
          node("p", "sub mono output-host"),
          node("p", "sub output-lock"),
          node("p", "sub output-error warn"),
        );
        const status = node("span", "output-status");
        const secure = button("Use RTMPS", "output-rtmps", () => useRtmps(d.id));
        const edit = button("Edit", "link output-edit", () => openOutput(d.id, edit));
        row.append(tile(d.service), info, status, secure, edit, toggle);
        outputNodes.set(d.id, row);
        $("outputList").append(row);
        reveal(row);
      }
      const toggle = row.querySelector("[role=switch]");
      const edit = row.querySelector(".output-edit");
      const identity = row.querySelector(".identity-tile");
      const platform = d.service === "custom" ? "" : d.service;
      if ((identity.dataset.platform || "") !== platform) identity.replaceWith(tile(d.service));
      row.setAttribute("role", "group");
      row.setAttribute("aria-label", t("{name} output", { name: d.name }));
      const managed = managedEditor();
      row.hidden = managed && (rows.length >= 4 || $("tiktokTokenFallback").open) && d.id !== outputEditing;
      toggle.setAttribute("aria-checked", String(d.enabled));
      toggle.setAttribute("aria-label", t("Send to {name}", { name: d.name }));
      const locked = Boolean(d.tiktok && state.snap?.broadcasting);
      toggle.disabled = outputBusy || locked;
      const reason = row.querySelector(".output-lock");
      reason.id = "output-lock-" + d.id;
      reason.hidden = !locked;
      reason.textContent = locked ? t("To edit TikTok, stop streaming and let the delay finish.") : "";
      const problem = row.querySelector(".output-error");
      const waiting = outputState(d) === "Waiting"
        ? t(d.orientation === "vertical" ? "Waiting for vertical input" : "Waiting for landscape input") : "";
      const detail = outputProblem(d) || waiting;
      problem.hidden = !detail;
      // While it waits for its video, the reason takes the host line's place (the row keeps its height).
      row.querySelector(".output-host").hidden = Boolean(waiting) && !outputProblem(d);
      if (problem.textContent !== detail) problem.textContent = detail;
      if (locked) toggle.setAttribute("aria-describedby", reason.id);
      else toggle.removeAttribute("aria-describedby");
      const title = row.querySelector(".output-name");
      title.replaceChildren(node("span", "output-label", d.name));
      if (outputEditing !== d.id) title.append(" ", node("span", "output-orientation", inputName(d.orientation)));
      row.querySelector(".output-name").title = d.name;
      const upgradable = d.encrypted === false && ["twitch", "kick"].includes(d.service);
      row.querySelector(".output-host").classList.toggle("mono", !d.tiktok);
      row.querySelector(".output-host").textContent = d.tiktok
        ? (tiktokStatus?.username ? "@" + tiktokStatus.username : "Streamlabs") + (tiktokStatus?.encrypted === false ? t(" · not encrypted") : "")
        : d.host + (d.encrypted === false ? t(" · not encrypted") : "");
      row.querySelector(".output-host").title = d.encrypted === false
        ? t("{host}: plain RTMP sends the stream key unencrypted.", { host: d.host })
        : d.host;
      const secure = row.querySelector(".output-rtmps");
      secure.hidden = !upgradable || outputEditing === d.id;
      secure.disabled = outputBusy;
      secure.setAttribute("aria-label", t("Encrypt {name} with RTMPS", { name: d.name }));
      const status = row.querySelector(".output-status");
      const nextStatus = outputState(d);
      const changedStatus = status.dataset.state && status.dataset.state !== nextStatus.toLowerCase();
      status.textContent = t(nextStatus);
      status.dataset.state = nextStatus.toLowerCase();
      if (changedStatus) reveal(status, 0);
      status.title = d.error ? outputError(d, "row") : "";
      edit.textContent = t(d.key_rejected ? "Fix key" : "Edit");
      edit.setAttribute("aria-label", edit.textContent + " " + d.name);
      status.setAttribute(
        "aria-label",
        d.error ? t("{state}: {error}", { state: t(nextStatus), error: outputError(d, "row") }) : t(nextStatus),
      );
      status.classList.toggle(
        "warn",
        Boolean(d.error) || ["retrying", "reconnecting"].includes(d.state),
      );
      edit.hidden = outputEditing === d.id;
      edit.disabled = outputBusy;
      edit.setAttribute(
        "aria-expanded",
        String(outputEditing === d.id),
      );
    }
    // Rows keep the shared 52 px rhythm; only an open editor beside five or more rows
    // tightens them so the fixed window never scrolls (Add output with five did at 900x720).
    $("view-outputs").classList.toggle("compact", rows.length >= 5 && outputEditing !== null);
    $("addOutput").disabled = rows.length >= 8 || outputBusy;
    $("outputCap").hidden = rows.length < 8;
    $("outputAddRow").hidden = outputEditing === "new" || managedEditor();
    renderTikTok();
  }
  // Builds without TikTok through Streamlabs offer only the stream-key method.
  const managedAvailable = () => Boolean(state.snap?.tiktok_managed);
  // Vertical outputs only go live when Aitum Vertical sends Mora a second stream. Default to
  // it only once that is set up, so a new TikTok output cannot wait forever by default.
  const verticalReady = () =>
    inputRows().some((i) => i.orientation === "vertical" && i.connected) ||
    ["detected", "waiting", "setup"].includes(state.aitum?.state);
  function renderVerticalHint() {
    $("verticalHint").hidden =
      $("outputEditor").hidden || $("outputOrientation").value !== "vertical" || verticalReady();
  }
  function managedEditor() {
    return outputEditing !== null && outputService === "tiktok" && !tiktokManual;
  }
  function editingRemovedOutput() {
    return outputEditing !== null && outputEditing !== "new" && !state.snap?.destinations.some(d => d.id === outputEditing);
  }
  function refreshTikTok() {
    if (tiktokRead) return tiktokRead;
    tiktokRead = invoke("tiktok_status").then(value => {
      tiktokStatus = value; tiktokStatusError = "";
    }).catch(error => { tiktokStatusError = errorText(error); })
      .finally(() => { tiktokRead = null; renderOutputs(); });
    return tiktokRead;
  }
  function renderTikTok() {
    if (!managedEditor()) return;
    const pending = Boolean(tiktokOperation) || tiktokStatus?.phase === "connecting";
    const active = Boolean(state.snap?.broadcasting), user = tiktokStatus?.username;
    const error = tiktokActionError || tiktokStatusError || tiktokStatus?.error || "";
    text("tiktokAccount", user ? "@" + user : t("TikTok via Streamlabs"));
    const operationLabel = { tiktok_connect: "Connecting…", tiktok_login: "Opening browser…", tiktok_disconnect: "Disconnecting…", tiktok_confirm_ended: "Confirming…", tiktok_check_access: "Checking access…" };
    text("tiktokConnectionState", t(tiktokOperation ? operationLabel[tiktokOperation] : pending ? "Waiting for browser connection" : ""));
    $("tiktokConnectionState").hidden = !pending;
    // While the browser sign-in waits, Cancel replaces Connect; after a failure or timeout,
    // Connect comes back as "Try again".
    const waiting = !tiktokOperation && tiktokStatus?.phase === "connecting";
    $("tiktokCancelLogin").hidden = !waiting;
    $("tiktokCancelLogin").disabled = tiktokCancelling;
    $("tiktokConnect").hidden = waiting || Boolean(user && !error && !pending);
    browserLink($("tiktokConnect"), t(user ? "Reconnect" : error ? "Try again" : "Connect"));
    $("tiktokConnect").disabled = pending || outputBusy || Boolean(active && !user);
    $("tiktokConnect").setAttribute("aria-busy", String(pending));
    // Until Streamlabs is connected, Connect is the step that matters; Save waits behind it.
    $("tiktokConnect").classList.toggle("external-link", Boolean(user));
    $("tiktokConnect").classList.toggle("btn", !user);
    $("tiktokConnect").classList.toggle("primary", !user);
    $("saveOutput").classList.toggle("primary", Boolean(user) || !managedEditor());
    $("tiktokDisconnect").hidden = !user;
    $("tiktokDisconnect").disabled = pending || outputBusy || active || Boolean(tiktokStatus?.needs_recovery);
    $("tiktokTokenFallback").hidden = Boolean(user && !error && !pending);
    $("tiktokConnectToken").disabled = pending || outputBusy || Boolean(active && !user);
    $("tiktokToken").disabled = pending || outputBusy || Boolean(active && !user);
    const frozen = active || outputBusy || editingRemovedOutput();
    for (const id of ["tiktokTitle", "tiktokGame", "tiktokAudience", "outputName", "outputOrientation", "removeOutput"])
      $(id).disabled = frozen;
    $("tiktokFindGame").disabled = frozen || gamePending || !user;
    $("tiktokFindGame").textContent = t(gamePending ? "Finding…" : "Find");
    $("tiktokFindGame").setAttribute("aria-busy", String(gamePending));
    $("saveOutput").disabled = frozen || Boolean(tiktokOperation) || gamePending;
    $("tiktokActivity").hidden = !active;
    text("tiktokError", nativeMessage(error));
    $("tiktokAccessHelp").hidden = tiktokStatus?.can_be_live !== false;
    $("tiktokCheckAccess").disabled = active || pending || outputBusy;
    if (error && $("outputError").textContent === error) text("outputError", "");
    $("tiktokRecovery").hidden = !tiktokStatus?.needs_recovery || !error || tiktokStatus?.phase === "preparing";
    $("tiktokConfirmEnded").disabled = active || pending || outputBusy;
  }
  async function cancelTikTokLogin() {
    if (tiktokCancelling) return;
    tiktokCancelling = true; renderTikTok();
    try { await invoke("tiktok_cancel_login"); }
    catch (error) { tiktokActionError = errorText(error); }
    finally {
      tiktokCancelling = false;
      await refreshTikTok();
      renderTikTok();
      if (!$("tiktokConnect").hidden) $("tiktokConnect").focus();
    }
  }
  async function tiktokAction(command, args = {}) {
    if (tiktokOperation || tiktokStatus?.phase === "connecting") return;
    tiktokOperation = command; tiktokActionError = ""; renderTikTok();
    try { await invoke(command, args); }
    catch (error) { tiktokActionError = errorText(error); }
    finally {
      tiktokOperation = null;
      await Promise.all([refreshTikTok(), refresh()]);
      renderTikTok();
    }
  }
  async function findTikTokGame() {
    if (gamePending || !managedEditor() || state.snap?.broadcasting) return;
    const query = $("tiktokGame").value.trim(), revision = outputRevision;
    const search = query === t("Other") ? "" : query, searchFocus = document.activeElement;
    gamePending = true; tiktokActionError = ""; renderTikTok();
    try {
      const categories = await invoke("tiktok_categories", { query: search });
      if (revision !== outputRevision || !managedEditor() || $("tiktokGame").value.trim() !== query) return;
      $("tiktokGames").replaceChildren(new Option(t("Other"), t("Other")));
      $("tiktokGames").firstChild.dataset.category = "";
      for (const category of categories) {
        const option = new Option(category.full_name, category.full_name);
        option.dataset.category = category.game_mask_id;
        $("tiktokGames").append(option);
      }
      if (!search && categories.length) $("tiktokGame").value = "";
      if (document.activeElement === searchFocus) $("tiktokGame").focus();
      if (!categories.length) tiktokActionError = "No matching games. Try another name or choose Other.";
    } catch (error) { if (revision === outputRevision) tiktokActionError = errorText(error); }
    finally { gamePending = false; renderTikTok(); }
  }
  function selectedTikTokGame() {
    const name = $("tiktokGame").value.trim() || t("Other");
    const options = Array.from($("tiktokGames").options);
    const exact = options.find(option => option.value === name);
    if (exact) return exact;
    const matches = options.filter(option => option.value.toLowerCase() === name.toLowerCase());
    return matches.length === 1 ? matches[0] : undefined;
  }
  function saveOutputDraft() {
    if (outputEditing === null) return;
    const choice = selectedTikTokGame();
    outputDrafts.set(outputEditing, {
      name: $("outputName").value,
      key: $("outputKey").value,
      server: $("outputServer").value,
      region: $("outputRegion").value,
      service: outputService,
      orientation: $("outputOrientation").value,
      manual: tiktokManual,
      title: $("tiktokTitle").value,
      game: choice === $("tiktokGames").firstChild ? "Other" : choice?.value ?? $("tiktokGame").value,
      category: choice?.dataset.category,
      audience: $("tiktokAudience").value,
    });
  }
  // An empty name saves as the platform's name, numbered if that name is taken.
  function defaultOutputName() {
    const base = labels[outputService] || t("Custom");
    // Match validate_destinations, including its ASCII-only case folding.
    const fold = name => name.replace(/[A-Z]/g, letter => letter.toLowerCase());
    const taken = new Set((state.snap?.destinations || []).filter(d => d.id !== outputEditing).map(d => fold(d.name)));
    let name = base;
    for (let i = 2; taken.has(fold(name)); i++) name = base + " " + i;
    return name;
  }
  // A new key or server replaces a live output's connection, so its viewers see a short break.
  function renderOutputLiveWarn() {
    const d = (state.snap?.destinations || []).find((d) => d.id === outputEditing);
    const changing = $("outputKey").value.trim() || (!$("serverField").hidden && $("outputServer").value.trim());
    const show = Boolean(d && !managedEditor() && state.snap?.broadcasting && d.enabled && changing);
    $("outputLiveWarn").hidden = !show;
    if (show) text("outputLiveWarn", t("Saving reconnects {name}. Viewers there see a short break.", { name: d.name }));
  }
  function outputFields() {
    const fresh = outputEditing === "new";
    // A new output only needs its key: the name shows what an empty field saves as.
    $("outputName").placeholder = fresh ? defaultOutputName() : t("Output name");
    const managed = managedEditor();
    $("tiktokMethod").hidden = !fresh || outputService !== "tiktok" || !managedAvailable();
    $("tiktokAutomatic").setAttribute("aria-pressed", String(!tiktokManual));
    $("tiktokManual").setAttribute("aria-pressed", String(tiktokManual));
    $("tiktokManaged").hidden = !managed;
    $("outputManualFields").hidden = managed;
    $("tiktokKeyLiveCenter").hidden = managed || outputService !== "tiktok";
    $("outputKeyField").hidden = managed;
    $("outputKey").disabled = managed;
    for (const id of ["outputOrientation", "removeOutput", "saveOutput"]) $(id).disabled = outputBusy;
    $("outputServices").hidden = !fresh;
    $("regionField").hidden = !fresh || outputService !== "twitch";
    // Server-and-key services can change both (TikTok issues new ones for each LIVE), so the
    // server stays editable; empty keeps the saved one.
    $("serverField").hidden =
      managed || !["tiktok", "kick", "custom"].includes(outputService);
    $("outputServer").placeholder = !fresh
      ? t("Empty keeps saved server")
      : outputService === "kick"
        ? "rtmps://….global-contribute.live-video.net"
        : t("rtmp:// or rtmps://");
    $("outputKeyWhere").hidden = !fresh && !(outputService === "tiktok" && !managed);
    renderVerticalHint();
    text("outputKeyWhere", t(managed
      ? "Mora gets each stream's key from Streamlabs. Your TikTok account needs LIVE access there."
      : ({
          twitch: "Find the key in Twitch: Creator Dashboard → Settings → Stream → Primary Stream key.",
          youtube: "Find the key in YouTube Studio: Create → Go live, then copy the stream key.",
          tiktok: "Copy the Server URL and Stream key from TikTok LIVE Producer. TikTok makes new ones for each LIVE, so paste both again each time.",
          kick: "Find both in Kick: Creator Dashboard → Channel → Stream URL and Key.",
          custom: "Use the RTMP or RTMPS URL from your server, including its app path.",
        })[outputService]));
    $("removeOutput").hidden = fresh;
    $("outputEditorTitle").hidden = !fresh;
    $("saveOutput").classList.toggle("primary", !managed || Boolean(tiktokStatus?.username));
    renderOutputLiveWarn();
    $("outputKeyLabel").textContent = t("Stream key");
    $("outputKey").placeholder = t(fresh ? "Paste key" : "Saved · type a new key to replace it");
    document
      .querySelectorAll("[data-service]")
      .forEach((el) =>
        el.setAttribute(
          "aria-pressed",
          String(el.dataset.service === outputService),
        ),
      );
  }
  function openOutput(id, trigger) {
    if (outputBusy) return;
    saveOutputDraft();
    outputEditing = id;
    outputRevision++;
    tiktokActionError = "";
    outputTrigger = trigger;
    const d = (state.snap?.destinations || []).find((d) => d.id === id),
      draft = outputDrafts.get(id);
    outputService = draft?.service || d?.service || "twitch";
    tiktokManual = draft?.manual ?? (d ? !d.tiktok : !managedAvailable());
    $("tiktokTitle").value = draft?.title ?? d?.tiktok?.title ?? "";
    const game = draft?.game ?? d?.tiktok?.game ?? "Other";
    $("tiktokGame").value = game === "Other" ? t("Other") : game;
    $("tiktokGames").replaceChildren(new Option(t("Other"), t("Other")));
    $("tiktokGames").firstChild.dataset.category = "";
    const category = draft ? draft.category : d?.tiktok?.category;
    if (game !== "Other" && category !== undefined) {
      const choice = new Option(game, game); choice.dataset.category = category; $("tiktokGames").append(choice);
    }
    $("tiktokAudience").value = draft?.audience ?? (d?.tiktok?.adults_only ? "adults" : "everyone");
    $("tiktokToken").value = "";
    $("tiktokTokenFallback").open = false;
    $("outputName").value = draft?.name ?? d?.name ?? "";
    $("outputOrientation").value = draft?.orientation || d?.orientation || "landscape";
    $("outputKey").value = draft?.key || "";
    $("outputServer").value = draft?.server || "";
    $("outputRegion").value =
      draft?.region || store("mora.region") || "Auto - Nearest";
    $("outputConfirm").hidden = true;
    text("outputError", nativeMessage(d?.error || ""));
    $("outputEditor").hidden = false;
    if (id === "new") $("outputEditorHome").append($("outputEditor"));
    else outputNodes.get(id)?.after($("outputEditor"));
    outputFields();
    renderOutputs();
    reveal($("outputEditor"), 0);
    if (managedEditor()) { void refreshTikTok(); $("tiktokTitle").focus(); }
    else if (id === "new") (!$("serverField").hidden ? $("outputServer") : $("outputKey")).focus();
    else (d?.key_rejected ? $("outputKey") : $("outputName")).focus();
    // A long list can scroll: bring the whole form, Save included, into view.
    $("outputEditor").scrollIntoView({ block: "nearest" });
  }
  function closeOutput() {
    saveOutputDraft();
    outputRevision++;
    $("tiktokToken").value = "";
    $("tiktokTokenFallback").open = false;
    outputEditing = null;
    $("outputEditor").hidden = true;
    $("outputEditorHome").append($("outputEditor"));
    $("outputConfirm").hidden = true;
    renderOutputs();
    outputTrigger?.focus();
  }
  function outputUrl(key) {
    if (outputService === "twitch")
      return "rtmps://" + (regions[$("outputRegion").value] || regions["Auto - Nearest"]) + ":443/app/" + key;
    if (outputService === "youtube")
      return "rtmps://a.rtmps.youtube.com:443/live2/" + key;
    const server = $("outputServer").value.trim().replace(TRAILING_SLASHES, "");
    const parts = RTMP_SERVER.exec(server);
    if (!parts) throw "Server addresses must start with rtmp:// or rtmps://.";
    const [, scheme, host, port = "", path = ""] = parts;
    if (outputService === "kick") {
      // Kick shows its Amazon IVS ingest with or without :443 and /app. Always encrypt.
      if (!KICK_INGEST_HOST.test(host))
        throw "Use the Stream URL from Kick. It ends in global-contribute.live-video.net.";
      return "rtmps://" + host + (port || ":443") + (path || "/app") + "/" + key;
    }
    if (!path)
      throw "Add the app path from your service to the server URL (for example …/live or …/app).";
    return scheme.toLowerCase() + "://" + host + port + path + "/" + key;
  }
  async function useRtmps(id) {
    if (outputBusy) return;
    outputBusy = true;
    try {
      await invoke("use_rtmps", { id });
      await refresh();
      toast(t("Encrypted. The key now travels over RTMPS."));
    } catch (e) {
      toast(errorText(e));
    } finally {
      outputBusy = false;
      renderOutputs();
    }
  }
  async function toggleOutput(id) {
    const row = state.snap.destinations.find((d) => d.id === id);
    if (!row || outputBusy) return;
    const enabled = !row.enabled;
    outputBusy = true;
    try {
      await invoke("update_destination", { id, enabled });
      await refresh();
      if (enabled) {
        state.stopped = false;
        await ensureReady();
      }
    } catch (e) {
      toast(errorText(e));
      await refresh();
    } finally {
      outputBusy = false;
      renderOutputs();
    }
  }
  async function submitOutput(event) {
    event.preventDefault();
    if (outputBusy) return;
    const editing = outputEditing,
      key = $("outputKey").value.trim(),
      managed = managedEditor();
    let settings, name;
    text("outputError", "");
    try {
      if (managed && !tiktokStatus?.username) throw "Connect Streamlabs first.";
      if (managed && (state.snap?.broadcasting || gamePending || tiktokOperation)) return;
      if (managed) {
        const title = $("tiktokTitle").value.trim();
        if (!title) { $("tiktokTitle").focus(); throw "Enter a stream title."; }
        const choice = selectedTikTokGame();
        if (!choice) { $("tiktokGame").focus(); throw "Find and choose a game, or use Other."; }
        settings = { title, game: choice === $("tiktokGames").firstChild ? "Other" : choice.value, category: choice.dataset.category, adults_only: $("tiktokAudience").value === "adults" };
      }
      if (!managed && !key && (editing === "new" || $("outputServer").value.trim()))
        throw outputService === "custom" ? t("Paste the stream key from your server.") : t("Paste the stream key from {platform}.", { platform: labels[outputService] });
      const current = state.snap?.destinations.find(d => d.id === editing);
      if (!managed && !key && current?.key_rejected) {
        $("outputKey").focus(); throw current.error;
      }
      name = $("outputName").value.trim() || defaultOutputName();
      const args = managed
        ? { id: editing === "new" ? null : editing, name, orientation: $("outputOrientation").value, settings }
        : editing === "new"
          ? { name, url: outputUrl(key), orientation: $("outputOrientation").value }
          : $("outputServer").value.trim()
            ? { id: editing, name, url: outputUrl(key), orientation: $("outputOrientation").value }
            : { id: editing, name, key: key || null, orientation: $("outputOrientation").value };
      outputBusy = true;
      $("saveOutput").disabled = true;
      renderOutputs();
      await invoke(
        managed ? "save_tiktok_output" : editing === "new" ? "add_destination" : "update_destination",
        args,
      );
      store("mora.region", $("outputRegion").value);
      $("outputKey").value = "";
      outputDrafts.delete(editing);
      changedOutputs.delete(editing);
      outputEditing = null;
      outputRevision++;
      $("outputEditor").hidden = true;
      $("outputEditorHome").append($("outputEditor"));
      await refresh();
      if (!state.seen) await ensureReady();
      $("addOutput").focus();
    } catch (e) {
      if (editing === "new" && typeof e?.applied_id === "string") {
        await refresh();
        const applied = state.snap?.destinations.find(d => d.id === e.applied_id);
        if (applied) {
          outputEditing = applied.id; outputRevision++;
          $("outputName").value = applied.name;
          outputDrafts.delete("new");
          changedOutputs.delete("new");
          outputNodes.get(applied.id)?.after($("outputEditor"));
          outputFields();
        }
      }
      text("outputError", errorText(e));
    } finally {
      outputBusy = false;
      $("saveOutput").disabled = false;
      renderOutputs();
    }
  }
  function makeChatRows() {
    for (const source of Object.keys(labels)) {
      const row = node("div", "item chat-row");
      row.dataset.source = source;
      const info = node("div", "grow");
      info.append(
        node("h2", "row-title", labels[source]),
        node("p", "sub chat-channel"),
      );
      // Same anatomy as Outputs: status, Edit, switch. Remove lives in the editor.
      const edit = button(t("Edit"), "link chat-edit", () => chatEditing === source ? closeChat() : openChat(source, edit));
      edit.setAttribute("aria-label", t("Edit {provider} chat", { provider: labels[source] }));
      const identity = node("div", "grow identity-copy");
      identity.append(tile(source), info);
      const toggle = button("", "switch chat-toggle", () => toggleChat(source));
      toggle.setAttribute("role", "switch");
      toggle.setAttribute("aria-label", t("Enable {provider} chat", { provider: labels[source] }));
      row.append(identity, node("span", "output-status chat-status"), edit, toggle);
      chatNodes.set(source, row);
      $("chatList").append(row);
    }
  }
  // True while the editor adds a chat; its Platform select then lists the chats not yet added.
  let addingChat = false;
  function unaddedChats() {
    return chatSources.filter((source) => !configured(state.providers.find((p) => p.source === source)) && !state.remembered?.[chatSources.indexOf(source)]);
  }
  function renderAddChat() {
    const open = unaddedChats();
    if (addingChat && !open.includes(chatEditing)) addingChat = false;
    $("chatAddRow").hidden = !open.length || chatEditing !== null;
    $("addChat").setAttribute("aria-expanded", String(addingChat));
    $("addChat").disabled = chatBusy;
    $("chatPlatformField").hidden = !addingChat;
    const select = $("chatPlatform");
    if (select.dataset.sources !== open.join()) {
      select.dataset.sources = open.join();
      select.replaceChildren(...open.map((source) => new Option(labels[source], source)));
    }
    if (addingChat) select.value = chatEditing;
    select.disabled = chatBusy;
  }
  const CHANNEL_MARK = String.fromCharCode(0x2063);
  function renderChat() {
    renderOverlays();
    for (const [source, row] of chatNodes) {
      const p = state.providers.find((p) => p.source === source),
        exists = configured(p),
        sub = row.querySelector(".chat-channel");
      // Keyed chats come back from a restart as a prefilled name; Remove forgets it.
      const remembered =
        !exists && ["youtube", "tiktok"].includes(source)
          ? state.remembered?.[chatSources.indexOf(source)]
          : "";
      // The handle is set in mono and the status after it in sans, so the channel goes into
      // the translated sentence as a marker and keeps its place in every language.
      const handle = exists ? p.channel : remembered;
      let summary = exists
        ? p.channel ? CHANNEL_MARK : t("Connecting…")
        : remembered
          ? t("{channel} · add your key to reconnect", { channel: CHANNEL_MARK })
          : t("Not added");
      if (remembered && source === "youtube" && state.chatSettings?.youtube_no_key) summary = t("{channel} · reconnect without a key", { channel: CHANNEL_MARK });
      if (exists && source === "youtube" && !p.has_session_key && state.chatSettings?.youtube_no_key) summary += " · " + t("No key · may stop working");
      if (exists && p.state === "paused")
        summary +=
          " · " +
          t(p.limit === "daily"
            ? "paused, daily limit reached"
            : "paused, request limit reached");
      else if (exists && p.state !== "connected")
        summary += " · " + nativeMessage(p.message || p.state);
      if (exists && Number.isFinite(p.retry_seconds)) {
        summary += " · " + t("Retry in {seconds} s", { seconds: p.retry_seconds });
      }
      const plain = summary.replace(CHANNEL_MARK, handle || "");
      if (sub.title !== plain) {
        if (summary.includes(CHANNEL_MARK)) {
          const [before, after] = summary.split(CHANNEL_MARK);
          sub.replaceChildren(before, node("span", "mono", handle), node("span", "chat-state", after));
        } else sub.replaceChildren(node("span", "chat-state", summary));
      }
      sub.title = plain;
      const nextState = exists ? p.state : "off";
      const changedState = row.dataset.state && row.dataset.state !== nextState;
      row.dataset.state = nextState;
      // Connected is the one state without a message; the others explain themselves in the sub line.
      const status = row.querySelector(".chat-status");
      status.textContent = nextState === "connected" ? t("Connected") : "";
      status.dataset.state = nextState;
      if (changedState) reveal(row, 0);
      sub.classList.toggle(
        "warn",
        exists && ["error", "paused"].includes(p.state),
      );
      // Only chats you added are listed; "+ Add chat" offers the rest.
      row.hidden = !exists && !remembered;
      const edit = row.querySelector(".chat-edit");
      edit.disabled = chatBusy;
      // The label stays "Edit" while the form is open, so the row doesn't shift; the form's
      // Cancel closes it, and the pressed look shows which chat is open.
      edit.textContent = t("Edit");
      // The spoken name starts with the visible word (label in name).
      edit.setAttribute("aria-label", t("Edit {provider} chat", { provider: labels[source] }));
      edit.setAttribute(
        "aria-expanded",
        String(chatEditing === source),
      );
      const toggle = row.querySelector(".chat-toggle");
      toggle.hidden = !exists && !remembered;
      toggle.disabled = chatBusy;
      toggle.setAttribute("aria-checked", String(exists && !state.chatSettings?.disabled_sources?.[source]));
    }
    renderAddChat();
    $("removeChat").hidden = !chatEditing || (!configured(state.providers.find((p) => p.source === chatEditing)) && !state.remembered?.[chatSources.indexOf(chatEditing)]);
    $("removeChat").disabled = chatBusy;
    $("view-chat").classList.toggle("editing", chatEditing !== null);
    renderMessages();
  }
  function saveChatDraft() {
    if (chatEditing)
      chatDrafts.set(chatEditing, {
        channel: $("chatChannel").value,
        key: $("chatKey").value,
        mode: document.querySelector('input[name="youtubeMode"]:checked')?.value || "key",
      });
  }
  function openChat(source, trigger, adding = false) {
    if (chatBusy) return;
    saveChatDraft();
    addingChat = adding;
    chatEditing = source;
    chatTrigger = trigger;
    const draft = chatDrafts.get(source),
      p = state.providers.find((p) => p.source === source),
      remembered = configured(p)
        ? ""
        : state.remembered?.[chatSources.indexOf(source)] || "";
    const noKey = source === "youtube" && (draft?.mode === "no_key" || (!draft?.mode && state.chatSettings?.youtube_no_key));
    // Edit opens with the current channel filled in, so a small change needs no retyping (PA-2).
    $("chatChannel").value = draft?.channel || remembered || p?.channel || "";
    $("chatKey").value = draft?.key || "";
    $("youtubeMode").hidden = source !== "youtube";
    document.querySelector(`input[name="youtubeMode"][value="${noKey ? "no_key" : "key"}"]`).checked = true;
    renderChatKey(source, noKey, p?.has_session_key);
    text(
      "chatEditorTitle",
      t(configured(p) ? "Edit {provider}" : "Add {provider}", { provider: labels[source] }),
    );
    text("chatCurrent", configured(p) ? t("· now {channel}", { channel: p.channel }) : "");
    const placeholders = {
      twitch: "Channel name or twitch.tv link",
      youtube: "@handle or link",
      tiktok: "@username or tiktok.com link",
      kick: "Channel name or kick.com link",
    };
    $("chatChannel").placeholder = t(noKey ? "@handle or channel link" : placeholders[source]);
    text("chatChannelLabel", t({ twitch: "Channel", youtube: "Channel or video link", tiktok: "Username", kick: "Channel" }[source]));
    $("chatChannel").setAttribute(
      "aria-label",
      t(source === "youtube" ? "{provider} channel or live video" : "{provider} channel", { provider: labels[source] }),
    );
    text("saveChat", t(configured(p) || remembered ? "Save" : "Add chat"));
    text("chatError", "");
    $("chatEditor").hidden = false;
    // Editing opens under its row; adding opens where + Add chat was.
    if (adding) $("chatAddRow").before($("chatEditor"));
    else chatNodes.get(source).after($("chatEditor"));
    renderChat();
    reveal($("chatEditor"), 0);
    $("chatChannel").focus();
    if (source === "tiktok" && managedAvailable() && !draft?.channel && !remembered && !configured(p)) {
      void refreshTikTok().then(() => {
        if (chatEditing !== source || $("chatChannel").value || !tiktokStatus?.username) return;
        $("chatChannel").value = tiktokStatus.username;
        if (document.activeElement === $("chatChannel")) $("chatKey").focus();
      });
    }
  }
  for (const radio of document.querySelectorAll('input[name="youtubeMode"]')) radio.addEventListener("change", () => {
    if (chatEditing !== "youtube") return;
    const p = state.providers.find((p) => p.source === "youtube");
    renderChatKey("youtube", radio.value === "no_key", p?.has_session_key);
    $("chatChannel").placeholder = t(radio.value === "no_key" ? "@handle or channel link" : "@handle or link");
    saveChatDraft();
  });
  const chatCredentials = {
    tiktok: {
      label: "Euler Stream API key", saved: "Using saved Euler Stream key",
      help: "TikTok chat comes through Euler Stream, a separate service. Sign in there, copy your API key and paste it here. Mora keeps it in Windows Credential Manager.",
      action: "Get an Euler Stream key",
    },
    youtube: {
      label: "YouTube Data API key", saved: "Using saved YouTube API key",
      help: "Enable YouTube Data API v3 in Google Cloud. The key is saved in Windows Credential Manager.",
      action: "Get a YouTube key",
    },
  };
  function renderChatKey(source, noKey, saved) {
    const credential = chatCredentials[source];
    const show = Boolean(credential) && !noKey;
    $("chatKeyField").hidden = !show;
    $("chatKeyHelp").hidden = !show || saved;
    if (show && !saved) $("chatKey").setAttribute("aria-describedby", "chatKeyHelpText");
    else $("chatKey").removeAttribute("aria-describedby");
    if (!show) return;
    text("chatKeyLabel", t(credential.label));
    $("chatKey").placeholder = saved ? t(credential.saved) : "";
    text("chatKeyHelpText", t(saved ? credential.saved : credential.help));
    browserLink($("chatKeyGet"), t(credential.action));
  }
  $("chatKeyGet").addEventListener("click", () => {
    void invoke("audience_key_help", { source: chatEditing }).catch((e) => text("chatError", errorText(e)));
  });
  function closeChat() {
    saveChatDraft();
    chatEditing = null;
    addingChat = false;
    $("chatEditor")
      .getAnimations()
      .forEach((animation) => animation.cancel());
    $("chatEditor").hidden = true;
    $("chatEditorHome").append($("chatEditor"));
    renderChat();
    (chatTrigger?.getClientRects().length ? chatTrigger : $("addChat")).focus();
  }
  async function submitChat(event) {
    event.preventDefault();
    if (chatBusy) return;
    const source = chatEditing,
      channel = $("chatChannel").value.trim(),
      video =
        source === "youtube" && document.querySelector('input[name="youtubeMode"]:checked')?.value !== "no_key" && YOUTUBE_VIDEO_ID.test(channel)
          ? channel
          : "";
    const current = state.providers.find((p) => p.source === source),
      mode = document.querySelector('input[name="youtubeMode"]:checked')?.value || "key";
    // Saving the channel it already reads, with no new key, changes nothing: close without
    // reconnecting that chat.
    if (configured(current) && channel === current.channel && !$("chatKey").value.trim()
      && (source !== "youtube" || (mode === "no_key") === Boolean(state.chatSettings?.youtube_no_key))) {
      closeChat();
      return;
    }
    chatBusy = true;
    chatRevision++;
    $("saveChat").disabled = true;
    chatActionError = "";
    text("chatError", "");
    try {
      await invoke("audience_connect", {
        input: {
          source,
          channel: video ? "" : channel,
          video,
          api_key: ["youtube", "tiktok"].includes(source)
            && !(source === "youtube" && document.querySelector('input[name="youtubeMode"]:checked')?.value === "no_key")
            ? $("chatKey").value.trim()
            : "",
          mode: source === "youtube" ? document.querySelector('input[name="youtubeMode"]:checked')?.value || "key" : "",
        },
      });
      $("chatKey").value = "";
      saveChatDraft();
      changedChats.delete(source);
      closeChat();
      await pollChat(true);
    } catch (e) {
      text("chatError", errorText(e));
    } finally {
      chatBusy = false;
      $("saveChat").disabled = false;
      renderChat();
    }
  }
  async function toggleChat(source) {
    if (chatBusy) return;
    const provider = state.providers.find(p => p.source === source);
    const enabled = configured(provider) && !state.chatSettings?.disabled_sources?.[source];
    if (!enabled && source === "youtube" && !state.chatSettings?.youtube_no_key && !provider?.has_session_key) {
      openChat(source, chatNodes.get(source).querySelector(".chat-toggle"));
      return;
    }
    chatBusy = true;
    chatActionError = "";
    chatRevision++;
    renderChat();
    try {
      await invoke("audience_set_enabled", { source, enabled: !enabled });
      await pollChat(true);
    } catch (error) {
      chatActionError = errorText(error);
      text("chatStatusError", chatActionError);
    } finally {
      chatBusy = false;
      renderChat();
    }
  }
  async function removeChat(source) {
    if (chatBusy) return;
    chatBusy = true;
    chatActionError = "";
    chatRevision++;
    try {
      await invoke("audience_disconnect", { source });
      changedChats.delete(source);
      const draft = chatDrafts.get(source);
      if (draft) draft.key = "";
      if (chatEditing === source) {
        $("chatKey").value = "";
        closeChat();
      }
      await pollChat(true);
    } catch (e) {
      text("chatStatusError", errorText(e));
    } finally {
      chatBusy = false;
      renderChat();
      const edit = chatNodes.get(source).querySelector(".chat-edit");
      (edit.getClientRects().length ? edit : $("addChat")).focus();
    }
  }
  function renderMessages() {
    if (state.view !== "chat") return;
    const sample = !testLivePreview || !state.messages.length;
    $("chatSample").hidden = !sample;
    text("chatSample", t("Example chat"));
    $("chatMessages").setAttribute("aria-label", t(sample ? "Example messages" : "Incoming messages"));
    const settings = state.chatSettings || {};
    preview.setEmoteProviders(settings.emote_providers || {});
    // The on-stream source policy applies to real comments, not these local examples.
    preview.update(sample ? sampleChat.messages : state.messages);
    scheduleSample();
  }
  const CHAT_KINDS = {
    twitch: [["msg", "Messages"], ["sub", "Subs"], ["gift", "Gifts"], ["bits", "Bits"], ["raid", "Raids"], ["announce", "Announcements"]],
    youtube: [["msg", "Messages"], ["superchat", "Super Chats"], ["sticker", "Super Stickers"], ["member", "Memberships"], ["giftmember", "Gift memberships"]],
    tiktok: [["msg", "Messages"], ["gift", "Gifts"], ["like", "Likes"], ["follow", "Follows"], ["share", "Shares"], ["join", "Joins"]],
    kick: [["msg", "Messages"], ["sub", "Subs"]],
  };
  let filterSurface = "dock", filterPlatform = "twitch";
  function defaultChatSettings() {
    // Shown only until the first snapshot; saving waits for Rust's settings.
    return { dock: { kinds: {}, gift_min_coins: 0 }, on_stream: { kinds: {}, gift_min_coins: 0 }, hide_bots: false, hidden_people: [], highlight_name: true, highlight_words: [], dock_text: "M", emote_providers: {}, youtube_no_key: false, on_stream_sources: {}, follow_twitch_rules: true, hide_marks_on_stream: false };
  }
  function chatKindOn(settings, surface, platform, kind) {
    // Rust sends every kind resolved (ChatSettings::resolved).
    return settings[surface]?.kinds?.[`${platform}.${kind}`] !== false;
  }
  let chatSettingsQueue = Promise.resolve();
  function saveChatSettings(change) {
    chatSettingsQueue = chatSettingsQueue.then(async () => {
      try {
        if (!state.chatSettings) await pollChat(true);
        if (!state.chatSettings) throw new Error(t("Chat settings are still loading."));
        const next = structuredClone(state.chatSettings);
        change(next);
        await invoke("audience_set_settings", { settings: next });
        state.chatSettings = next;
        text("chatSettingsError", "");
        renderChatSettings();
        await pollChat(true);
        return true;
      } catch (error) {
        const message = errorText(error);
        text("chatSettingsError", message === state.settingsLoadError ? "" : message);
        return false;
      }
    });
    return chatSettingsQueue;
  }
  // A kind check: a pressed toggle drawn as a small checkbox (What shows in the dock / on stream).
  function kindCheck(label, value, onClick) {
    const check = button("", "kind-check", onClick), box = node("span", "box");
    box.setAttribute("aria-hidden", "true"); box.append(icon("check"));
    check.append(box, document.createTextNode(label));
    check.setAttribute("aria-pressed", String(value));
    return check;
  }
  function platformMark(platform) {
    const mark = window.MoraChatPresentation.MARKS[platform];
    const svg = window.MoraChatPresentation.svg(mark, "ui-icon platform-mark");
    svg.setAttribute("aria-hidden", "true"); svg.setAttribute("focusable", "false");
    return svg;
  }
  // Chat settings rows carry the same neutral icon tile as Settings rows.
  function rowTile(name) {
    const span = node("span", "identity-tile");
    span.setAttribute("aria-hidden", "true"); span.append(icon(name));
    return span;
  }
  // A status line under a row: a word with an icon, amber for a problem, muted for information.
  function rowNote(message, warn) {
    const line = node("p", "row-note" + (warn ? " warn" : ""));
    line.append(icon(warn ? "triangle-alert" : "info"), node("span", "", message));
    return line;
  }
  function settingsSwitch(label, value, onClick, tileName) {
    label = t(label);
    const row = node("div", "item s");
    const copy = node("div", "grow");
    copy.append(node("h3", "", label));
    if (tileName) row.append(rowTile(tileName));
    row.append(copy);
    const toggle = button("", "switch", onClick);
    toggle.setAttribute("role", "switch"); toggle.setAttribute("aria-label", label);
    toggle.setAttribute("aria-checked", String(value));
    row.append(toggle); return row;
  }
  function renderChatSettings() {
    renderChatSources();
    const settings = state.chatSettings || defaultChatSettings();
    applyChatPresentation();
    for (const button of document.querySelectorAll("[data-dock-text]"))
      button.setAttribute("aria-pressed", String(button.dataset.dockText === settings.dock_text));
    $("hideCommonBots").setAttribute("aria-checked", String(settings.hide_bots));
    $("highlightMyName").setAttribute("aria-checked", String(settings.highlight_name));
    const emotes = $("emoteSettings"), focusedEmote = document.activeElement?.dataset.emote;
    const emoteFlip = (id) => () => saveChatSettings((s) => { s.emote_providers[id] = !(s.emote_providers[id] ?? true); });
    // Only problems get a note; failing to reach a service outranks a missing image.
    const emoteProblem = (id) => {
      const codes = Object.entries(state.emoteStatus).filter(([key]) => key.endsWith("." + id)).map(([, code]) => code);
      return codes.includes("unreachable") ? "unreachable" : codes.includes("image_missing") ? "image_missing" : "";
    };
    const emoteStatus = (id) => ({ unreachable: t("Couldn't reach · names show as text"), image_missing: t("Image unavailable · name shown") })[emoteProblem(id)] || "";
    const native = settingsSwitch("Platform emotes", settings.emote_providers?.native ?? true, emoteFlip("native"), "smile");
    if (emoteStatus("native")) native.querySelector(".grow").append(node("p", "sub", emoteStatus("native")));
    const services = node("div", "item s emote-services"), servicesCopy = node("div", "grow"), choice = node("div", "choice multi");
    // Fetching from these services shares the viewer's IP address: a consequence, so it stays under the row.
    const servicesTitle = node("h3", "", t("Emote services")); servicesTitle.id = "emoteServicesTitle";
    servicesCopy.append(servicesTitle, node("p", "sub", t("They receive your IP address.")));
    choice.setAttribute("role", "group"); choice.setAttribute("aria-labelledby", "emoteServicesTitle");
    const notes = node("div", "row-notes emote-notes");
    for (const [id, label] of [["7tv", "7TV"], ["bttv", "BetterTTV"], ["ffz", "FrankerFaceZ"]]) {
      const on = settings.emote_providers?.[id] ?? true, status = emoteStatus(id), warn = emoteProblem(id) === "unreachable";
      const service = button(label, "", emoteFlip(id));
      service.dataset.emote = id;
      service.setAttribute("aria-pressed", String(on));
      if (status) { service.title = status; service.setAttribute("aria-label", label + " · " + status); }
      if (status && on && warn) { const dot = node("span", "status-dot"); dot.setAttribute("aria-hidden", "true"); service.append(dot); }
      if (status && on) notes.append(rowNote(label + ": " + status, warn));
      choice.append(service);
    }
    services.append(rowTile("sparkles"), servicesCopy, choice);
    emotes.replaceChildren(native, services);
    if (notes.children.length) emotes.append(notes);
    if (focusedEmote) emotes.querySelector(`[data-emote="${focusedEmote}"]`)?.focus();
    const tabs = $("chatFilterTabs"); tabs.replaceChildren();
    for (const platform of chatSources) {
      const off = CHAT_KINDS[platform].filter(([kind]) => !chatKindOn(settings, filterSurface, platform, kind)).length;
      const tab = button("", "", () => { filterPlatform = platform; renderChatSettings(); $("filterTab-" + platform).focus(); });
      tab.append(platformMark(platform), node("span", "", labels[platform]));
      if (off) { const count = node("span", "count", t("{count} hidden", { count: off })); count.setAttribute("aria-hidden", "true"); tab.append(count); }
      tab.setAttribute("aria-label", off ? t("{platform} ({count} hidden)", { platform: labels[platform], count: off }) : labels[platform]);
      tab.id = "filterTab-" + platform; tab.type = "button"; tab.setAttribute("role", "tab");
      tab.dataset.platform = platform;
      tab.setAttribute("aria-selected", String(platform === filterPlatform));
      tab.setAttribute("aria-controls", "chatFilterRows"); tab.tabIndex = platform === filterPlatform ? 0 : -1;
      tab.addEventListener("keydown", (event) => {
        if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
        event.preventDefault(); const at = chatSources.indexOf(platform);
        filterPlatform = event.key === "Home" ? chatSources[0] : event.key === "End" ? chatSources.at(-1) : chatSources[(at + (event.key === "ArrowRight" ? 1 : 3)) % 4];
        renderChatSettings(); $("filterTab-" + filterPlatform).focus();
      });
      tabs.append(tab);
    }
    moveIndicator(tabs, $("filterTab-" + filterPlatform));
    const rows = $("chatFilterRows"), focusedKind = document.activeElement?.closest?.("#chatFilterRows") ? document.activeElement.dataset.kind : null;
    rows.replaceChildren(); rows.setAttribute("aria-labelledby", "filterTab-" + filterPlatform);
    const surface = filterSurface, platform = filterPlatform;
    for (const [kind, label] of CHAT_KINDS[platform]) {
      const key = `${platform}.${kind}`;
      const chip = kindCheck(t(label), chatKindOn(settings, surface, platform, kind), () => saveChatSettings((s) => { s[surface].kinds[key] = !chatKindOn(s, surface, platform, kind); }));
      chip.dataset.kind = kind;
      chip.dataset.platform = platform;
      rows.append(chip);
    }
    if (focusedKind) rows.querySelector(`[data-kind="${focusedKind}"]`)?.focus();
    $("giftMinimumRow").hidden = platform !== "tiktok" || !chatKindOn(settings, surface, platform, "gift");
    if (document.activeElement !== $("giftMinimum")) $("giftMinimum").value = String(settings[surface].gift_min_coins || 0);
    for (const [list, id, verb] of [[settings.hidden_people, "hiddenPeople", "Stop hiding {name}"], [settings.highlight_words, "highlightWords", "Stop highlighting {name}"]]) {
      const box = $(id); box.replaceChildren();
      for (const name of list) {
        const chip = node("span", "tag"); chip.setAttribute("role", "listitem"); chip.append(node("span", "", name));
        const remove = button("", "", () => saveChatSettings((s) => { const key = id === "hiddenPeople" ? "hidden_people" : "highlight_words"; s[key] = s[key].filter((v) => v !== name); }));
        remove.append(icon("x")); remove.setAttribute("aria-label", t(verb, { name })); chip.append(remove); box.append(chip);
      }
    }
  }
  for (const button of document.querySelectorAll("[data-dock-text]")) button.addEventListener("click", () => saveChatSettings((s) => { s.dock_text = button.dataset.dockText; }));
  $("hideCommonBots").addEventListener("click", () => saveChatSettings((s) => { s.hide_bots = !s.hide_bots; }));
  $("highlightMyName").addEventListener("click", () => saveChatSettings((s) => { s.highlight_name = !s.highlight_name; }));
  $("giftMinimum").addEventListener("input", () => {
    const digits = $("giftMinimum").value.replace(NON_DIGITS, "").slice(0, 7);
    if (digits !== $("giftMinimum").value) $("giftMinimum").value = digits;
  });
  $("giftMinimum").addEventListener("change", () => {
    const surface = filterSurface, value = Math.max(0, Math.min(1000000, Number($("giftMinimum").value) || 0));
    saveChatSettings((s) => { s[surface].gift_min_coins = value; });
  });
  // The token field reads as one input: a click on its empty space puts the caret in it.
  for (const field of document.querySelectorAll(".token-field")) field.addEventListener("click", (event) => { if (event.target === field) field.querySelector("input").focus(); });
  for (const [form, input, key] of [["hidePersonForm", "hidePerson", "hidden_people"], ["highlightWordForm", "highlightWord", "highlight_words"]]) $(form).addEventListener("submit", async (event) => {
    event.preventDefault(); const draft = $(input).value, value = draft.trim().replace(LEADING_AT, ""); if (!value) return;
    const saved = await saveChatSettings((s) => { if (s[key].length < 100 && !s[key].some((v) => v.toLowerCase() === value.toLowerCase())) s[key].push(value); });
    if (saved && $(input).value === draft) $(input).value = "";
  });
  function scheduleChat() {
    clearTimeout(chatTimer);
    if (!hasReader()) return;
    chatTimer = setTimeout(
      () => void pollChat(),
      state.view === "chat" && !document.hidden ? 1000 : 5000,
    );
  }
  async function pollChat(force = false) {
    if (chatPromise)
      return force ? chatPromise.then(() => pollChat(true)) : chatPromise;
    if (!force && !hasReader()) return;
    const revision = chatRevision,
      include = state.view === "chat" && !document.hidden;
    chatPromise = invoke("audience_snapshot", {
      after: state.cursor,
      includeMessages: include,
    })
      .then(async (first) => {
        let update = first;
        let identityChanged = false;
        if (revision !== chatRevision) return;
        if (
          include &&
          state.identityRevision !== null &&
          state.identityRevision !== update.identity_revision
        ) {
          update = await invoke("audience_snapshot", {
            after: null,
            includeMessages: true,
          });
          if (revision !== chatRevision) return;
          state.messages = [];
          state.cursor = null;
          identityChanged = true;
        }
        twitchBadgeStatus = update.twitch_badge_status || "";
        state.identityRevision =
          update.identity_revision ?? state.identityRevision;
        state.providers = update.providers || [];
        $("chatStorageError").hidden = !update.channel_error;
        text("chatStorageError", nativeMessage(update.channel_error || ""));
        const overlayFailure = update.overlay_error || "";
        if (overlayFailure || state.overlayError) text("overlayError", nativeMessage(overlayFailure));
        state.overlayError = overlayFailure;
        const emoteChanged = JSON.stringify(update.emote_status || {}) !== JSON.stringify(state.emoteStatus);
        state.emoteStatus = update.emote_status || {};
        const settingsChanged = update.settings && JSON.stringify(update.settings) !== JSON.stringify(state.chatSettings);
        state.chatSettings = update.settings || state.chatSettings;
        const settingsLoadError = update.settings_error || "";
        state.settingsLoadError = settingsLoadError;
        if ((settingsChanged || emoteChanged) && $("chatMessagesPanel").hidden) renderChatSettings();
        state.remembered = update.remembered || [];
        renderTwitchStrip();
        state.chatOverlayOn = Boolean(update.overlay_enabled);
        state.streamPolicy = update.stream_policy || state.streamPolicy;
        preview.setHideMarks(update.hide_marks);
        if (include) {
          if (update.retained) {
            const keep = new Set(update.retained);
            state.messages = state.messages.filter((m) => keep.has(m.seq));
            const ids = new Set(state.messages.map((m) => m.seq));
            state.messages.push(
              ...(update.messages || []).filter((m) => !ids.has(m.seq)),
            );
            state.messages.sort((a, b) => a.seq - b.seq);
          } else state.messages = update.messages || [];
          state.cursor = update.cursor ?? state.cursor;
          renderMessages();
          if (identityChanged) preview.rebuild();
        }
        if (state.view === "chat") text("chatStatusError", settingsLoadError || chatActionError);
        render();
      })
      .catch(() => {
        if (revision === chatRevision && state.view === "chat")
          text(
            "chatStatusError",
            t("Cannot read chat status. Try the channel again."),
          );
      })
      .finally(() => {
        chatPromise = null;
        scheduleChat();
      });
    return chatPromise;
  }
  // Links carry their token after ? or #; rows show where a link points, never its secret.
  function maskedLink(link) {
    if (!link) return "";
    const at = link.search(/[?#]/);
    return at < 0 ? link : link.slice(0, at + 1) + "••••••••";
  }
  function setDockManual(open) {
    $("dockManual").hidden = !open;
    $("dockManualToggle").setAttribute("aria-expanded", String(open));
    if (open) reveal($("dockManual"), 0);
  }
  function renderOverlays() {
    if (state.view !== "chat") return;
    const streamlabs = state.encoder === "slobs";
    $("addObsDock").hidden = streamlabs;
    if (streamlabs) setDockManual(false);
    $("streamlabsDock").hidden = !streamlabs;
    const enabled = Boolean(state.snap?.overlay_enabled);
    $("overlayToggle").setAttribute("aria-checked", String(enabled));
    $("copyDelayOverlay").hidden = !enabled;
    $("chatOverlayToggle").setAttribute(
      "aria-checked",
      String(state.chatOverlayOn),
    );
    $("copyChatOverlay").hidden = !state.chatOverlayOn;
    $("copyTikTokChatOverlay").hidden = !state.chatOverlayOn;
    $("addObsDock").disabled = dockBusy || !state.dock || state.dockAdded;
    $("addObsDock").classList.toggle("added", Boolean(state.dockAdded));
    text("addObsDock", t(state.dockAdded ? "Added to OBS" : "Add to OBS"));
    $("dockManualToggle").hidden = streamlabs || Boolean(state.dockAdded);
    text("dockLinkMasked", maskedLink(state.dock?.link));
    $("delayOverlayLink").hidden = !enabled || !state.snap?.overlay_url;
    text("delayOverlayLink", maskedLink(state.snap?.overlay_url));
    $("copyDockLink").disabled = !state.dock;
    $("copyStreamlabsDock").disabled = !state.dock;
    for (const button of document.querySelectorAll("[data-dock-look]"))
      button.setAttribute("aria-pressed", String(button.dataset.dockLook === state.dockLook));
    renderChatSources();
  }
  // On-stream chat reaches every enabled output, so it follows their platform rules. The
  // backend enforces the same policy; this only explains it and edits the selection.
  function renderChatSources() {
    const on = Boolean(state.chatOverlayOn);
    const settings = state.chatSettings || defaultChatSettings();
    const policy = state.streamPolicy || { allowed: [], outputs: [], twitch_rule: false, mixed_on_twitch: false, tiktok_reach_risk: false };
    const connected = new Set((state.providers || []).filter((p) => p.channel).map((p) => p.source));
    // What shows on stream only matters while chat is on stream; it stays visible but rests.
    const filters = $("surfaceFilters"), resting = filterSurface === "on_stream" && !on;
    filters.classList.toggle("resting", resting);
    filters.inert = resting;
    const sourceNotes = [];
    if (policy.twitch_rule) sourceNotes.push(t("Others off while Twitch's rules apply"));
    const sourceRows = $("chatSourceRows");
    for (const platform of ["twitch", "youtube", "tiktok", "kick"]) {
      const selected = settings.on_stream_sources?.[platform] !== false;
      const blocked = policy.twitch_rule && platform !== "twitch";
      let row = sourceRows.querySelector(`[data-source="${platform}"]`);
      if (!row) {
        row = button("", "", () => saveChatSettings((next) => {
          next.on_stream_sources = { ...(next.on_stream_sources || {}) };
          const turningOn = next.on_stream_sources[platform] === false;
          next.on_stream_sources[platform] = turningOn;
          // Following Twitch's rule, choosing Twitch clears the others so the selection says
          // what viewers will actually see.
          if (turningOn && platform === "twitch" && state.streamPolicy?.twitch_rule)
            for (const other of ["youtube", "tiktok", "kick"]) next.on_stream_sources[other] = false;
        }));
        row.dataset.source = platform;
        row.dataset.platform = platform;
        row.append(platformMark(platform), node("span", "", labels[platform]));
        sourceRows.append(row);
      }
      if (!blocked && !connected.has(platform)) sourceNotes.push(t("{platform}: Not connected", { platform: labels[platform] }));
      // Each chip says why it shows nothing: a blocked or unconnected platform is named in its label and title.
      const reason = blocked ? t("Off while Twitch's rules apply") : connected.has(platform) ? "" : t("Not connected");
      const name = t("Show {platform} chat on stream", { platform: labels[platform] });
      row.setAttribute("aria-label", reason ? name + " · " + reason : name);
      row.title = reason;
      row.classList.toggle("unavailable", Boolean(reason));
      row.setAttribute("aria-pressed", String(selected && !blocked));
      row.disabled = blocked || chatBusy;
    }
    $("chatSourcesNote").hidden = !sourceNotes.length;
    text("chatSourcesNote", sourceNotes.join(" · "));
    const notes = [], host = $("chatPolicyNotes");
    const existing = key => [...host.children].find(child => child.dataset.note === key);
    // Each platform rule is one settings row; its warning, when there is one, is the row's second line.
    const switchNote = (title, value, change, warning, tileName) => {
      title = t(title);
      let row = existing(title);
      if (!row) {
        row = node("div", "item s");
        row.dataset.note = title;
        const copy = node("div", "grow"), line = node("p", "row-note warn note-warn");
        line.append(icon("triangle-alert"), node("span"));
        copy.append(node("h3", "", title), line);
        const toggle = button("", "switch", () => saveChatSettings(change));
        toggle.setAttribute("role", "switch");
        toggle.setAttribute("aria-label", title);
        row.append(rowTile(tileName), copy, toggle);
      }
      const line = row.querySelector(".note-warn");
      line.lastChild.textContent = warning ? t(warning) : "";
      line.hidden = !warning;
      row.querySelector("button").setAttribute("aria-checked", String(value));
      row.querySelector("button").disabled = chatBusy;
      notes.push(row);
    };
    if (policy.outputs.includes("twitch"))
      switchNote(
        "Twitch chat only",
        settings.follow_twitch_rules !== false,
        (next) => { next.follow_twitch_rules = next.follow_twitch_rules === false; },
        policy.mixed_on_twitch ? "Other platforms' chat will appear in your Twitch video. You're responsible for anything it shows." : "",
        "shield",
      );
    if (policy.outputs.includes("tiktok"))
      switchNote(
        "Hide platform logos on stream",
        Boolean(settings.hide_marks_on_stream),
        (next) => { next.hide_marks_on_stream = !next.hide_marks_on_stream; },
        policy.tiktok_reach_risk ? "TikTok may show your LIVE to fewer people when it points viewers to other platforms." : "",
        "eye-off",
      );
    for (const child of [...host.children]) if (!notes.includes(child)) child.remove();
    notes.forEach((child, index) => { if (host.children[index] !== child) host.insertBefore(child, host.children[index] || null); });
  }
  async function setOverlay() {
    try {
      await invoke("set_overlay", { enabled: !state.snap?.overlay_enabled });
      await refresh();
    } catch (e) {
      text("overlayError", errorText(e));
    }
  }
  function renderHealth() {
    const runtime = state.snap?.runtime;
    if (runtime) {
      const logging = state.snap?.logging;
      // Only a logging problem is worth a word; a working log file needs none.
      const logIssue = !logging || logging.state === "unavailable" ? t("Log file unavailable.")
        : logging.state === "writing" && logging.dropped_records
          ? translatedCount(logging.dropped_records, "{count} log line skipped.", "{count} log lines skipped.") : "";
      text("diagnosticMode", [runtime.mode === "debug" ? t("Debug build.") : "", logIssue,
        t("Known credentials are removed. Review output names, hosts and error details before sharing.")].filter(Boolean).join(" "));
      // The privacy note stays the Copy button's description; it shows only beside a build or log issue.
      $("diagnosticMode").classList.toggle("sr", runtime.mode !== "debug" && !logIssue);
      $("diagnosticMode").title = t("Build {id} · {reason}", { id: runtime.build_id, reason: t(runtime.reason.replaceAll("-", " ")) });
    }
    if (state.view !== "health") return;
    const s = state.snap || {},
      rate = Number(s.input_bytes_per_sec) || 0;
    const notice =
      s.error ||
      (inputRows().some(i => i.error) ? "An input needs attention. See its recovery message below." : "") ||
      (!s.broadcasting
        ? "Waiting for your stream."
        : rate > state.rateWarnBytes
          ? "Your stream is above Twitch's 8.5 Mbps limit. Set your bitrate to 8000 kbps or less."
          : s.forced_cuts
            ? "Mora had to shorten the delay during this broadcast. A lower bitrate leaves room for longer delays."
            : s.timing_resets
              ? "Mora fell behind, so viewers are a little further behind. Set the delay again to correct it."
              : s.dropped_total || s.catch_up_skips_total
                ? "An output dropped or skipped video during this broadcast. See History."
                : (s.destinations || []).some(d => d.enabled && (d.error || ["retrying", "reconnecting"].includes(d.state)))
                  ? "An output needs attention. See its recovery message below."
                : (s.destinations || []).some(d => d.enabled && inputWaiting(d)) ? "Some outputs are waiting for their input." : "");
    text("healthNowSummary", nativeMessage(notice || "Everything is running normally."));
    // An all-clear needs no sentence; a problem leads the page.
    $("healthNowSummary").hidden = !notice;
    // Falling behind is corrected by setting the delay again, so offer that here (PA-3).
    const reset = applied();
    $("healthReset").hidden = !notice || notice !== "Mora fell behind, so viewers are a little further behind. Set the delay again to correct it." || !(reset > 0);
    text("healthReset", reset % 60 === 0 && reset >= 60
      ? t("Set {minutes} min again", { minutes: reset / 60 })
      : t("Set {seconds} s again", { seconds: reset }));
    // One row anatomy in every Health list: identity, name, at most one line under it (a problem
    // in warning colour, else a muted detail), then the state.
    const healthRow = (lead, name, { problems = [], detail = "", mono = false, status, stateKey, warn = false }) => {
      const row = node("div", "item s health-row"), body = node("div", "grow");
      const title = node("h3", "health-output-name", name);
      title.title = name;
      const problem = problems.filter(Boolean).join(" · ");
      const line = node("p", problem ? "sub health-line output-error warn" : mono ? "sub health-line mono" : "sub health-line", problem || detail);
      // A mono detail is a channel name or a measurement: never translated.
      if (!problem && mono) line.translate = false;
      line.title = problem || detail;
      body.append(title);
      if (problem || detail) body.append(line);
      const word = node("span", warn ? "output-status warn" : "output-status", status);
      word.dataset.state = stateKey;
      row.append(lead, body, word);
      return row;
    };
    const inputs = inputRows();
    const inputRate = (orientation) => Number(inputs.find(i => i.orientation === orientation)?.input_bytes_per_sec ?? (orientation === "landscape" ? rate : 0)) || 0;
    const shownInputs = inputs.length ? inputs : [{orientation:"landscape", connected:false, state:"waiting"}, {orientation:"vertical", connected:false, state:"waiting"}];
    const times = n => n === 1 ? t("once") : n === 2 ? t("twice") : t("{number} times", { number: number(n) });
    $("healthInputStates").replaceChildren(...shownInputs.map(i => {
      const live = i.connected || i.state === "ending";
      const quality = [i.forced_cuts ? t("Delay shortened {times}", { times: times(i.forced_cuts) }) : "",
        i.timing_resets ? t("fell behind {times} (+{seconds} s)", { times: times(i.timing_resets), seconds: decimal.format(i.timing_reset_ms / 1000) }) : "",
        i.connected && i.gop_ms > 4000 ? t("Keyframes every {seconds} s", { seconds: decimal.format(i.gop_ms / 1000) }) : ""].filter(Boolean).join(" · ");
      const used = inputUsed(i);
      const status = i.error ? "Needs attention" : i.connected ? "Receiving" : i.state === "ending" ? "Ending" : !used ? "Not used" : "Waiting";
      return healthRow(tile(null, i.orientation === "vertical" ? "smartphone" : "monitor"), inputName(i.orientation), {
        problems: [i.error ? nativeMessage(i.error) : "", quality],
        // The input carries the bitrate: Mora never re-encodes, so every output sends the same.
        detail: live && inputRate(i.orientation) ? t("{rate} kbps", { rate: kbps(inputRate(i.orientation)) }) : "",
        mono: true,
        status: t(status), stateKey: i.error ? "error" : i.connected ? "connected" : i.state === "ending" ? "ending" : used ? "waiting" : "off",
        warn: Boolean(i.error || quality),
      });
    }));
    const outputRows = s.destinations || [];
    $("healthOutputsTitle").parentElement.hidden = !outputRows.length;
    // An output's line appears only for a problem: its recovery message, drops or skips.
    $("healthOutputs").replaceChildren(
      ...outputRows.map((d) => healthRow(tile(d.service), d.name, {
        problems: [outputProblem(d, "health"),
          d.enabled && d.dropped ? t("{count} dropped", { count: number(d.dropped) }) : "",
          d.enabled && d.catch_up_skips ? t("skipped ahead {times}", { times: times(d.catch_up_skips) }) : ""],
        status: t(outputState(d)), stateKey: outputState(d).toLowerCase(),
        warn: Boolean(d.error),
      })),
    );
    // Chats sit beside outputs so a chat that is waiting (TikTok before its LIVE starts) is visible here too.
    const chats = chatSources.map((source) => state.providers?.find((p) => p.source === source)).filter(configured);
    $("healthChatsTitle").parentElement.hidden = !chats.length;
    $("healthChats").replaceChildren(...chats.map((p) => {
      const off = Boolean(state.chatSettings?.disabled_sources?.[p.source]);
      const connected = !off && p.state === "connected";
      return healthRow(tile(p.source), labels[p.source], {
        detail: connected ? p.channel || "" : off ? "" : nativeMessage(p.message || p.state),
        mono: connected,
        status: t(off ? "Off" : connected ? "Connected" : "Waiting"),
        stateKey: off ? "off" : connected ? "connected" : "waiting",
        warn: !off && !connected,
      });
    }));
  }
  async function refreshHistory() {
    try {
      history = await invoke("health_events");
      renderHistory();
    } catch {
      text(
        "historyCount",
        t("Could not read history. Open History again to retry."),
      );
    }
  }
  let historyExpanded = false;
  function renderHistory() {
    if (state.view !== "health") return;
    const grouped = [];
    for (const event of history) {
      const previous = grouped.at(-1);
      if (previous && previous.kind === event.kind && previous.subject === event.subject && previous.detail === event.detail && JSON.stringify(previous.fields) === JSON.stringify(event.fields)) { previous.count++; previous.at_ms = Math.max(previous.at_ms, event.at_ms); }
      else grouped.push({ ...event, count: 1 });
    }
    const visible = (historyExpanded ? grouped : grouped.slice(-6)).reverse();
    // Each event is a row: what happened, when, and a dot for whether viewers were affected.
    const eventTone = { up: "good", delay: "", down: "warn", drop: "warn", cut: "warn", skip: "warn", reset: "warn" };
    $("healthEvents").replaceChildren(...visible.map(event => {
      const row = node("div", "item history-row"), body = node("div", "grow");
      const detail = t(event.detail || "", event.fields || {});
      body.append(node("p", "history-what", (event.subject ? event.subject + " · " : "") + detail + (event.count > 1 ? " ×" + number(event.count) : "")),
        node("time", "sub num", new Date(event.at_ms).toLocaleTimeString(language)));
      const dot = node("span", "dot " + (eventTone[event.kind] || ""));
      dot.setAttribute("aria-hidden", "true");
      row.append(body, dot);
      return row;
    }));
    $("historyShowAll").hidden = historyExpanded || grouped.length <= 6;
    text("historyCount", history.length ? t("Showing {shown} of {groups} ({events}).", {
      shown: number(visible.length), groups: translatedCount(grouped.length, "{count} event group", "{count} event groups"),
      events: translatedCount(history.length, "{count} event", "{count} events"),
    }) : t("No events recorded yet."));
  }
  function selectHealth(id, focus = false) {
    const chosen = $(id), changed = chosen.getAttribute("aria-selected") !== "true";
    for (const tab of [$("tabNow"), $("tabLastStream"), $("tabHistory")]) {
      const on = tab.id === id;
      tab.setAttribute("aria-selected", String(on));
      tab.tabIndex = on ? 0 : -1;
      $(tab.getAttribute("aria-controls")).hidden = !on;
      if (on && focus) tab.focus();
    }
    moveIndicator(chosen.parentElement, chosen);
    if (changed) reveal($(chosen.getAttribute("aria-controls")));
    if (id === "tabHistory") void refreshHistory();
    if (id === "tabLastStream") void refreshLastStream();
  }
  function shortcutLabel(value) {
    return value
      ? value.replace(KEY_CODE, "$1").replace(DIGIT_CODE, "$1")
      : t("Set key");
  }
  function renderSettings() {
    locale.restartState(state.snap?.restart_blocker || (state.snap?.broadcasting ? "Restart after the broadcast ends." :
      state.update?.phase === "installing" ? "Restart after the update finishes." : ""));
    if (state.view !== "settings") return;
    if (state.alerts) {
      $("alertEnabled").setAttribute("aria-checked", String(state.alerts.enabled));
      $("alertOptions").inert = !state.alerts.enabled;
      document.querySelectorAll("[data-alert]").forEach(button => button.disabled = !state.alerts.enabled);
      document.querySelectorAll("[data-alert]").forEach((button) => button.setAttribute("aria-checked", String(state.alerts[button.dataset.alert])));
      // A test while alerts are off would show an alert the switch says is off.
      $("testAlert").disabled = !state.alerts.enabled;
    }
    if (state.windowPrefs) {
      const prefs = state.windowPrefs;
      $("closeToTray").setAttribute("aria-checked", String(prefs.closeToTray));
      $("startWithWindows").setAttribute("aria-checked", String(prefs.startWithWindows));
      $("startMinimised").setAttribute("aria-checked", String(prefs.startWithWindows && prefs.startMinimised));
      $("startMinimised").disabled = !prefs.startWithWindows;
      $("startMinimisedHint").hidden = prefs.startWithWindows;
    }
    document.querySelectorAll("[data-longest]").forEach((el) => {
      el.setAttribute(
        "aria-pressed",
        String(Number(el.dataset.longest) === state.max),
      );
      el.disabled = Boolean(state.snap?.broadcasting) || state.update.blocking;
    });
    text(
      "longestHint",
      state.snap?.broadcasting
        ? t("Stop broadcasting to change this.")
        : "",
    );
    for (const action of Object.keys(shortcutIds)) {
      const el = $(shortcutIds[action]);
      el.textContent =
        recording === action
          ? t("Press keys · Esc cancels")
          : shortcutLabel(shortcuts[action]);
      el.classList.toggle("recording", recording === action);
      // An unset shortcut is an empty key cap ("Set key"); only a set key offers ×.
      el.classList.toggle("empty", recording !== action && !shortcuts[action]);
      document.querySelector(`[data-clear-shortcut="${action}"]`).hidden = !shortcuts[action];
    }
    const phase = state.update.phase;
    const messages = {
      idle: "Checking for updates…",
      disabled: "Updates are off in development builds.",
      checking: "Checking for updates…",
      uptodate: "Up to date",
      offline: "Could not check. Retrying automatically.",
      deferred: "Ready. Installs after you stop broadcasting.",
      downloading: "Downloading…",
      installing: "Installing…",
      error: "Update failed. Retrying automatically.",
    };
    const version = String(state.update.version || "").trim();
    if (phase === "deferred" && !state.snap?.broadcasting) {
      text("updateState", version
        ? t("Version {version} is ready to install.", { version })
        : t("Ready to install."));
    } else if (phase === "deferred" && version) {
      text("updateState", t("Version {version} installs after you stop broadcasting.", { version }));
    } else text("updateState", t(messages[phase] || "Checking for updates…"));
    $("updateState").dataset.state = phase === "uptodate" ? "connected" : ["deferred", "offline", "error"].includes(phase) ? "waiting" : "off";
    $("installUpdate").hidden = !["deferred", "error"].includes(phase);
    $("installUpdate").disabled =
      Boolean(state.snap?.broadcasting) ||
      state.update.blocking ||
      !["deferred", "error"].includes(phase);
  }
  function applyUpdate(update) {
    if (JSON.stringify(update) === JSON.stringify(state.update)) return;
    const was = state.update.blocking;
    state.update = update || { phase: "idle", blocking: false };
    const blocked = Boolean(state.update.blocking);
    $("updateModal").hidden = !blocked;
    $("main").inert = blocked;
    // The window stays movable, minimisable and closable during an install; only the
    // navigation and broadcast controls wait.
    $("navigation").inert = blocked;
    document.querySelector("#topBar .status").inert = blocked;
    if (blocked) {
      if (notesDialog.open) notesDialog.close();
      text(
        "umTitle",
        t(state.update.phase === "installing"
          ? "Updating Mora"
          : "A new version is required"),
      );
      text(
        "umSub",
        t(state.update.phase === "installing"
          ? "Installing and restarting…"
          : "Downloading the required update…"),
      );
      const pct = Math.max(0, Math.min(100, Number(state.update.pct) || 0));
      text("umPct", pct + "%");
      $("umFill").style.width = pct + "%";
      $("umFill").parentNode.setAttribute("aria-valuenow", pct);
      if (!was) {
        restoreFocus = document.activeElement;
        $("updateModal").focus();
      }
    } else if (was) restoreFocus?.focus();
    renderSettings();
    renderTop();
    renderLive();
  }
  function render() {
    renderTop();
    const views = {
      live: renderLive,
      outputs: renderOutputs,
      chat: renderChat,
      health: renderHealth,
      settings: renderSettings,
    };
    views[state.view]();
  }
  function renderObsConnection() {
    if (!state.showSetup) return;
    const obs = state.obs || {}, settings = obs.settings || {};
    const connected = obs.state === "connected";
    text("obsSceneLoadError", nativeMessage(obs.settings_error || ""));
    setCheck("obsSceneState", connected
      ? obs.version === "OBS" ? t("Connected") : t("OBS {version}", { version: obs.version })
      : t(!settings.enabled ? "Not connected" : obs.state === "rejected" ? "OBS rejected the password" : "Can't reach OBS · tries every 5 s"), connected ? "done" : "todo");
    text("obsSceneEdit", t(!settings.enabled ? "Connect" : obs.state === "rejected" ? "Fix" : "Change"));
    text("obsSceneSubmit", t(settings.enabled ? "Save" : "Connect"));
    $("obsSceneStop").hidden = !settings.enabled;
    $("obsScenePassword").placeholder = t(settings.enabled ? "Empty keeps the saved one" : "Only if OBS uses one");
    if ($("obsSceneEditor").hidden) $("obsScenePort").value = String(settings.port || 4455);
  }

  // The connection form opens in place of its checklist row, so Setup never has to scroll.
  function openObsEditor(focus) {
    $("obsScenePort").value = String(state.obs?.settings?.port || 4455);
    text("obsSceneError", "");
    $("obsRow").hidden = true;
    $("obsSceneEditor").hidden = false;
    $("obsSceneEdit").setAttribute("aria-expanded", "true");
    reveal($("obsSceneEditor"), 0);
    $(focus).focus();
  }
  function closeObsEditor() {
    $("obsSceneEditor").hidden = true;
    $("obsRow").hidden = false;
    $("obsSceneEdit").setAttribute("aria-expanded", "false");
    $("obsScenePassword").value = "";
    $("obsSceneEdit").focus();
  }

  $("obsSceneEdit").addEventListener("click", () => {
    const open = $("obsSceneEditor").hidden;
    if (!open) {
      closeObsEditor();
      return;
    }
    openObsEditor("obsScenePort");
  });
  $("obsSceneStop").addEventListener("click", async () => {
    try {
      await invoke("obs_scene_stop");
      state.obs = await invoke("obs_scene_status");
      closeObsEditor();
      renderObsConnection();
      text("obsSceneError", "");
      $("obsSceneEdit").focus();
    } catch (error) { text("obsSceneError", errorText(error)); }
  });
  $("obsSceneCancel").addEventListener("click", closeObsEditor);
  $("obsSceneEditor").addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      closeObsEditor();
    }
  });
  $("obsScenePort").addEventListener("input", () => {
    const digits = $("obsScenePort").value.replace(NON_DIGITS, "").slice(0, 5);
    if (digits !== $("obsScenePort").value) $("obsScenePort").value = digits;
    $("obsScenePort").removeAttribute("aria-invalid");
  });
  $("obsSceneEditor").addEventListener("submit", async (event) => {
    event.preventDefault();
    const raw = $("obsScenePort").value.trim(), port = Number(raw);
    if (!OBS_PORT.test(raw) || port < 1 || port > 65535) {
      $("obsScenePort").setAttribute("aria-invalid", "true");
      text("obsSceneError", t("Enter the port from OBS, a number from 1 to 65535 (usually 4455)."));
      $("obsScenePort").focus();
      return;
    }
    // Once connected, an empty password keeps the saved one; first connection treats it as no authentication.
    const typed = $("obsScenePassword").value;
    const password = typed === "" && state.obs?.settings?.enabled ? null : typed;
    try {
      await invoke("obs_scene_connect", { port, password });
      state.obs = await invoke("obs_scene_status");
      closeObsEditor();
      renderObsConnection();
      text("obsSceneError", "");
      void refreshAitum(true);
    } catch (error) { text("obsSceneError", errorText(error)); }
  });
  document
    .querySelectorAll("[data-goto]")
    .forEach((el) => el.addEventListener("click", () => show(el.dataset.goto)));
  const navButtons = [...document.querySelectorAll("#navigation button")];
  navButtons.forEach((el, i) =>
    el.addEventListener("keydown", (e) => {
      let next;
      if (e.key === "ArrowRight") next = (i + 1) % navButtons.length;
      if (e.key === "ArrowLeft")
        next = (i + navButtons.length - 1) % navButtons.length;
      if (e.key === "Home") next = 0;
      if (e.key === "End") next = navButtons.length - 1;
      if (next !== undefined) {
        e.preventDefault();
        navButtons[next].focus();
      }
    }),
  );
  $("windowMin").addEventListener("click", () => native?.minimize());
  $("windowClose").addEventListener("click", () => native?.close());
  const closeDialog = $("closeDialog");
  let closeFocus = null;
  let closing = false;
  function showCloseDialog(detail) {
    if (closing) return;
    const tail = detail?.tail_seconds;
    // After OBS stops, nothing is streaming in: the choice is when to close, not whether to
    // keep streaming.
    const draining = Number.isInteger(tail) && tail >= 0;
    text("closeTitle", t(draining ? "Close Mora?" : "End broadcast and close Mora?"));
    text(
      "closeDetail",
      draining
        ? t("OBS has stopped, but viewers haven't seen the last {tail} s yet. Closing now cuts them off.", { tail })
        : t("Your broadcast is still reaching viewers. Closing Mora ends it now."),
    );
    $("closeCancel").hidden = !draining;
    $("keepStreaming").hidden = draining;
    $("closeWhenDone").hidden = !draining;
    text("confirmClose", t(draining ? "Close now" : "End broadcast and close"));
    text("closeError", "");
    if (!closeDialog.open) {
      closeFocus = document.activeElement;
      closeDialog.showModal();
      $(draining ? "closeWhenDone" : "keepStreaming").focus();
    } else if (document.activeElement?.hidden) {
      // The open dialog switched variant and hid the focused button.
      $(draining ? "closeWhenDone" : "keepStreaming").focus();
    }
    void invoke("close_prompt_state", { open: true }).catch(() => {});
  }
  TA?.event?.listen?.("mora://close-requested", (event) =>
    showCloseDialog(event.payload),
  );
  closeDialog.addEventListener("close", () => {
    closeFocus?.focus();
    void invoke("close_prompt_state", { open: false }).catch(() => {});
  });
  closeDialog.addEventListener("cancel", (event) => {
    if (closing) event.preventDefault();
  });
  const closeButtons = ["confirmClose", "keepStreaming", "closeCancel", "closeWhenDone"];
  async function closeMora() {
    if (closing) return;
    closing = true;
    closeButtons.forEach((id) => { $(id).disabled = true; });
    try {
      await invoke("end_broadcast_and_close");
    } catch (error) {
      closing = false;
      closeButtons.forEach((id) => { $(id).disabled = false; });
      if (!closeDialog.open) closeDialog.showModal();
      text("closeError", errorText(error));
      $($("keepStreaming").hidden ? "closeCancel" : "keepStreaming").focus();
    }
  }
  $("confirmClose").addEventListener("click", () => void closeMora());
  // "Close when finished": Mora quits once the delayed tail has played out. OBS starting
  // again cancels it, because a new broadcast is not what the streamer agreed to cut.
  $("closeWhenDone").addEventListener("click", () => {
    state.closeAfterDrain = true;
    closeDialog.close("finish");
    toast(t("Mora closes when viewers have seen the rest."));
    followCloseAfterDrain();
  });
  function followCloseAfterDrain() {
    if (!state.closeAfterDrain || !state.snap) return;
    if (!state.snap.broadcasting) {
      state.closeAfterDrain = false;
      void closeMora();
    } else if (state.snap.obs_connected) {
      state.closeAfterDrain = false;
      toast(t("OBS is sending again, so Mora stays open."));
    }
  }
  $("decreaseDelay").addEventListener(
    "click",
    () => void applyDelay(-2, false, true),
  );
  $("increaseDelay").addEventListener(
    "click",
    () => void applyDelay(2, false, true),
  );
  document
    .querySelectorAll("[data-delay]")
    .forEach((el) =>
      el.addEventListener(
        "click",
        () => void applyDelay(Number(el.dataset.delay)),
      ),
    );
  $("undoDelay").addEventListener(
    "click",
    () => void applyDelay(state.undo ?? 0, true),
  );
  $("goLive").addEventListener("click", async () => {
    try {
      state.stopped = false;
      await ensureReady();
    } catch (e) {
      toast(errorText(e));
    }
  });
  const stopDialog = $("stopDialog");
  let stopFocus = null,
    stopping = false;
  $("stopBroadcast").addEventListener("click", async () => {
    if (ending()) {
      // Only the delayed tail is airing: end it now, keep Mora ready.
      try {
        await invoke("end_broadcast_now");
        await refresh();
      } catch (e) {
        toast(errorText(e));
      }
      return;
    }
    const s = state.snap || {},
      tail = s.output_started ? Math.round((s.delay_ms || 0) / 1000) : 0;
    text(
      "stopDetail",
      t(tail > 0
        ? "Viewers still see the last {tail} s, then every output ends. Stop streaming in {encoder} too."
        : "Every output ends now. Stop streaming in {encoder} too.", { tail, encoder: state.encoder === "slobs" ? "Streamlabs" : "OBS" }),
    );
    text("stopError", "");
    stopFocus = document.activeElement;
    stopDialog.showModal();
    $("keepStream").focus();
  });
  stopDialog.addEventListener("close", () => stopFocus?.focus());
  stopDialog.addEventListener("cancel", (event) => {
    if (stopping) event.preventDefault();
  });
  $("confirmStop").addEventListener("click", async () => {
    if (stopping) return;
    stopping = true;
    $("confirmStop").disabled = true;
    try {
      state.stopped = true;
      await invoke("stop_relay");
      state.undo = null;
      state.change = null;
      stopDialog.close();
      await refresh();
    } catch (e) {
      state.stopped = false;
      text("stopError", errorText(e));
    } finally {
      stopping = false;
      $("confirmStop").disabled = false;
    }
  });
  const restartMora = () => locale.restart(() => invoke("restart_app"), errorText);
  // Opening a saved editor also creates a view draft. Only a user edit can lose work.
  function markOutputChanged() { if (outputEditing !== null) { changedOutputs.add(outputEditing); renderOutputLiveWarn(); } }
  function markChatChanged() { if (chatEditing) changedChats.add(chatEditing); }
  for (const event of ["input", "change"]) {
    $("outputEditor").addEventListener(event, markOutputChanged);
    $("chatEditor").addEventListener(event, markChatChanged);
  }
  const restartDraftDialog = $("restartDraftDialog");
  $("restartMora").addEventListener("click", () => {
    const lost = [
      changedOutputs.size && t("Output settings you're editing"),
      changedChats.size && t("Chat settings you're editing"),
      $("obsScenePassword")?.value && t("The OBS password you typed"),
      $("tiktokToken").value && t("The Streamlabs token you pasted"),
    ].filter(Boolean);
    if (lost.length) {
      $("restartDraftLost").replaceChildren(...lost.map((item) => {
        const li = document.createElement("li");
        li.textContent = item;
        return li;
      }));
      restartDraftDialog.returnValue = "";
      restartDraftDialog.showModal();
    } else void restartMora();
  });
  restartDraftDialog.addEventListener("close", () => {
    if (restartDraftDialog.returnValue === "restart") void restartMora();
  });
  for (const id of ["openGuide", "settingsGuide"]) $(id).addEventListener("click", () => {
    void invoke("open_setup_guide").catch((e) => toast(errorText(e)));
  });
  document.querySelectorAll("[data-encoder]").forEach((el) =>
    el.addEventListener("click", () => {
      state.encoder = el.dataset.encoder;
      void savePreferences({ encoder: state.encoder });
      setDockManual(false);
      text("dockResult", "");
      renderLive();
      renderSettings();
      renderOverlays();
    }),
  );
  $("copyServer").addEventListener("click", () =>
    copy(state.snap?.ingest_url).catch(() =>
      toast(t("Could not copy the server. Try again.")),
    ),
  );
  $("showPublish").addEventListener("click", () => { publishShown = !publishShown; renderLive(); });
  $("copyPublish").addEventListener("click", () =>
    copy(state.snap?.publish_token).catch(() =>
      toast(t("Could not copy the key. Try again.")),
    ),
  );
  $("copyVerticalServer").addEventListener("click", () =>
    copy(state.snap?.ingest_url).catch(() => toast(t("Could not copy the server. Try again."))));
  $("copyVerticalKey").addEventListener("click", () => copy(state.snap?.vertical_publish_token).catch(() => toast(t("Could not copy the vertical key. Try again."))));
  $("getAitum").addEventListener("click", () => { void invoke("aitum_open").catch(e => { aitumActionError = true; aitumError = errorText(e); renderAitum(); }); });
  $("aitumSetup").addEventListener("click", async () => {
    if (aitumPending) return;
    if (["offline", "auth"].includes(state.aitum?.state)) {
      openObsEditor(state.aitum.state === "auth" ? "obsScenePassword" : "obsScenePort"); return;
    }
    aitumPending = true; aitumSettingUp = true; aitumError = ""; aitumActionError = false; renderAitum();
    try { state.aitum = await invoke("aitum_setup"); }
    catch (error) { aitumActionError = true; aitumError = errorText(error); state.aitum = { state: "error" }; }
    finally { aitumPending = false; aitumSettingUp = false; renderAitum(); }
  });
  for (const [label, host] of Object.entries(regions)) {
    $("outputRegion").append(
      new Option(
        t(label === "Auto - Nearest" ? "Nearest (automatic)" : label),
        label,
      ),
    );
  }
  document.querySelectorAll("[data-service]").forEach((el) =>
    el.addEventListener("click", () => {
      if (outputBusy) return;
      if (outputService !== el.dataset.service) markOutputChanged();
      outputService = el.dataset.service;
      tiktokManual = !managedAvailable();
      $("outputOrientation").value = outputService === "tiktok" && verticalReady() ? "vertical" : "landscape";
      outputFields();
      renderOutputs();
      if (managedEditor()) void refreshTikTok();
    }),
  );
  $("outputOrientation").addEventListener("change", renderVerticalHint);
  $("verticalHintSetup").addEventListener("click", () => show("setup"));
  for (const [id, manual] of [["tiktokAutomatic", false], ["tiktokManual", true]])
    $(id).addEventListener("click", () => {
      if (outputBusy) return;
      if (tiktokManual !== manual) markOutputChanged();
      tiktokManual = manual; outputRevision++; tiktokActionError = "";
      $("tiktokToken").value = ""; outputFields(); renderOutputs();
      if (managedEditor()) void refreshTikTok();
    });
  $("tiktokConnect").addEventListener("click", () => void tiktokAction("tiktok_login"));
  $("tiktokCancelLogin").addEventListener("click", () => void cancelTikTokLogin());
  $("tiktokDisconnect").addEventListener("click", () => void tiktokAction("tiktok_disconnect"));
  $("tiktokConfirmEnded").addEventListener("click", () => void tiktokAction("tiktok_confirm_ended"));
  $("tiktokConnectToken").addEventListener("click", () => {
    if (tiktokOperation || tiktokStatus?.phase === "connecting") return;
    const token = $("tiktokToken").value.trim();
    if (!token) { tiktokActionError = "Enter your Streamlabs token."; renderTikTok(); $("tiktokToken").focus(); return; }
    $("tiktokToken").value = "";
    void tiktokAction("tiktok_connect", { token });
  });
  $("tiktokToken").addEventListener("keydown", event => {
    if (event.key === "Enter") { event.preventDefault(); $("tiktokConnectToken").click(); }
  });
  $("tiktokFindGame").addEventListener("click", () => void findTikTokGame());
  $("tiktokTokenFallback").addEventListener("toggle", renderOutputs);
  $("addOutput").addEventListener("click", () =>
    openOutput("new", $("addOutput")),
  );
  $("cancelOutput").addEventListener("click", closeOutput);
  $("outputEditor").addEventListener("submit", submitOutput);
  $("removeOutput").addEventListener("click", () => {
    $("outputConfirm").hidden = false;
    $("keepOutput").focus();
  });
  $("keepOutput").addEventListener("click", () => {
    $("outputConfirm").hidden = true;
    $("removeOutput").focus();
  });
  $("confirmOutputRemove").addEventListener("click", async () => {
    if (outputBusy) return;
    outputBusy = true;
    renderOutputs();
    try {
      await invoke("remove_destination", { id: outputEditing });
      $("outputKey").value = "";
      outputDrafts.delete(outputEditing);
      changedOutputs.delete(outputEditing);
      closeOutput();
      await refresh();
    } catch (e) {
      await refresh();
      text("outputError", errorText(e));
    } finally {
      outputBusy = false;
      renderOutputs();
      if (state.view === "outputs") $(outputEditing === null ? "addOutput" : "confirmOutputRemove").focus();
    }
  });
  makeChatRows();
  $("chatEditor").addEventListener("submit", submitChat);
  $("cancelChat").addEventListener("click", closeChat);
  $("removeChat").addEventListener("click", () => { if (chatEditing) void removeChat(chatEditing); });
  $("addChat").addEventListener("click", () => {
    const first = unaddedChats()[0];
    if (!first) return;
    openChat(first, $("addChat"), true);
    $("chatPlatform").focus();
  });
  $("chatPlatform").addEventListener("change", () => {
    openChat($("chatPlatform").value, $("addChat"), true);
    $("chatPlatform").focus();
  });
  $("tiktokCheckAccess").addEventListener("click", () => tiktokAction("tiktok_check_access"));
  for (const link of document.querySelectorAll("[data-live-center]")) {
    link.addEventListener("click", () => {
      void invoke("tiktok_access_help", { kind: "live_center" }).catch(error => toast(errorText(error)));
    });
  }
  for (const [id, kind] of [["tiktokApplyAccess", "apply"], ["tiktokAccessGuide", "guide"]]) $(id).addEventListener("click", () => {
    void invoke("tiktok_access_help", { kind }).catch(error => { tiktokActionError = errorText(error); renderTikTok(); });
  });
  for (const editor of [$("chatEditor"), $("outputEditor")])
    editor.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        if (editor.id === "chatEditor" && !chatBusy) closeChat();
        else if (!outputBusy) closeOutput();
      }
    });
  $("overlayToggle").addEventListener("click", setOverlay);
  $("copyDelayOverlay").addEventListener("click", () =>
    copy(state.snap?.overlay_url).catch(() =>
      text("overlayError", t("Could not copy the link. Try again.")),
    ),
  );
  $("chatOverlayToggle").addEventListener("click", async () => {
    $("chatOverlayToggle").disabled = true;
    try {
      await invoke("audience_overlay", { enabled: !state.chatOverlayOn });
      text("overlayError", "");
      await pollChat(true);
    } catch (error) {
      text("overlayError", errorText(error));
    } finally {
      $("chatOverlayToggle").disabled = false;
    }
  });
  $("copyChatOverlay").addEventListener("click", async () => {
    try {
      await copy(await invoke("audience_overlay", { enabled: true }));
    } catch (error) {
      text("overlayError", errorText(error));
    }
  });
  $("copyTikTokChatOverlay").addEventListener("click", async () => {
    try {
      await copy(await invoke("audience_overlay", { enabled: true, scope: "tiktok" }));
    } catch (error) {
      text("overlayError", errorText(error));
    }
  });
  // OBS's own settings say whether the dock is there, so a restart of Mora keeps the answer.
  // Reading is safe while OBS runs; a result that lands during an Add is stale and dropped.
  async function checkDockInObs() {
    if (!state.dock || dockBusy) return;
    let found;
    try {
      found = await invoke("audience_dock_in_obs");
    } catch {
      return;
    }
    if (dockBusy) return;
    state.dockAdded = found === "current";
    // The button is disabled now, so keep the one step that finds the dock in OBS in view.
    if (state.dockAdded && !$("dockResult").textContent)
      text("dockResult", t("Mora chat is already in OBS. If you can't see it, tick it under Docks, then close OBS once so it keeps the dock in place."));
    renderOverlays();
  }
  $("addObsDock").addEventListener("click", async () => {
    if (dockBusy || !state.dock) return;
    dockBusy = true;
    renderOverlays();
    try {
      const result = await invoke("audience_dock_add_obs");
      if (result === "obs_open") {
        text("dockResult", t("OBS is open. Close OBS, then select Add to OBS again. OBS keeps your scenes; Mora only adds the dock."));
      } else {
        state.dockAdded = true;
        // OBS shows a new dock at its right edge when it has a saved layout, hidden on a fresh one;
        // choosing an already ticked Docks entry would hide it, so say "tick" only if it is missing.
        text("dockResult", t(result === "already"
          ? "Mora chat is already in OBS. If you can't see it, tick it under Docks, then close OBS once so it keeps the dock in place."
          : "Added. When OBS opens, Mora chat is at its right edge; if not, tick it under Docks. Drag it where you want it, then close OBS once so it keeps the spot."));
      }
    } catch (error) {
      text("dockResult", t("{error} Add it yourself.", { error: errorText(error) }));
      setDockManual(true);
      $("dockManualToggle").focus();
    } finally {
      dockBusy = false;
      renderOverlays();
    }
  });
  async function copyDock() {
    try {
      await copy(state.dock?.link);
      toast(t("Copied dock link"));
    } catch {
      text("dockResult", t("Could not copy the dock link. Try again."));
    }
  }
  $("copyDockLink").addEventListener("click", copyDock);
  $("dockManualToggle").addEventListener("click", () => setDockManual($("dockManual").hidden));
  $("copyStreamlabsDock").addEventListener("click", copyDock);
  for (const button of document.querySelectorAll("[data-dock-look]"))
    button.addEventListener("click", async () => {
      if (dockBusy) return;
      try {
        await invoke("audience_dock_look", { look: button.dataset.dockLook });
        state.dockLook = button.dataset.dockLook;
        renderOverlays();
      } catch (error) {
        text("dockResult", errorText(error));
      }
    });
  $("newDockLink").addEventListener("click", () => {
    $("dockFoot").hidden = true;
    $("dockConfirm").hidden = false;
    $("confirmDockLink").focus();
  });
  $("keepDockLink").addEventListener("click", () => {
    $("dockConfirm").hidden = true;
    $("dockFoot").hidden = false;
    $("newDockLink").focus();
  });
  $("confirmDockLink").addEventListener("click", async () => {
    if (dockBusy) return;
    dockBusy = true;
    $("confirmDockLink").disabled = true;
    try {
      state.dock = await invoke("audience_dock_new_link", { confirmed: true });
      state.dockAdded = false;
      $("dockConfirm").hidden = true;
      $("dockFoot").hidden = false;
      text("dockResult", t("New link made. Close OBS, then select Add to OBS to update the dock."));
      dockBusy = false;
      renderOverlays();
      $("addObsDock").focus();
    } catch (error) {
      text("dockResult", errorText(error));
      $("confirmDockLink").focus();
    } finally {
      dockBusy = false;
      $("confirmDockLink").disabled = false;
      renderOverlays();
    }
  });
  // The address, its QR code and whether a desktop wallet handles solana: links come from the
  // backend, which keeps the one address constant. Rechecked when About opens, so a wallet
  // installed while Mora runs shows Open wallet.
  let donation = null;
  function refreshDonation() {
    return invoke("donation_info").then((info) => {
      donation = info;
      text("donationAddress", info.address);
      text("donateDialogAddress", info.address);
      $("copyDonation").disabled = $("showDonationQr").disabled = false;
      $("openDonationWallet").hidden = !info.wallet;
      const width = info.qr_width, side = width + 8, code = $("donationQrCode");
      let modules = "";
      for (let i = 0; i < info.qr.length; i++)
        if (info.qr[i] === "1") modules += `M${(i % width) + 4} ${Math.floor(i / width) + 4}h1v1h-1z`;
      code.setAttribute("viewBox", `0 0 ${side} ${side}`);
      code.setAttribute("width", side * 5);
      code.setAttribute("height", side * 5);
      code.querySelector("path").setAttribute("d", modules);
    }).catch(() => {});
  }
  refreshDonation();
  $("copyDonation").addEventListener("click", () =>
    copy(donation.address).catch(() => toast(t("Could not copy the address. Try again."))));
  // A dialog, so the QR code never lengthens Settings; closing returns focus to QR code.
  $("showDonationQr").addEventListener("click", () => {
    if (donation && !$("donateDialog").open) $("donateDialog").showModal();
  });
  $("openDonationWallet").addEventListener("click", () =>
    invoke("open_donation_wallet").catch((e) => toast(errorText(e))));
  $("copySupportReport").addEventListener("click", () =>
    invoke("support_diagnostics")
      .then(copy)
      .catch(() => toast(t("Could not copy diagnostics. Try again."))),
  );
  function bindTabs(tabs, select) {
    for (const [index,tab] of tabs.entries()) {
      tab.addEventListener("click",()=>select(tab.id,true));
      tab.addEventListener("keydown",event=>{
        if (!["ArrowLeft","ArrowRight","Home","End"].includes(event.key)) return;
        event.preventDefault();
        const next = event.key === "Home" ? 0 : event.key === "End" ? tabs.length-1 : (index+(event.key === "ArrowRight" ? 1 : -1)+tabs.length)%tabs.length;
        select(tabs[next].id,true);
      });
    }
  }
  bindTabs([$("tabNow"),$("tabLastStream"),$("tabHistory")],selectHealth);
  function selectChat(id, focus = false) {
    const chosen = $(id), changed = chosen.getAttribute("aria-selected") !== "true";
    for (const tab of document.querySelectorAll("#chatTabs [role=tab]")) {
      const selected = tab.id === id;
      tab.setAttribute("aria-selected", String(selected));
      tab.tabIndex = selected ? 0 : -1;
      $(tab.getAttribute("aria-controls")).hidden = !selected;
      if (selected && focus) tab.focus();
    }
    moveIndicator(chosen.parentElement, chosen);
    if (changed) reveal($(chosen.getAttribute("aria-controls")));
    store("mora.chatTab", id);
    preview.setActive(state.view === "chat" && id === "chatTabMessages");
    if (id === "chatTabDock" || id === "chatTabStream") {
      const stream = id === "chatTabStream";
      filterSurface = stream ? "on_stream" : "dock";
      $(stream ? "streamFilters" : "dockFilters").append($("surfaceFilters"));
    }
    if (id !== "chatTabMessages") {
      $(chosen.getAttribute("aria-controls")).append($("chatPanelErrors"));
      renderChatSettings();
    }
    renderTwitchStrip();
    if (state.view === "chat" && id === "chatTabDock") void checkDockInObs();
    if (state.view === "chat" && id === "chatTabMessages")
      void invoke("twitch_identity_status").then(view => { twitchIdentity = view; renderTwitchStrip(); }).catch(() => {});
  }
  const chatTabs = [...document.querySelectorAll("#chatTabs [role=tab]")];
  bindTabs(chatTabs, selectChat);
  const savedChatTab = store("mora.chatTab");
  const chatTab = savedChatTab === "chatTabSettings" ? "chatTabFilters" : savedChatTab;
  selectChat(chatTabs.some(tab => tab.id === chatTab) ? chatTab : "chatTabMessages");
  function selectSettings(id, focus = false) {
    const chosen = $(id), changed = chosen.getAttribute("aria-selected") !== "true";
    for (const tab of document.querySelectorAll("#settingsTabs [role=tab]")) {
      const selected = tab.id === id;
      tab.setAttribute("aria-selected",String(selected)); tab.tabIndex = selected ? 0 : -1;
      $(tab.getAttribute("aria-controls")).hidden = !selected;
      if (selected && focus) tab.focus();
    }
    moveIndicator(chosen.parentElement, chosen);
    if (changed) reveal($(chosen.getAttribute("aria-controls")));
    store("mora.settingsTab",id);
    if (changed && id === "settingsTabAbout") refreshDonation();
  }
  bindTabs([...document.querySelectorAll("#settingsTabs [role=tab]")],selectSettings);
  const settingsTab = store("mora.settingsTab");
  selectSettings(["settingsTabGeneral","settingsTabShortcuts","settingsTabAlerts","settingsTabAppearance","settingsTabAbout"].includes(settingsTab) ? settingsTab : "settingsTabGeneral");
  $("healthReset").addEventListener("click", () => {
    const target = applied();
    if (target > 0) void applyDelay(target).then(() => toast(t("Delay set again.")));
  });
  $("historyShowAll").addEventListener("click",()=>{historyExpanded=true;renderHistory();$("healthEvents").focus();});
  document.querySelectorAll("[data-longest]").forEach((el) =>
    el.addEventListener("click", async () => {
      const previous = state.max;
      try {
        if (state.snap?.broadcasting) return;
        const n = Number(el.dataset.longest);
        const wasClamped = state.preview > n;
        const wanted = Math.min(state.preview, n);
        if (state.snap?.running) {
          await invoke("start_saved", { maxDelay: n, delay: wanted });
          if (wanted > 0) await invoke("set_delay", { secs: wanted });
        }
        await invoke("set_longest_delay", { maxDelay: n });
        state.max = n;
        await refresh();
        if (wasClamped) toast(t("Delay reduced to {seconds} s to fit the new limit.", { seconds: number(n) }));
      } catch (e) {
        state.max = previous;
        text("settingsError", errorText(e));
      }
      renderSettings();
      renderLive();
    }),
  );
  for (const action of Object.keys(shortcutIds))
    $(shortcutIds[action]).addEventListener(
      "click",
      () => {
        recording = recording === action ? null : action;
        renderSettings();
      },
    );
  async function updateAlerts(field) {
    const old = state.alerts;
    if (!old) return;
    const next = { ...old, [field]: !old[field] };
    try { await invoke("set_alert_settings", { settings: next }); state.alerts = next; text("settingsError", ""); }
    catch (error) { text("settingsError", errorText(error)); }
    renderSettings();
  }
  $("alertEnabled").addEventListener("click", () => updateAlerts("enabled"));
  let windowPrefsBusy = false;
  async function updateWindowPrefs(field) {
    const old = state.windowPrefs;
    if (!old || windowPrefsBusy) return;
    windowPrefsBusy = true;
    try {
      state.windowPrefs = await invoke("set_window_preferences", { [field]: !old[field] });
      text("settingsError", "");
    } catch (error) { text("settingsError", errorText(error)); }
    windowPrefsBusy = false;
    renderSettings();
  }
  for (const id of ["closeToTray", "startWithWindows", "startMinimised"])
    $(id).addEventListener("click", () => updateWindowPrefs(id));
  document.querySelectorAll("[data-alert]").forEach((button) => button.addEventListener("click", () => updateAlerts(button.dataset.alert)));
  $("testAlert").addEventListener("click", () => invoke("test_alert").then(() => toast(t("Test alert sent."))).catch((error) => text("settingsError", errorText(error))));
  async function applyShortcut(action, accel) {
    let warning = "";
    try {
      await invoke("set_shortcut", { action, accel });
    } catch (error) {
      // This specific response is sent only after the OS binding has already changed.
      if (error !== "This change applies to this session only. Mora could not save the settings.") {
        text("settingsError", errorText(error));
        return;
      }
      warning = errorText(error);
    }
    shortcuts[action] = accel;
    recording = null;
    renderSettings();
    text("settingsError", warning);
  }
  // The × hides once its shortcut is cleared, so focus moves to that shortcut's key.
  document.querySelectorAll("[data-clear-shortcut]").forEach(el =>
    el.addEventListener("click", async () => {
      await applyShortcut(el.dataset.clearShortcut, "");
      if (el.hidden) $(shortcutIds[el.dataset.clearShortcut]).focus();
    }));
  document.addEventListener(
    "keydown",
    async (e) => {
      if (!recording) return;
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") {
        recording = null;
        renderSettings();
        return;
      }
      if (["Control", "Shift", "Alt", "Meta"].includes(e.key)) return;
      const parts = [];
      if (e.ctrlKey) parts.push("Ctrl");
      if (e.altKey) parts.push("Alt");
      if (e.shiftKey) parts.push("Shift");
      if (e.metaKey) parts.push("Super");
      parts.push(e.code);
      if (parts.length > 3) {
        text("settingsError", t("Use up to three keys."));
        return;
      }
      // A bare key would fire while typing in chat or a game; the app enforces the same rule.
      if (!e.ctrlKey && !e.altKey && !e.metaKey && !/^F([1-9]|1\d|2[0-4])$/.test(e.code)) {
        text("settingsError", t("Add Ctrl, Alt or Win, or use F1–F24."));
        return;
      }
      const action = recording;
      const accel = parts.join("+");
      const owner = Object.keys(shortcuts).find((key) => key !== action && shortcuts[key] === accel);
      if (owner) { text("settingsError", t("{shortcut} is already used for {action}.", { shortcut: shortcutLabel(accel), action: t(shortcutNames[owner]) })); return; }
      await applyShortcut(action, accel);
    },
    true,
  );
  $("installUpdate").addEventListener("click", async () => {
    try {
      await invoke("install_update");
      applyUpdate(await invoke("get_update_status"));
    } catch (e) {
      text("settingsError", errorText(e));
    }
  });
  document.addEventListener("visibilitychange", () => {
    preview.setActive(state.view === "chat" && !$("chatMessagesPanel").hidden);
    renderMessages();
    if (document.hidden)
      $("chatEditor")
        .getAnimations()
        .forEach((animation) => animation.cancel());
    clearInterval(mainTimer);
    if (!document.hidden) {
      void syncUpdate();
      mainTimer = setInterval(() => void refresh(), 1000);
      void refresh();
      if (state.view === "chat") void pollChat(true);
    }
    scheduleChat();
  });
  TA?.event?.listen?.("mora://update", (e) => applyUpdate(e.payload));
  TA?.event?.listen?.("mora://hotkey", () => {
    state.undo = null;
    state.change = null;
    void refresh();
  });
  async function syncUpdate() {
    try {
      applyUpdate(await invoke("get_update_status"));
    } catch {}
  }
  window.addEventListener("focus", () => {
    void syncUpdate();
    void invoke("twitch_identity_status")
      .then((view) => {
        twitchIdentity = view;
        renderTwitchStrip();
      })
      .catch(() => {});
  });
  async function init() {
    try {
      await loadPanelSettings();
    } catch (error) {
      text("settingsError", errorText(error));
    }
    void loadReleaseNotes();
    await Promise.all([
      syncUpdate(),
      invoke("alert_settings").then(value => { state.alerts = value; })
        .catch(error => text("settingsError", errorText(error))),
      invoke("window_preferences").then(value => { state.windowPrefs = value; })
        .catch(error => text("settingsError", errorText(error))),
      loadChatLook()
        .catch(error => text("chatStatusError", errorText(error)))
        .then(() => invoke("audience_dock_status"))
        .then(value => { state.dock = value; })
        .then(checkDockInObs)
        .catch(error => text("dockResult", errorText(error))),
    ]);
    await refresh();
    if (state.snap)
      state.selected = Number(state.snap.target_setting_secs) || 30;
    // Until OBS has streamed through Mora once, open on the setup steps.
    if (!state.seen && state.view === "live") show("setup", false);
    if (!state.stopped)
      try {
        await ensureReady();
      } catch (e) {
        readyError = errorText(e);
        text("setupStatus", readyError);
        $("setupStatus").hidden = false;
        toast(errorText(e));
      }
    await pollChat(true);
    void invoke("twitch_identity_status")
      .then((view) => {
        twitchIdentity = view;
        renderTwitchStrip();
        if (view.state === "waiting") void pollTwitchIdentity();
      })
      .catch(() => {});
    if (!document.hidden) mainTimer = setInterval(() => void refresh(), 1000);
    performance.mark("mora:ready");
  }
  if (location.protocol === "file:")
    window.__MORA_TEST__ = {
      state,
      show,
      refresh,
      refreshAitum,
      refreshLastStream,
      renderLastStream,
      pollChat,
      applyDelay,
      applyUpdate,
      render,
      stop: () => {
        clearInterval(mainTimer);
        clearTimeout(chatTimer);
      },
      idle: () => delayQueue,
      // Renderer motion is used on stream; tests enable it on the preview to measure it.
      setPreviewMotion: (motion) => preview.setMotion(motion),
      useLiveRowsForRendererTests: () => { testLivePreview = true; renderMessages(); },
    };
  void init();
})();
