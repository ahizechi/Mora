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
  // A joined strip picks one of a few. Like a menu, it has a value, can be disabled and says "change".
  for (const strip of document.querySelectorAll(".choices, .picks")) {
    const options = [...strip.children].filter((option) => option.dataset.value);
    if (!options.length) continue;
    const choose = (value) => { for (const option of options) option.setAttribute("aria-pressed", String(option.dataset.value === value)); };
    Object.defineProperties(strip, {
      value: { get: () => options.find((option) => option.getAttribute("aria-pressed") === "true")?.dataset.value ?? "", set: (value) => choose(String(value)) },
      disabled: { get: () => options[0].disabled, set: (off) => { for (const option of options) option.disabled = Boolean(off); } },
    });
    choose(options[0].dataset.value);
    for (const option of options) option.addEventListener("click", () => {
      if (strip.value === option.dataset.value) return;
      choose(option.dataset.value);
      strip.dispatchEvent(new Event("change", { bubbles: true }));
    });
  }
  // A pop-up closes like Esc when a click lands behind it, so each dialog's own cancel handler
  // still decides (a save or stop in progress keeps it open). The press must start behind it too,
  // so dragging out of a field never closes one.
  function dismiss(dialog) {
    if (dialog?.open && dialog.dispatchEvent(new Event("cancel", { cancelable: true }))) dialog.close();
  }
  // A pop-up opened by mouse, touch or on its own takes focus itself, so no control shows a focus
  // ring until Tab is pressed; opened from the keyboard, focus goes into it as usual.
  let lastInput = "none";
  document.addEventListener("pointerdown", () => { lastInput = "pointer"; }, true);
  document.addEventListener("keydown", () => { lastInput = "key"; }, true);
  const nativeShowModal = HTMLDialogElement.prototype.showModal;
  HTMLDialogElement.prototype.showModal = function () {
    stopRecording();
    nativeShowModal.call(this);
    if (lastInput !== "pointer") return;
    if (!this.hasAttribute("tabindex")) this.tabIndex = -1;
    this.focus({ preventScroll: true });
  };
  const focusField = (el) => { if (lastInput !== "pointer") el?.focus(); };
  window.MoraFocusField = focusField;
  let pressedBackdrop = null;
  document.addEventListener("pointerdown", (event) => {
    pressedBackdrop = event.target instanceof HTMLDialogElement ? event.target : null;
  }, true);
  document.addEventListener("click", (event) => {
    if (event.target instanceof HTMLDialogElement && pressedBackdrop === event.target) dismiss(event.target);
  });
  // A dialog's close event is queued, so it can arrive after the dialog has opened again; its
  // handlers (closing an editor, returning focus) must not run then.
  document.addEventListener("close", (event) => {
    if (event.target instanceof HTMLDialogElement && event.target.open) event.stopImmediatePropagation();
  }, true);
  for (const done of document.querySelectorAll("[data-close]")) done.addEventListener("click", () => dismiss(done.closest("dialog")));
  // Keeps a pop-up open while its work runs. Esc is stopped as a key too, because the browser
  // closes a dialog on a repeated Esc whatever its cancel handler says.
  function holdOpen(dialog, busy) {
    dialog.addEventListener("cancel", (event) => { if (busy()) event.preventDefault(); });
    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape" && dialog.open && busy()) event.preventDefault();
    }, true);
  }
  // A button that is switched off while its change saves loses the keyboard; this gives it back.
  function keepFocus() {
    const held = document.activeElement;
    return () => {
      if (document.activeElement === document.body && held?.getClientRects().length) held.focus();
    };
  }
  // Goes back to the pop-up another one was opened from, unless an install has taken over.
  function reopen(dialog, focus) {
    if (dialog.open || !$("updateModal").hidden) return;
    dialog.showModal();
    focus?.focus({ preventScroll: true });
  }
  function browserLink(el, label, accessible = label) {
    if (el.dataset.browserLabel !== label) {
      el.replaceChildren(document.createTextNode(label), icon("arrow-up-right"));
      el.dataset.browserLabel = label;
    }
    if (!el.hasAttribute("data-live-center"))
      el.setAttribute("aria-label", t("{label}, opens in your browser", { label: accessible }));
  }
  $("previewLess").append(icon("minus"));
  $("previewMore").append(icon("plus"));
  text("previewSentence", t("Viewers are {delay} seconds behind", { delay: number(30) }));
  $("decreaseDelay").append(icon("minus"));
  $("increaseDelay").append(icon("plus"));
  for (const clear of document.querySelectorAll(".clear")) clear.append(icon("x"));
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
    const box = selected.getBoundingClientRect(), parent = host.getBoundingClientRect();
    const place = [box.left - parent.left, box.top - parent.top, box.width, box.height].join();
    if (indicator.dataset.place === place) return;
    indicator.dataset.place = place;
    indicator.getAnimations().forEach(animation => animation.cancel());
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
  // A tab changes width when Geist loads or its dot appears, and moves the tabs after it.
  const tabSizes = new ResizeObserver(syncIndicators);
  document.querySelectorAll("#navigation > button, .tabs[role=tablist] > [role=tab]").forEach(tab => tabSizes.observe(tab));
  syncIndicators();
  const labels = window.MoraChatPresentation.PLATFORM;
  const regions = window.MoraProviders.regions;
  // The Messages tab shows the same messages in both styles, and picking a picture picks its style.
  // Arrivals stay still in the panel; the on-stream overlay keeps its fades.
  const preview = new MoraChatView($("chatMessages"), { motion: false, locale, keep: 6 });
  const simplePreview = new MoraChatView($("chatMessagesSimple"), { motion: false, locale, keep: 6 });
  const previews = [simplePreview, preview];
  simplePreview.setMode("platform");
  preview.setMode("original");
  // The Dock and On stream tabs show the same example as the dock and the overlay will.
  const dockPreview = new MoraChatView($("dockMessages"), { motion: false, locale, keep: 9 });
  const streamPreview = new MoraChatView($("streamMessages"), { motion: false, locale, keep: 5 });
  for (const view of [...previews, dockPreview, streamPreview])
    view.setEmoteLoader((key) => invoke("audience_emote_image", { key }));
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
  // Renderer tests draw their own rows in the Messages example through this.
  let testRows = null;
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
    return state.view === "chat" && !document.hidden && !($("chatDockPanel").hidden && $("chatStreamPanel").hidden);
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
  new MutationObserver(() => previews.forEach((view) => view.setLook(panelTone()))).observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-tone"],
  });
  function applyChatPresentation() {
    for (const view of previews) view.setLook(panelTone());
    streamPreview.setLook(bubbleLook);
    $("chatStyle").value = nameStyle;
    $("chatLook").value = bubbleLook;
  }
  applyChatPresentation();
  const saveChatPresentation = () => {
    applyChatPresentation();
    renderTwitchStrip();
    void invoke("audience_presentation", { nameStyle, bubbleLook }).catch((error) => toast(errorText(error)));
  };
  $("chatStyle").addEventListener("change", (event) => { nameStyle = event.target.value; saveChatPresentation(); });
  $("chatLook").addEventListener("change", (event) => { bubbleLook = event.target.value; saveChatPresentation(); });
  window.MoraAppearance.mount(t);
  const showVersion = version => text("installedVersion", version);
  TA?.app?.getVersion?.().then(showVersion).catch(() => {});
  const notesDialog = $("releaseNotesDialog");
  let releaseNotes = null, notesTask = null, notesPhase = "loading";
  function renderReleaseNotes() {
    text("releaseNotesTitle", releaseNotes
      ? t("What's new in {version}", { version: releaseNotes.version }) : t("What's new"));
    text("releaseNotesStatus", notesPhase === "loading" ? t("Loading release notes…")
      : notesPhase === "error" ? t("Could not load release notes. Try again.")
      : !releaseNotes.notes.length ? t("Release notes are not available for this version") : "");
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
    state.shortcutSound = Boolean(s.shortcut_sound);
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
    state.viewersShow = look.viewers_show || "both";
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
  // In the order the backend lists providers.
  const chatSources = Object.keys(labels);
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
    viewersDockAdded: false,
    viewersShow: "both",
    chatSettings: null,
    emoteStatus: {},
    alerts: null,
    obs: { state: "waiting", version: "", settings: { enabled: false, port: 4455 } },
    max: 120,
    preview: 0,
    undo: null,
    change: null,
    showSetup: false,
    seen: false,
    encoder: "obs",
    lastStream: null,
    aitum: { state: "checking", version: "" },
  };
  let aitumPending = false, aitumSettingUp = false, aitumError = "", aitumActionError = false;
  const inputRows = () => state.snap?.inputs || [];
  // An input matters when an enabled output uses its orientation, or while it carries media.
  const inputUsed = (i) => i.connected || i.state === "ending" ||
    (state.snap?.destinations || []).some(d => d.enabled && (d.orientation || "landscape") === i.orientation);
  const inputName = (orientation) => t(orientation === "vertical" ? "Vertical" : "Landscape");
  const inputWaitText = (i) => i.state === "error" ? "Error" : i.orientation === "vertical" ? "Waiting" : "Waiting for your stream";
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
    text(id, label);
    el.dataset.state = kind;
    const ring = el.closest(".item").querySelector(".check-number");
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
    text("verticalServer", s.ingest_url || t("Loading server…"));
    const gop = input?.connected ? input.gop_ms || 0 : 0;
    setCheck("verticalKeyframesState", gop ? t("Every {seconds} s", { seconds: decimal.format(gop / 1000) }) : t("Waiting"), gop ? gop > KEYFRAME_MAX_MS ? "todo" : "done" : "idle");
    const verticalOutputs = (s.destinations || []).filter((d) => d.orientation === "vertical");
    setCheck("verticalOutputState", verticalOutputs.length ? verticalOutputs.map((d) => d.name).join(", ") : t("None"), verticalOutputs.length ? "done" : "todo");
    $("verticalOutputsLink").hidden = verticalOutputs.length > 0;
    const ready = ["obsSceneState", "aitumState", "verticalStreamState", "verticalKeyframesState", "verticalOutputState"].filter(id => $(id).dataset.state === "done").length;
    text("verticalSummary", ready === 5
      ? t("Ready for {names}", { names: verticalOutputs.map((d) => d.name).join(", ") })
      : t("{count} of 5 ready", { count: ready }));
    if (!$("verticalMark").firstChild) $("verticalMark").append(icon("smartphone", true));
    text("openVerticalGo", t(ready === 5 ? "Open" : "Set up"));
  }
  // A Setup step's button names what it does next; the first step still to do stands out.
  function setStep(id, done, reached, start, again) {
    $(id).classList.toggle("next", reached && !done);
    text(id + "Go", t(done ? again : start));
  }
  const verticalDialog = $("verticalDialog"), sendDialog = $("sendDialog");
  function openVertical() {
    show("setup", false);
    verticalDialog.showModal();
  }
  verticalDialog.addEventListener("close", () => $("openVertical").focus());
  sendDialog.addEventListener("close", () => $("openSend").focus());
  const renderedKeys = {};
  // True when `parts` differ from the last call with this name.
  function changedSince(name, parts) {
    const key = JSON.stringify(parts);
    if (renderedKeys[name] === key) return false;
    renderedKeys[name] = key;
    return true;
  }
  function renderInputs() {
    const rows = inputRows().filter(inputUsed);
    $("liveInputStates").hidden = state.view !== "live" || state.showSetup || !rows.length || !state.snap?.running;
    // Rebuilt only when it reads differently, so a button keeps focus and a click across a refresh lands.
    if (!changedSince("liveInputs", [document.documentElement.lang, rows.map(i => [i.orientation, i.connected, i.state, inputWaitText(i)])])) return;
    $("liveInputStates").replaceChildren(...rows.map(i => {
      const row = node("span", i.connected ? "" : "input-wait");
      row.append(node("strong", "", inputName(i.orientation) + " · "), document.createTextNode(t(i.connected ? "Connected" : i.state === "ending" ? ENDING_TEXT : inputWaitText(i))));
      if (i.orientation === "vertical" && !i.connected && i.state !== "ending") {
        const setup = node("button", "link primary-link", t("Set up"));
        setup.type = "button";
        setup.addEventListener("click", openVertical);
        row.append(setup);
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
    const services = new Map((state.snap?.destinations || []).map((d) => [d.name, d.service]));
    const formatted = formatStreamSummary(summary, (name) => services.get(name));
    if (id === "lastStreamLive") {
      const dismiss = button("", "clear", () => void dismissLastStream());
      dismiss.setAttribute("aria-label", t("Dismiss last stream summary"));
      dismiss.append(icon("x"));
      const view = button(t("View"), "link", () => {
        renderLastStream("lastStreamHistory"); show("health"); selectHealth("tabLastStream"); $("tabLastStream").focus();
      });
      host.replaceChildren(node("span", "", formatted.brief), view, dismiss);
      return;
    }
    const lead = node("div", "ls-lead"), problems = button(formatted.problemText, "prob", () => $("lastStreamDialog").showModal());
    problems.id = "openLastStream";
    problems.setAttribute("aria-haspopup", "dialog");
    problems.classList.toggle("warn", formatted.problems > 0);
    lead.append(node("strong", "num", formatted.length), node("p", "ls-ended num", formatted.ended), problems);
    const matrix = node("div", "matrix");
    matrix.setAttribute("role", "table");
    matrix.setAttribute("aria-label", t("Outputs"));
    showMatrix(matrix, [t("Average"), t("Highest")], formatted.outputs.map((output) => ({
      lead: tile(output.service), name: output.name, under: true, note: output.note, warn: output.problem,
      cells: [output.average, output.highest].map((value) => node("span", value ? "big num" : "none", value || "–")),
    })));
    const sides = node("div", "sides");
    sides.append(lead, matrix);
    host.replaceChildren(sides, streamTimeline(formatted));
    const facts = node("div", "ls-facts");
    for (const { title, items, problem } of formatted.facts) {
      const list = node("ul"), group = node("section", problem ? "problem" : "");
      list.append(...items.map((item) => node("li", "", item)));
      group.append(node("h3", "", title), list);
      facts.append(group);
    }
    $("lastStreamFacts").replaceChildren(facts, ...(formatted.partial ? [node("p", "row-note", t("Only counted while chat was connected"))] : []));
  }
  // Names down the left, one column for each fact. A short note sits under the name, a long one has the whole width.
  function showMatrix(host, columns, rows) {
    const line = (...cells) => { const row = node("div", "matrix-row"); row.setAttribute("role", "row"); row.append(...cells); return row; };
    const cell = (el, role = "cell") => { el.setAttribute("role", role); return el; };
    const head = line(cell(node("span")), ...columns.map((column) => cell(node("span", "col", column), "columnheader")));
    const next = [head, ...rows.map(({ lead, name, note, under, warn, cells }) => {
      const who = cell(node("div", "who"), "rowheader"), title = node("b", "", name);
      title.title = name;
      const text = note ? node("p", warn ? "matrix-note warn" : "matrix-note", note) : "", names = node("div");
      names.append(title, under ? text : "");
      who.append(lead, names);
      const row = line(who, ...cells.map((value) => cell(value)));
      if (text && !under) row.append(cell(text));
      return row;
    })];
    // An unchanged table is left alone, so selected text and a title under the pointer stay.
    if (host.childElementCount !== next.length || next.some((row, index) => !row.isEqualNode(host.children[index]))) host.replaceChildren(...next);
  }
  async function dismissLastStream() {
    try {
      await invoke("dismiss_last_stream");
      state.lastStream = null;
      $("lastStreamDialog").close();
      for (const target of [$("lastStreamLive"), $("lastStreamHistory")]) {
        target.dataset.summaryKey = "";
        target.hidden = true;
        target.replaceChildren();
      }
      renderLastStreamActions();
      $("lastStreamEmpty").hidden = false;
      (state.view === "live" ? (!$("goLive").hidden ? $("goLive") : document.querySelector('nav [data-goto="live"]')) : $("tabLastStream")).focus();
    } catch (error) { toast(errorText(error)); }
  }
  function copyLastStream() {
    const { title, rows } = formatStreamSummary(state.lastStream);
    void copy([title, ...rows.map(([label, value]) => t("{label}: {value}", { label, value: value.replaceAll("\n", "; ") }))].join("\n"));
  }
  // The page's buttons belong to its Last stream tab, once there is a stream to act on.
  function renderLastStreamActions() {
    $("lastStreamActions").hidden = $("healthLastStream").hidden || !state.lastStream;
  }
  // The delay along the stream, with each output's drops marked on it.
  function streamTimeline({ delay, timeline, outputs }) {
    const section = node("section", "tl"), head = node("div", "hd");
    head.append(node("h2", "", t("Delay")), node("span", "num", delay));
    section.append(head);
    // Summaries saved before Mora recorded when things happened have no bar.
    if (!timeline) return section;
    const box = node("div", "tl-box"), marks = node("div", "tl-marks"), bar = node("div", "tl-bar num"), axis = node("div", "tl-ax num");
    for (const part of [box, axis]) part.setAttribute("aria-hidden", "true");
    for (const { ms, label } of timeline.delays) {
      // A part too short for its label shows only its colour.
      const part = node("i", label ? "" : "none", ms < timeline.length * .1 ? "" : label || t("Live"));
      part.style.flexGrow = ms;
      bar.append(part);
    }
    for (const { name, service, note, offAir } of outputs)
      for (const [from] of offAir) {
        const mark = node("i");
        mark.append(tile(service));
        mark.style.left = `${(from / timeline.length) * 100}%`;
        mark.title = t("{label}: {value}", { label: name, value: note });
        marks.append(mark);
      }
    axis.append(node("span", "", timeline.axis[0]), node("span", "", timeline.axis[1]));
    box.append(marks, bar);
    section.append(box, axis);
    return section;
  }
  // `saved` is for the moment Mora saves one: a read already under way may be older than that.
  async function refreshLastStream(saved = false) {
    if (lastStreamPending) return saved ? lastStreamPending.then(() => refreshLastStream()) : lastStreamPending;
    lastStreamPending = invoke("last_stream").then((summary) => {
      if (JSON.stringify(state.lastStream) !== JSON.stringify(summary)) {
        state.lastStream = summary;
        $("lastStreamLive").dataset.summaryKey = "";
        $("lastStreamHistory").dataset.summaryKey = "";
        renderLastStream("lastStreamLive");
        renderLastStream("lastStreamHistory");
        renderLastStreamActions();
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
  // A new output first lists the platforms; choosing one opens its form.
  let outputPicking = false;
  let tiktokManual = false, tiktokStatus = null, tiktokRead = null,
    tiktokOperation = null, tiktokCancelling = false, tiktokActionError = "", tiktokStatusError = "",
    gamePending = false, outputRevision = 0;
  let mainPromise = null,
    chatPromise = null,
    chatTimer = null,
    chatRevision = 0,
    delayQueue = Promise.resolve(),
    history = [];
  let dockBusy = false;
  let toastTimer,
    mainTimer,
    recording = null,
    restoreFocus = null;
  const shortcuts = { add: "", p60: "", p120: "", remove: "", ahead10: "", ahead30: "" };
  const shortcutIds = { add: "shortcutAdd", p60: "shortcutP60", p120: "shortcutP120", remove: "shortcutRemove", ahead10: "shortcutAhead10", ahead30: "shortcutAhead30" };
  const shortcutNames = { add: "Apply 30 s", p60: "Apply 60 s", p120: "Apply 2 min", remove: "Back to live", ahead10: "Skip 10 s", ahead30: "Skip 30 s" };
  const errorText = (error) => error?.fields && typeof error.message === "string" ? t(error.message, error.fields) :
    nativeMessage(typeof error === "string" ? error : typeof error?.message === "string" ? error.message : "The operation failed. Try again.");
  const toast = (message) => {
    // A popover opened again goes above any pop-up; under one, its message would be dimmed.
    if (document.querySelector("dialog[open]")) $("toast").hidePopover();
    $("toast").showPopover();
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
    "Not responding": "{name} is not responding",
    Reconnecting: "{name} is reconnecting", Connecting: "{name} is connecting", Ready: "{name} is ready",
  };
  // Down while the output is on: reconnecting, or connected with no video getting through.
  // Above this, viewers wait too long for a picture: YouTube asks for 4 s at most, Twitch for 2 s.
  const KEYFRAME_MAX_MS = 4000;
  const outputDown = (d) => ["retrying", "stalled"].includes(d.state);
  // One rule for the amber mark, wherever an output shows.
  const needsAttention = (d) => d.enabled && Boolean(d.error || outputDown(d));
  function outputState(d) {
    if (!d.enabled) return "Off";
    if (d.tiktok && d.error) return "Failed";
    if (d.state === "ending" || (d.tiktok && d.state === "live" && state.snap?.broadcasting && state.snap?.conn === "ending")) return "Ending";
    if (d.tiktok && tiktokStatus && !tiktokStatus.username) return "Connect";
    // Before a broadcast the input line already says it waits for OBS; the output is ready.
    if (state.snap?.broadcasting && inputWaiting(d)) return "Waiting";
    if (d.state === "live") return "Live";
    if (d.state === "stalled") return "Not responding";
    if (d.state === "retrying") return "Reconnecting";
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
    if (d.state === "stalled" && !d.error) return t("No video is getting through");
    const retrying = !d.key_rejected && outputDown(d);
    return [outputError(d, place), retrying ? t("Retrying automatically.") : ""].filter(Boolean).join(" ");
  }
  function hasReader() {
    // Waiting, ended and refused chats keep trying, so their status can change by itself.
    return state.providers.some((p) => !["disconnected", "disabled"].includes(p.state));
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
      void refreshAitum();
    }
    stopRecording();
    state.view = view;
    if (view !== "outputs") { $("tiktokToken").value = ""; $("tiktokTokenFallback").open = false; }
    for (const sample of previews) sample.setActive(view === "chat" && !$("chatFiltersPanel").hidden);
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
    $("topDelay").hidden = !airing || (state.view === "live" && !state.showSetup);
    text("topDelay", "· " + Math.round((s.delay_ms || 0) / 1000) + " s");
    $("outputsFlag").hidden = !(s.destinations || []).some(needsAttention);
    $("chatFlag").hidden = !state.providers.some((p) =>
      ["error", "paused"].includes(p.state),
    );
    $("healthFlag").hidden =
      !s.error && !inputRows().some((i) => i.error) && !(s.input_bytes_per_sec > state.rateWarnBytes) && !s.forced_cuts && s.lowered_to_ms == null &&
      !s.timing_resets && !s.dropped_total && !s.catch_up_skips_total;
    const noUpdate = state.update.phase !== "deferred" && state.update.phase !== "error";
    // Written only on a change: this runs every second while Settings may be hidden.
    for (const flag of [$("settingsFlag"), $("aboutFlag")]) if (flag.hidden !== noUpdate) flag.hidden = noUpdate;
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
        kind: gop > KEYFRAME_MAX_MS ? "warn" : "observed",
      });
    if (s.input_bytes_per_sec > 0)
      checks.push({
        message: t("Bitrate: {rate} Mbps", { rate: decimal.format(s.input_bytes_per_sec * 8 / 1e6) }),
        kind: s.input_bytes_per_sec > state.rateWarnBytes ? "warn" : "observed",
      });
    return checks;
  }
  // Set up OBS for me: what OBS's own profile holds, read when the pop-up opens. OBS keeps its
  // settings in memory, so Mora only writes them while OBS is closed.
  let obsAuto = { state: "checking" }, obsAutoCheck = 0;
  function renderObsAuto() {
    $("obsAuto").hidden = state.encoder === "slobs";
    const { state: step, profile, error } = obsAuto;
    text("obsAutoState", step === "checking" ? t("Checking…")
      : step === "busy" ? t("Setting up OBS…")
      : step === "current" ? t("OBS profile “{profile}” already sends to Mora", { profile })
      : step === "vod" ? t("OBS already sends to Mora. Set up adds Twitch VOD Track to its output settings.")
      : step === "missing" ? t("Replaces the streaming service in OBS profile “{profile}”. The old one and its stream key stay in a backup file there.", { profile })
      : step === "open" ? t("Close OBS, then select Set up again.")
      : step === "done" ? t("Done. Open OBS and start streaming.")
      : step === "vod_done" ? t("Done. In OBS, turn on Twitch VOD Track in Settings → Output.")
      : step === "error" ? error : "");
    $("obsAutoRun").hidden = ["current", "done", "vod_done"].includes(step);
    $("obsAutoRun").disabled = step === "checking" || step === "busy" || !state.snap?.publish_token;
  }
  // Only the newest check answers, and never over a set-up in progress.
  async function checkObsAuto() {
    if (obsAuto.state === "busy") return;
    const check = ++obsAutoCheck;
    obsAuto = { state: "checking" };
    renderObsAuto();
    let found;
    try {
      const { current, profile, vod_track } = await invoke("obs_stream_status");
      found = { state: !current ? "missing" : vod_track ? "current" : "vod", profile };
    } catch (error) { found = { state: "error", error: errorText(error) }; }
    if (check !== obsAutoCheck) return;
    obsAuto = found;
    renderObsAuto();
  }
  async function setUpObs() {
    obsAutoCheck++;
    const vodOnly = obsAuto.vodOnly || obsAuto.state === "vod";
    obsAuto = { state: "busy", vodOnly };
    renderObsAuto();
    try {
      const result = await invoke("obs_stream_set_up");
      obsAuto = { state: result === "obs_open" ? "open" : vodOnly ? "vod_done" : "done", vodOnly };
    } catch (error) { obsAuto = { state: "error", error: errorText(error), vodOnly }; }
    renderObsAuto();
    if ($("obsAutoRun").hidden) focusField($("sendDialog").querySelector("[data-close]"));
  }
  // Setup's picture: OBS, the delay Mora holds, and where the stream goes.
  function renderSetupPath(outputs, receiving, on) {
    $("setupPath").dataset.live = String(on);
    if (!$("pathObsBox").firstChild) $("pathObsBox").append(icon("monitor", true));
    $("pathObsBox").classList.toggle("waiting", !receiving);
    $("pathObsBox").classList.toggle("ok", receiving);
    $("pathTiles").classList.toggle("ok", outputs.length > 0);
    if (!changedSince("pathOutputs", outputs.map((d) => d.service))) return;
    // The platforms not in use yet stand beside them in grey: Mora streams to several at once.
    const more = chatSources.filter((service) => !outputs.some((d) => d.service === service)).slice(0, Math.max(0, 4 - outputs.length));
    $("pathTiles").replaceChildren(...outputs.map((d) => tile(d.service)), ...more.map((service) => { const unused = tile(service); unused.classList.add("unused"); return unused; }));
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
    text("sendTitle", t("Send {encoder} to Mora", { encoder }));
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
    renderObsAuto();
    text("ingestUrl", s.ingest_url || t("Loading server…"));
    // The key stays masked on a page streamers often capture; Copy always copies the real key.
    text("publishToken", s.publish_token ? (publishShown ? s.publish_token : "•".repeat(16)) : t("Loading key…"));
    $("showPublish").disabled = !s.publish_token;
    $("showPublish").setAttribute("aria-pressed", String(publishShown));
    text("showPublish", t(publishShown ? "Hide" : "Show"));
    // The OBS row first: the vertical count reads its state.
    renderObsConnection(); renderAitum(); renderInputs();
    $("copyServer").disabled = !s.ingest_url;
    $("copyPublish").disabled = !s.publish_token;
    const enabled = (s.destinations || []).filter((d) => d.enabled);
    text("setupOutputNames", enabled.length ? enabled.map((d) => d.name).join(", ") : t("No outputs yet"));
    const landscape = inputRows().find((i) => i.orientation === "landscape");
    const receiving = Boolean(landscape?.connected || on);
    const warned = observedChecks().some((check) => check.kind === "warn");
    renderSetupPath(enabled, receiving, on);
    setStep("openSend", receiving, true, "Set up", "Open");
    setStep("setupOutputs", enabled.length > 0, receiving, "Choose", "Add or change");
    const chats = chatSources.filter((source) => configured(state.providers?.find((p) => p.source === source)));
    text("setupChatNames", chats.length ? number(chats.length) : t("Not set up"));
    $("setupChat").title = chats.map((source) => labels[source]).join(", ");
    text("setupSendSub", t(receiving ? "Receiving from {encoder}" : "Not receiving yet", { encoder }));
    text("setupCheckState", t(warned ? "Change in {encoder}" : receiving ? "All good" : "Waiting for {encoder}", { encoder }));
    $("setupCheckState").classList.toggle("warn", warned);
    for (const title of [$("openObsSettings").firstElementChild, $("obsSettingsTitle")]) title.textContent = t("{encoder} settings", { encoder });
    // The targets show until Mora measures the landscape stream, then the measured values.
    const landscapeGop = landscape?.connected ? landscape.gop_ms || 0 : 0;
    const checks = [
      landscapeGop
        ? [t("Keyframe interval {seconds} s", { seconds: decimal.format(landscapeGop / 1000) }), landscapeGop > KEYFRAME_MAX_MS ? "warn" : "observed"]
        : [t("Keyframe interval 2 s"), "target"],
      s.input_bytes_per_sec > 0
        ? [t("{rate} kbps", { rate: kbps(s.input_bytes_per_sec) }), s.input_bytes_per_sec > state.rateWarnBytes ? "warn" : "observed"]
        : [t("CBR"), "target"],
      [t("H.264 + AAC"), landscape?.connected ? "observed" : "target"],
      ...(landscape?.connected ? [] : [[t("Enhanced Broadcasting off"), "target"]]),
    ];
    $("setupChecks").replaceChildren(...checks.map(([message, kind]) => node("li", kind, message)));
    // A relay error, or Mora failing to start, shows under the steps until it clears.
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
      sentence = t("Viewers are {delay} seconds behind", { delay: actual });
      if (target - actual > 2) {
        const wait = seconds((s.target_ms || 0) - (s.reachable_ms || 0));
        sentence +=
          wait > 2
            ? ". " + t("Delay reaches {target} s in {wait} s.", { target, wait })
            : ". " + t("Delay moving to {target} s.", { target });
      }
    } else
      sentence =
        effective === 0
          ? t("Starts with no delay")
          : t("Viewers will be {delay} seconds behind", { delay: target });
    // The ending says how much is left, not the last delay change.
    if (ending()) state.change = null;
    if (state.change && Date.now() - state.change.at < 10000)
      sentence = state.change.message;
    text("delaySentence", sentence);
    $("undoDelay").hidden = state.undo === null || locked;
    const rate = Number(s.input_bytes_per_sec) || 0,
      limited = s.running && cap() < state.max;
    text(
      "delayLimit",
      s.lowered_to_ms != null && !ending()
        ? t("Your bitrate was too high for {seconds} s, so Mora lowered it. Set your bitrate to 8,000 kbps. Your next stream starts at {seconds} s.", { seconds: Math.round(s.chosen_ms / 1000) })
        : limited
        ? t("Delay limited to {seconds} s because your stream is {rate} kbps. Set your bitrate to 8,000 kbps for longer delays.", { seconds: cap(), rate: kbps(rate) })
        : rate > state.rateWarnBytes
          ? t("Delay up to {seconds} s. Your stream is {rate} kbps, above Twitch's 8,500 kbps limit. Set your bitrate to 8,000 kbps.", { seconds: cap(), rate: kbps(rate) })
          // Whole minutes read like the presets and the Longest delay choice ("2 min").
          : cap() % 60 === 0 ? t("Up to {minutes} min", { minutes: cap() / 60 }) : t("Up to {delay} s", { delay: cap() }),
    );
    $("delayLimit").classList.toggle("warn", limited || s.lowered_to_ms != null || rate > state.rateWarnBytes);
    // While Mora is off the plain limit is one line too many under the delay; a warning still shows.
    $("delayLimit").hidden = !s.running && !on && !(limited || rate > state.rateWarnBytes);
    const problem =
      s.error || (inputRows().some(i => i.error) ? "An input needs attention. Open Health for recovery." : "") ||
      (!enabled.length && s.destinations?.length ? "Add and switch on an output to go live" : "");
    text("liveProblem", t(problem));
    $("liveProblem").hidden = !problem;
    // With no output at all, Setup is the way in.
    const fresh = Boolean(state.snap) && !(s.destinations || []).length;
    $("firstSetup").hidden = !fresh;
    $("liveSummary").hidden = first || fresh;
    // OBS starts the broadcast; Mora only needs to be listening. The button exists solely to
    // turn Mora back on after Stop or a failed start, and says exactly that.
    const off = !on && !s.running && enabled.length > 0;
    $("goLive").hidden = !off;
    $("goLive").disabled = state.update.blocking;
    const hint = on || problem ? "" : off ? "Start Mora, then start streaming in OBS"
      : s.running ? "Start streaming in OBS to go live" : "";
    text("liveHint", t(hint));
    $("liveHint").hidden = !hint;
    $("lastStreamLive").hidden = first || on || !state.lastStream;
    if (!first && !on) renderLastStream("lastStreamLive");
    if (changedSince("liveOutputs", [document.documentElement.lang, enabled.map((d) => [d.id, d.name, outputState(d), needsAttention(d)])]))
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
              "dot" + (needsAttention(d) ? " warning" : ""),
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
    delayQueue = delayQueue
      .catch(() => {})
      .then(async () => {
        if (state.update.blocking) return;
        await refresh();
        // OBS has stopped: a change now would only cut off the ending viewers are still getting.
        if (ending()) return;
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
        }
        const shown = Math.max(0, Math.round((state.snap?.delay_ms || 0) / 1000));
        if (state.snap?.running) await invoke("set_delay", { secs: n });
        else state.preview = n;
        await savePreferences({ startDelay: n });
        await refresh(true);
        const after = applied();
        if (after !== before) {
          state.undo = isUndo ? null : before;
          state.change = {
            at: Date.now(),
            message: changeMessage(shown, after),
          };
        }
        return true;
      })
      .catch((e) => { toast(errorText(e)); return false; })
      .finally(() => {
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
        ? t("Viewers will see you live")
        : t("Viewers will be {delay} seconds behind", { delay: target });
    if (after < shown) return t("Viewers skipped {seconds} s", { seconds: shown - target });
    if (after > shown) {
      const wait = seconds((s.target_ms || 0) - (s.reachable_ms || 0));
      return wait > 2
        ? t("Delay reaches {target} s in {wait} s. Viewers will then see the last {seconds} s again.", { target, wait, seconds: target - shown })
        : t("Replaying the last {seconds} s to viewers", { seconds: target - shown });
    }
    return t("Viewers are {delay} seconds behind", { delay: shown });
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
    state.stopped = false;
    if (wanted > 0) await invoke("set_delay", { secs: wanted });
    await refresh(true);
  }
  // `force` is for after a write: a read already in flight may have started before it.
  async function refresh(force = false) {
    if (mainPromise && !force) return mainPromise;
    if (mainPromise) { await mainPromise; return refresh(); }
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
        if (!previous) void refreshLastStream();
        const verticalConnected = snapshot => snapshot?.inputs?.some(input => input.orientation === "vertical" && input.connected);
        if (!previous || (verticalConnected(s) && !verticalConnected(previous))) void refreshAitum();
        if (s.broadcasting) {
          if (!state.seen) void savePreferences({ setupSeen: true });
          state.seen = true;
        }
        // The chosen delay, not one lowered by the bitrate: Start uses this for the next stream.
        if (s.running) state.preview = Math.max(0, (s.chosen_ms || 0) / 1000);
        render();
        renderStop();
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
  // Every enabled output uploads its own copy of its video: at the measured bitrate while OBS
  // sends it, at the recommended maximum before that, plus 5% for RTMP and TCP.
  const PLANNED_BYTES = 1_000_000;
  function uploadMbps(rows) {
    const bytes = rows.filter((d) => d.enabled).reduce((sum, d) => {
      const input = inputRows().find((i) => i.orientation === (d.orientation || "landscape"));
      return sum + ((input?.connected && input.input_bytes_per_sec) || PLANNED_BYTES);
    }, 0);
    return Math.ceil(bytes * 8 * 1.05 / 1e6);
  }
  function renderOutputs() {
    if (state.view !== "outputs") return;
    const rows = state.snap?.destinations || [];
    const upload = uploadMbps(rows);
    $("uploadNeed").hidden = !upload;
    text("uploadNeed", upload ? t("Needs about {mbps} Mbps upload", { mbps: number(upload) }) : "");
    const removed = editingRemovedOutput();
    $("outputEditor").setAttribute("aria-busy", String(outputBusy));
    for (const id of ["cancelOutput", "removeOutput"])
      $(id).disabled = outputBusy;
    for (const id of ["saveOutput", "outputOrientation", "outputServer", "outputRegion", "tiktokAutomatic", "tiktokManual"])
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
        const info = node("div", "grow"), line = node("p", "card-line");
        const account = node("span", "output-account");
        account.translate = false;
        line.append(node("span", "output-status"), node("span", "output-plain warn", t("Not encrypted")), node("span", "output-orientation"), account, node("span", "output-lock", t("Locked on air")));
        info.append(node("h2", "row-title output-label"), line);
        const secure = button(t("Use RTMPS"), "link output-rtmps", () => useRtmps(d.id));
        // Its platform's chat names the channel the viewers dock counts.
        const chat = button(t("Add chat"), "link output-chat", () => openChat(row.dataset.service, chat));
        chat.setAttribute("aria-haspopup", "dialog");
        // TikTok makes a new server and key for each LIVE.
        const key = button(t("New key"), "link output-key", () => openOutput(d.id, key, true));
        key.setAttribute("aria-haspopup", "dialog");
        const edit = button("Edit", "link output-edit", () => openOutput(d.id, edit));
        edit.setAttribute("aria-haspopup", "dialog");
        // Every card is the same two lines; only a problem adds words under them.
        const more = node("div", "card-more"), offers = node("div", "card-offers");
        more.append(node("p", "sub output-error warn"));
        offers.append(secure, chat, key);
        row.append(tile(d.service), info, offers, edit, toggle, more);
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
      toggle.setAttribute("aria-checked", String(d.enabled));
      toggle.setAttribute("aria-label", t("Send to {name}", { name: d.name }));
      const locked = Boolean(d.tiktok && state.snap?.broadcasting);
      toggle.disabled = outputBusy || locked;
      const reason = row.querySelector(".output-lock");
      reason.hidden = !locked;
      reason.title = toggle.title = locked ? t("To edit TikTok, stop streaming and let the delay finish.") : "";
      const problem = row.querySelector(".output-error");
      const detail = outputProblem(d);
      problem.hidden = !detail;
      if (problem.textContent !== detail) problem.textContent = detail;
      row.toggleAttribute("data-off", !d.enabled);
      const title = row.querySelector(".output-label");
      if (title.textContent !== d.name) title.textContent = title.title = d.name;
      row.querySelector(".output-orientation").textContent = inputName(d.orientation);
      const upgradable = d.encrypted === false && ["twitch", "kick"].includes(d.service);
      const account = row.querySelector(".output-account"), plain = row.querySelector(".output-plain");
      account.textContent = account.title = !d.tiktok ? "" : tiktokStatus?.username ? "@" + tiktokStatus.username : "Streamlabs";
      account.hidden = !d.tiktok;
      // Use RTMPS already says it where that is the way out.
      plain.hidden = upgradable || !(d.encrypted === false || (d.tiktok && tiktokStatus?.encrypted === false));
      plain.title = d.host ? t("{host}: plain RTMP sends the stream key unencrypted.", { host: d.host }) : "";
      const secure = row.querySelector(".output-rtmps");
      secure.hidden = !upgradable;
      secure.disabled = outputBusy;
      secure.title = plain.title;
      secure.setAttribute("aria-label", t("Encrypt {name} with RTMPS", { name: d.name }));
      const chat = row.querySelector(".output-chat");
      row.dataset.service = d.service;
      chat.hidden = !chatSources.includes(d.service) || configured(state.providers.find((p) => p.source === d.service));
      chat.disabled = outputBusy || chatBusy;
      chat.setAttribute("aria-label", t("Add {provider} chat", { provider: labels[d.service] || d.name }));
      const key = row.querySelector(".output-key");
      key.hidden = d.service !== "tiktok" || Boolean(d.tiktok) || Boolean(d.key_rejected);
      key.disabled = outputBusy;
      key.setAttribute("aria-label", t("Paste a new key for {name}", { name: d.name }));
      row.querySelector(".card-offers").hidden = [secure, chat, key].every((offer) => offer.hidden);
      row.querySelector(".card-more").hidden = !detail;
      const status = row.querySelector(".output-status");
      const nextStatus = outputState(d);
      const changedStatus = status.dataset.state && status.dataset.state !== nextStatus.toLowerCase();
      status.textContent = t(nextStatus);
      status.dataset.state = nextStatus.toLowerCase();
      if (changedStatus) reveal(status, 0);
      status.title = d.error ? outputError(d, "row") : nextStatus === "Waiting"
        ? t(d.orientation === "vertical" ? "Waiting for vertical input" : "Waiting for landscape input") : "";
      edit.textContent = t(d.key_rejected ? "Fix key" : "Edit");
      edit.setAttribute("aria-label", edit.textContent + " " + d.name);
      status.setAttribute(
        "aria-label",
        d.error ? t("{state}: {error}", { state: t(nextStatus), error: outputError(d, "row") }) : t(nextStatus),
      );
      status.classList.toggle(
        "warn",
        needsAttention(d),
      );
      edit.disabled = outputBusy;
    }
    $("addOutput").disabled = rows.length >= 8 || outputBusy;
    $("outputCap").hidden = rows.length < 8;
    $("outputsEmpty").hidden = !state.snap || rows.length > 0;
    renderOutputHead();
    renderTikTok();
  }
  // Builds without TikTok through Streamlabs offer only the stream-key method.
  const managedAvailable = () => Boolean(state.snap?.tiktok_managed);
  // Vertical outputs only go live when Aitum Vertical sends Mora a second stream. Default to
  // it only once that is set up, so a new TikTok output cannot wait forever by default.
  const verticalReady = () =>
    inputRows().some((i) => i.orientation === "vertical" && i.connected) ||
    ["detected", "waiting", "setup"].includes(state.aitum?.state);
  const outputDialog = $("outputDialog");
  // The pop-up's head names what it edits: the platform of a new output, or an existing one's name and host.
  function renderOutputHead() {
    if (outputEditing === null) return;
    const d = (state.snap?.destinations || []).find((d) => d.id === outputEditing);
    const holder = $("outputDialogTile"), service = d?.service || (outputPicking ? "" : outputService);
    holder.hidden = !service;
    if (service && holder.dataset.service !== service) {
      holder.replaceChildren(tile(service));
      holder.dataset.service = service;
    }
    $("outputBack").hidden = Boolean(d) || outputPicking;
    outputDialog.classList.toggle("picking", outputPicking);
    text("outputEditorTitle", d ? d.name : outputPicking ? t("Add output") : labels[outputService] || t("Custom"));
    const host = d ? (d.tiktok ? (tiktokStatus?.username ? "@" + tiktokStatus.username : "Streamlabs") : d.host) : outputPicking ? "" : t("New output");
    $("outputDialogSub").hidden = !host;
    text("outputDialogSub", host);
    text("saveOutput", t(d ? "Save" : "Add"));
    $("saveOutput").hidden = outputPicking;
  }
  function renderVerticalHint() {
    $("verticalHint").hidden =
      !outputDialog.open || $("outputOrientation").value !== "vertical" || verticalReady();
  }
  function managedEditor() {
    return outputEditing !== null && outputService === "tiktok" && !tiktokManual;
  }
  function editingRemovedOutput() {
    return outputEditing !== null && outputEditing !== "new" && !state.snap?.destinations.some(d => d.id === outputEditing);
  }
  function refreshTikTok(force = false) {
    // A read already under way may have started before the change that asks for this one.
    if (tiktokRead) return force ? tiktokRead.then(() => refreshTikTok()) : tiktokRead;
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
    $("tiktokConnect").classList.toggle("primary-link", !user);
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
      await Promise.all([refreshTikTok(true), refresh(true)]);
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
      picking: outputPicking,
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
    $("outputConnection").hidden = managed || outputPicking;
    $("outputLook").hidden = outputPicking;
    $("tiktokKeyLiveCenter").hidden = managed || outputService !== "tiktok";
    $("outputKeyField").hidden = managed;
    $("outputKey").disabled = managed;
    for (const id of ["outputOrientation", "removeOutput", "saveOutput"]) $(id).disabled = outputBusy;
    $("outputServices").hidden = !outputPicking;
    $("regionField").hidden = !fresh || outputService !== "twitch";
    // Server-and-key services can change both (TikTok issues new ones for each LIVE), so the
    // server stays editable; empty keeps the saved one.
    $("serverField").hidden =
      managed || !["tiktok", "kick", "custom"].includes(outputService);
    $("outputServer").placeholder = !fresh
      ? t("Empty keeps saved server")
      : outputService === "kick"
        ? "rtmps://….live-video.net"
        : t("rtmp:// or rtmps://");
    $("outputKeyNote").hidden = managed || outputPicking || (!fresh && outputService !== "tiktok");
    renderVerticalHint();
    text("outputKeyWhere", t(({
          twitch: "Find the key in Twitch: Creator Dashboard → Settings → Stream → Primary Stream key.",
          youtube: "Find the key in YouTube Studio: Create → Go live, then copy the stream key.",
          tiktok: "Copy the Server URL and Stream key from TikTok LIVE Producer. TikTok makes new ones for each LIVE, so paste both again each time.",
          kick: "Find both in Kick: Creator Dashboard → Channel → Stream URL and Key.",
          custom: "Use the RTMP or RTMPS URL from your server, including its app path.",
        })[outputService]));
    $("removeOutput").hidden = fresh;
    $("saveOutput").classList.toggle("primary", !managed || Boolean(tiktokStatus?.username));
    renderOutputLiveWarn();
    $("outputKeyLabel").textContent = t("Stream key");
    $("outputKey").placeholder = t(fresh ? "Paste key" : "Saved · type a new key to replace it");
  }
  function openOutput(id, trigger, newKey = false) {
    if (outputBusy) return;
    saveOutputDraft();
    outputEditing = id;
    outputRevision++;
    tiktokActionError = "";
    outputTrigger = trigger;
    const d = (state.snap?.destinations || []).find((d) => d.id === id),
      draft = outputDrafts.get(id);
    outputService = draft?.service || d?.service || "twitch";
    // A new output starts at the platform list, unless a cancelled one left typed input behind.
    const typed = draft && [draft.name, draft.key, draft.server, draft.title].some(Boolean);
    outputPicking = id === "new" && (!typed || Boolean(draft.picking));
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
    text("outputError", nativeMessage(d?.error || ""));
    if (!outputDialog.open) outputDialog.showModal();
    outputFields();
    renderOutputs();
    if (outputPicking) focusField($("outputServices").querySelector("button"));
    else if (managedEditor()) { void refreshTikTok(); focusField($("tiktokTitle")); }
    else if (id === "new") focusField(!$("serverField").hidden ? $("outputServer") : $("outputKey"));
    // New key goes straight to pasting, so the field takes focus even after a click.
    else if (newKey) $("outputServer").focus();
    else focusField(d?.key_rejected ? $("outputKey") : $("outputName"));
  }
  function closeOutput() {
    saveOutputDraft();
    outputRevision++;
    $("tiktokToken").value = "";
    $("tiktokTokenFallback").open = false;
    outputEditing = null;
    if (outputDialog.open) outputDialog.close();
    renderOutputs();
    (outputTrigger?.getClientRects().length ? outputTrigger : $("addOutput")).focus();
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
      await refresh(true);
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
    const enabled = !row.enabled, focusBack = keepFocus();
    outputBusy = true;
    try {
      await invoke("update_destination", { id, enabled });
      await refresh(true);
      if (enabled) await ensureReady();
    } catch (e) {
      toast(errorText(e));
      await refresh(true);
    } finally {
      outputBusy = false;
      renderOutputs();
      focusBack();
    }
  }
  async function submitOutput(event) {
    event.preventDefault();
    if (outputBusy) return;
    if (outputPicking) return;
    const editing = outputEditing,
      key = $("outputKey").value.trim(),
      managed = managedEditor();
    let settings, name, saved = false;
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
      if (outputDialog.open) outputDialog.close();
      saved = true;
      await refresh(true);
      // After Stop, Mora stays off until Start Mora or an output is switched on.
      // The pop-up has closed, so a start failure is said where it can be seen.
      if (!state.stopped) await ensureReady().catch(e => toast(errorText(e)));
    } catch (e) {
      if (editing === "new" && typeof e?.applied_id === "string") {
        await refresh(true);
        const applied = state.snap?.destinations.find(d => d.id === e.applied_id);
        if (applied) {
          outputEditing = applied.id; outputRevision++;
          $("outputName").value = applied.name;
          outputDrafts.delete("new");
          changedOutputs.delete("new");
          outputFields();
        }
      }
      text("outputError", errorText(e));
    } finally {
      outputBusy = false;
      $("saveOutput").disabled = false;
      renderOutputs();
      if (saved && document.activeElement === document.body) (editing !== "new" && outputTrigger?.getClientRects().length ? outputTrigger : $("addOutput")).focus();
    }
  }
  const chatDialog = $("chatDialog");
  function makeChatRows() {
    for (const source of Object.keys(labels)) {
      const row = node("div", "item chat-row");
      row.dataset.source = source;
      const info = node("div", "grow");
      const line = node("p", "card-line"), handle = node("span", "chat-handle");
      handle.translate = false;
      line.append(node("span", "output-status chat-status"), handle);
      info.append(node("h2", "row-title", labels[source]), line);
      // Same anatomy as Outputs: status, Edit, switch. Remove lives in the editor.
      const edit = button(t("Edit"), "link chat-edit", () => openChat(source, edit));
      edit.setAttribute("aria-haspopup", "dialog");
      edit.setAttribute("aria-label", t("Edit {provider} chat", { provider: labels[source] }));
      const toggle = button("", "switch chat-toggle", () => toggleChat(source));
      toggle.setAttribute("role", "switch");
      toggle.setAttribute("aria-label", t("Enable {provider} chat", { provider: labels[source] }));
      const more = node("div", "card-more");
      more.append(node("p", "sub chat-channel"));
      row.append(tile(source), info, edit, toggle, more);
      chatNodes.set(source, row);
      $("chatList").append(row);
    }
  }
  // While the editor adds a chat: `chatEditing` is empty until a platform is picked from its list.
  let addingChat = false;
  function unaddedChats() {
    return chatSources.filter((source) => !configured(state.providers.find((p) => p.source === source)) && !state.remembered?.[chatSources.indexOf(source)]);
  }
  function renderAddChat() {
    const open = unaddedChats();
    if (addingChat && chatEditing && !open.includes(chatEditing)) addingChat = false;
    $("chatNone").hidden = open.length < chatSources.length;
    $("addChat").hidden = !open.length || $("chatMessagesPanel").hidden;
    $("addChat").disabled = chatBusy;
    $("chatBack").hidden = !addingChat || !chatEditing;
    for (const choice of $("chatServices").children) choice.hidden = !open.includes(choice.dataset.source);
  }
  const CHAT_STATES = { connected: "Connected", connecting: "Connecting", waiting: "Waiting", paused: "Paused", error: "Failed" };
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
            ? "paused, YouTube's daily limit reached"
            : "paused, YouTube's request limit reached");
      else if (exists && p.state !== "connected")
        summary += " · " + nativeMessage(p.message || p.state);
      if (exists && Number.isFinite(p.retry_seconds)) {
        summary += " · " + t("Retry in {seconds} s", { seconds: p.retry_seconds });
      }
      // The name sits on the card's line; what is left of the sentence is the note under it.
      const said = summary.replace(CHANNEL_MARK, "").replace(/^[\s·]+/, ""), name = row.querySelector(".chat-handle");
      if (name.textContent !== (handle || "")) name.textContent = name.title = handle || "";
      const nextState = exists ? p.state : "off";
      const changedState = row.dataset.state && row.dataset.state !== nextState;
      row.dataset.state = nextState;
      // The state in one word, as in Outputs and Health; the line under the name says why.
      const off = !exists || Boolean(state.chatSettings?.disabled_sources?.[source]);
      const status = row.querySelector(".chat-status");
      status.textContent = t(off ? "Off" : CHAT_STATES[nextState] || "Waiting");
      status.dataset.state = off ? "off" : nextState;
      status.classList.toggle("warn", !off && ["error", "paused"].includes(nextState));
      const note = said === status.textContent ? "" : said.charAt(0).toLocaleUpperCase(language) + said.slice(1);
      if (sub.textContent !== note) sub.textContent = sub.title = note;
      row.querySelector(".card-more").hidden = !note;
      row.toggleAttribute("data-off", off);
      if (changedState) reveal(row, 0);
      sub.classList.toggle(
        "warn",
        exists && ["error", "paused"].includes(p.state),
      );
      // Only chats you added are listed; "+ Add chat" offers the rest.
      row.hidden = !exists && !remembered;
      const edit = row.querySelector(".chat-edit");
      edit.disabled = chatBusy;
      edit.textContent = t("Edit");
      // The spoken name starts with the visible word (label in name).
      edit.setAttribute("aria-label", t("Edit {provider} chat", { provider: labels[source] }));
      const toggle = row.querySelector(".chat-toggle");
      toggle.hidden = !exists && !remembered;
      toggle.disabled = chatBusy;
      toggle.setAttribute("aria-checked", String(!off));
    }
    renderAddChat();
    // A chat that was removed but whose username Mora remembers opens as "Add": its button forgets
    // the username, so it says so instead of offering to remove a chat that isn't there.
    // A chat in the list, set up or switched off with its channel kept, can be removed from there.
    const editingConfigured = Boolean(chatEditing) && configured(state.providers.find((p) => p.source === chatEditing));
    $("removeChat").hidden = !chatEditing || (!editingConfigured && !state.remembered?.[chatSources.indexOf(chatEditing)]);
    $("removeChat").disabled = chatBusy;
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
  // Add chat starts at the list of platforms without one, as Add output does.
  function pickChat() {
    if (chatBusy) return;
    saveChatDraft();
    const last = chatEditing;
    addingChat = true;
    chatEditing = null;
    chatTrigger = $("addChat");
    chatDialog.classList.add("picking");
    text("chatEditorTitle", t("Add chat"));
    $("chatCurrent").hidden = $("chatDialogTile").hidden = true;
    $("chatServices").hidden = false;
    text("chatError", "");
    if (!chatDialog.open) chatDialog.showModal();
    renderChat();
    focusField($("chatServices").querySelector(last ? `[data-source="${last}"]` : ":not([hidden])"));
  }
  function openChat(source, trigger, adding = false) {
    if (chatBusy) return;
    saveChatDraft();
    addingChat = adding;
    chatEditing = source;
    chatTrigger = trigger;
    chatDialog.classList.remove("picking");
    $("chatServices").hidden = true;
    $("chatDialogTile").hidden = false;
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
    text("chatEditorTitle", labels[source]);
    text("chatCurrent", adding ? t("New chat") : configured(p) ? p.channel : remembered);
    $("chatCurrent").translate = adding;
    // The field below already shows the channel.
    $("chatCurrent").hidden = !adding && $("chatCurrent").textContent === $("chatChannel").value;
    $("chatDialogTile").replaceChildren(tile(source));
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
    text("saveChat", t(configured(p) || remembered ? "Save" : "Add"));
    text("chatError", "");
    if (!chatDialog.open) chatDialog.showModal();
    renderChat();
    focusField($("chatChannel"));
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
    if (chatDialog.open) chatDialog.close();
    renderChat();
    focusChatTrigger();
  }
  function focusChatTrigger() {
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
      changedChats.delete(source);
      closeChat();
      // Saved, so Edit opens with the saved channel, not what was typed.
      chatDrafts.delete(source);
      await pollChat(true);
    } catch (e) {
      text("chatError", errorText(e));
    } finally {
      chatBusy = false;
      $("saveChat").disabled = false;
      renderChat();
      if (!chatDialog.open && document.activeElement === document.body) focusChatTrigger();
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
    const focusBack = keepFocus();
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
      focusBack();
    }
  }
  // Remove asks first, over the editor it was chosen in; the editor stays if the answer is Cancel.
  let removeConfirmed = null;
  function askRemove(name, detail, remove) {
    text("removeTitle", t("Remove {name}?", { name }));
    text("removeDetail", detail);
    removeConfirmed = remove;
    $("removeDialog").showModal();
    $("keepRemove").focus();
  }
  $("keepRemove").addEventListener("click", () => dismiss($("removeDialog")));
  $("confirmRemove").addEventListener("click", () => {
    $("removeDialog").close();
    void removeConfirmed();
  });
  async function removeOutput(id) {
    if (outputBusy) return;
    outputBusy = true;
    renderOutputs();
    let problem = "";
    try {
      await invoke("remove_destination", { id });
      $("outputKey").value = "";
      outputDrafts.delete(id);
      changedOutputs.delete(id);
      closeOutput();
    } catch (e) { problem = errorText(e); }
    try { await refresh(true); }
    finally {
      if (problem) text("outputError", problem);
      outputBusy = false;
      renderOutputs();
      if (state.view === "outputs") $(outputEditing === null ? "addOutput" : "removeOutput").focus();
    }
  }
  async function removeChat(source) {
    if (chatBusy) return;
    chatBusy = true;
    chatActionError = "";
    chatRevision++;
    let removed = false;
    try {
      await invoke("audience_disconnect", { source });
      removed = true;
      changedChats.delete(source);
      chatDrafts.delete(source);
      if (chatEditing === source) {
        $("chatKey").value = "";
        closeChat();
        chatDrafts.delete(source);
      }
      await pollChat(true);
    } catch (e) {
      // Beside the button that failed: the page's own line is behind the open pop-up.
      if (chatDialog.open) text("chatError", errorText(e));
      else {
        chatActionError = errorText(e);
        text("chatStatusError", chatActionError);
      }
    } finally {
      chatBusy = false;
      renderChat();
      if (!removed) return;
      const edit = chatNodes.get(source).querySelector(".chat-edit");
      (edit.getClientRects().length ? edit : $("addChat")).focus();
    }
  }
  function renderMessages() {
    if (state.view !== "chat") return;
    for (const view of previews) view.setEmoteProviders(state.chatSettings?.emote_providers || {});
    renderSamples();
  }
  const CHAT_KINDS = {
    twitch: [["msg", "Messages"], ["sub", "Subs"], ["gift", "Gifts"], ["bits", "Bits"], ["raid", "Raids"], ["announce", "Announcements"]],
    youtube: [["msg", "Messages"], ["superchat", "Super Chats"], ["sticker", "Super Stickers"], ["member", "Memberships"], ["giftmember", "Gift memberships"]],
    tiktok: [["msg", "Messages"], ["gift", "Gifts"], ["like", "Likes"], ["follow", "Follows"], ["share", "Shares"], ["join", "Joins"]],
    kick: [["msg", "Messages"], ["sub", "Subs"]],
  };
  let filterSurface = "dock", filterPlatform = "twitch";
  const kindsDialog = $("kindsDialog");
  // How many of a platform's types a surface shows: none while the platform is off there.
  const shownKinds = (settings, surface, platform) => surface === "on_stream" && !streamSourceOn(settings, platform) ? 0
    : CHAT_KINDS[platform].filter(([kind]) => chatKindOn(settings, surface, platform, kind)).length;
  // A row's summary: the platforms it shows, then how many of their types are hidden.
  function surfaceSummary(settings, surface) {
    const shown = chatSources.filter((p) => shownKinds(settings, surface, p));
    if (!shown.length) return t("Nothing");
    const hidden = shown.reduce((sum, p) => sum + CHAT_KINDS[p].length - shownKinds(settings, surface, p), 0);
    return (shown.length === chatSources.length ? t("All platforms") : shown.map((p) => labels[p]).join(", "))
      + (hidden ? " · " + translatedCount(hidden, "{count} type hidden", "{count} types hidden") : "");
  }
  // One pop-up for what chat shows: the dock's and the one on stream, a platform at a time.
  function openKinds(surface, trigger) {
    filterSurface = surface; kindsTrigger = trigger;
    // Open on a platform that shows something here, if there is one.
    const settings = state.chatSettings || defaultChatSettings();
    filterPlatform = chatSources.find((p) => shownKinds(settings, surface, p)) || "twitch";
    text("kindsTitle", t(surface === "dock" ? "Chat dock" : "Chat on stream"));
    $("dockManualToggle").hidden = surface !== "dock";
    renderChatSettings();
    kindsDialog.showModal();
  }
  let kindsTrigger = null;
  kindsDialog.addEventListener("close", () => { if (kindsTrigger?.getClientRects().length) kindsTrigger.focus(); });
  $("kindsPlatforms").append(...chatSources.map((platform) => {
    const choice = button(labels[platform], "", () => { filterPlatform = platform; renderChatSettings(); });
    choice.dataset.kindsPlatform = platform;
    choice.translate = false;
    return choice;
  }));
  $("editChatDock").addEventListener("click", (event) => openKinds("dock", event.currentTarget));
  $("editChatOnStream").addEventListener("click", (event) => openKinds("on_stream", event.currentTarget));
  $("editViewersDock").addEventListener("click", () => { $("viewersDialog").showModal(); renderSamples(); });
  $("viewersDialog").addEventListener("close", () => $("editViewersDock").focus());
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
  function settingsSwitch(label, value, onClick) {
    label = t(label);
    const row = node("div", "item toggle");
    const copy = node("div", "grow");
    copy.append(node("h3", "", label));
    row.append(copy);
    const toggle = button("", "switch", onClick);
    toggle.setAttribute("role", "switch"); toggle.setAttribute("aria-label", label);
    toggle.setAttribute("aria-checked", String(value));
    row.append(toggle); return row;
  }
  // A page's setting: its name, then the switch or value that changes it.
  function settingLine(label, control) {
    const row = node("div", "ln");
    row.append(node("span", "ln-t", label), control);
    return row;
  }
  const OTHER_STREAM_SOURCES = ["youtube", "tiktok", "kick"];
  // Twitch's rule keeps other platforms off a Twitch stream until one is turned on by hand.
  const streamSourceOn = (settings, platform) =>
    settings.on_stream_sources?.[platform] !== false && !(state.streamPolicy?.twitch_rule && platform !== "twitch");
  // Twitch's rule (only Twitch chat on a Twitch stream) is part of this switch: turning on
  // another platform stops following it, with a warning on the page, and turning the last
  // other platform off follows it again.
  $("streamSourceToggle").addEventListener("click", () => {
    const platform = filterPlatform;
    const turningOn = $("streamSourceToggle").getAttribute("aria-checked") !== "true";
    void saveChatSettings((next) => {
      next.on_stream_sources = { ...(next.on_stream_sources || {}) };
      const policyNow = state.streamPolicy || { allowed: [] };
      const shown = (p) => p !== platform && next.on_stream_sources[p] !== false && (!policyNow.twitch_rule || p === "twitch");
      if (turningOn && platform !== "twitch" && policyNow.twitch_rule) {
        next.follow_twitch_rules = false;
        // Platforms the rule was hiding stay off until chosen.
        for (const other of OTHER_STREAM_SOURCES) if (other !== platform) next.on_stream_sources[other] = false;
      }
      next.on_stream_sources[platform] = turningOn;
      if (!turningOn && !OTHER_STREAM_SOURCES.some(shown)) next.follow_twitch_rules = true;
    });
  });
  function renderChatSettings() {
    renderChatSources();
    const settings = state.chatSettings || defaultChatSettings();
    applyChatPresentation();
    $("dockText").value = settings.dock_text;
    $("hideCommonBots").setAttribute("aria-checked", String(settings.hide_bots));
    $("highlightMyName").setAttribute("aria-checked", String(settings.highlight_name));
    const emotes = $("emoteSettings"), focusedEmote = document.activeElement?.dataset.emote;
    const emoteFlip = (id) => () => saveChatSettings((s) => { s.emote_providers[id] = !(s.emote_providers[id] ?? true); });
    // Only problems get a note; failing to reach a service outranks a missing image.
    const emoteProblem = (id) => {
      const codes = Object.entries(state.emoteStatus).filter(([key]) => key.endsWith("." + id)).map(([, code]) => code);
      return codes.includes("unreachable") ? "unreachable" : codes.includes("image_missing") ? "image_missing" : "";
    };
    const emoteStatus = (id) => ({ unreachable: t("Couldn't load emotes · names show as text"), image_missing: t("Image unavailable · name shown") })[emoteProblem(id)] || "";
    const emoteRows = [["native", "Platform emotes"], ["7tv", "7TV"], ["bttv", "BetterTTV"], ["ffz", "FrankerFaceZ"]].map(([id, label]) => {
      const row = settingLine(t(label), settingsSwitch(label, settings.emote_providers?.[id] ?? true, emoteFlip(id)).querySelector(".switch"));
      const toggle = row.lastElementChild, status = emoteStatus(id);
      toggle.dataset.emote = id;
      // A problem stands on the line it is about; the pointer and screen readers get the consequence too.
      if (status) {
        const problem = node("span", "ln-note" + (emoteProblem(id) === "unreachable" ? " warn" : ""), status.split(" · ")[0]);
        problem.title = status;
        toggle.setAttribute("aria-label", t(label) + " · " + status);
        toggle.before(problem);
      }
      return row;
    });
    emotes.replaceChildren(...emoteRows);
    if (focusedEmote) emotes.querySelector(`[data-emote="${focusedEmote}"]`)?.focus();
    renderSamples();
    const rows = $("chatFilterRows"), focusedKind = document.activeElement?.closest?.("#chatFilterRows") ? document.activeElement.dataset.kind : null;
    const surface = filterSurface, platform = filterPlatform;
    const kinds = CHAT_KINDS[platform].map(([kind, label]) => {
      const key = `${platform}.${kind}`;
      const row = settingsSwitch(label, chatKindOn(settings, surface, platform, kind), () => saveChatSettings((s) => { s[surface].kinds[key] = !chatKindOn(s, surface, platform, kind); }));
      const toggle = row.querySelector(".switch");
      toggle.classList.add("kind-check");
      toggle.dataset.kind = kind;
      toggle.dataset.platform = platform;
      return row;
    });
    rows.replaceChildren(...kinds);
    if (focusedKind) rows.querySelector(`[data-kind="${focusedKind}"]`)?.focus();
    $("giftMinimumRow").hidden = platform !== "tiktok" || !chatKindOn(settings, surface, platform, "gift");
    if (document.activeElement !== $("giftMinimum")) $("giftMinimum").value = String(settings[surface].gift_min_coins || 0);
    text("hiddenPeopleSummary", settings.hidden_people.length ? settings.hidden_people.join(", ") : t("None"));
    text("highlightWordsSummary", settings.highlight_words.length ? settings.highlight_words.join(", ") : t("None"));
    for (const [list, id, verb] of [[settings.hidden_people, "hiddenPeople", "Stop hiding {name}"], [settings.highlight_words, "highlightWords", "Stop highlighting {name}"]]) {
      const box = $(id), focused = document.activeElement?.closest?.("#" + id) ? document.activeElement.dataset.name : null;
      box.replaceChildren();
      for (const name of list) {
        const chip = node("div", "item tag"); chip.setAttribute("role", "listitem"); chip.append(node("span", "grow", name));
        const remove = button("", "", () => saveChatSettings((s) => { const key = id === "hiddenPeople" ? "hidden_people" : "highlight_words"; s[key] = s[key].filter((v) => v !== name); }));
        remove.append(icon("x")); remove.setAttribute("aria-label", t(verb, { name })); remove.dataset.name = name; chip.append(remove); box.append(chip);
      }
      if (focused !== null) (box.querySelector(`[data-name="${CSS.escape(focused)}"]`) || box.querySelector("button") || $(id === "hiddenPeople" ? "hidePerson" : "highlightWord")).focus();
    }
  }
  $("dockText").addEventListener("change", (event) => saveChatSettings((s) => { s.dock_text = event.target.value; }));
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
  for (const [form, input, key] of [["hidePersonForm", "hidePerson", "hidden_people"], ["highlightWordForm", "highlightWord", "highlight_words"]]) $(form).addEventListener("submit", async (event) => {
    event.preventDefault(); const draft = $(input).value, value = draft.trim().replace(LEADING_AT, ""); if (!value) return;
    const saved = await saveChatSettings((s) => { if (!s[key].some((v) => v.toLowerCase() === value.toLowerCase())) s[key].push(value); });
    if (saved && $(input).value === draft) $(input).value = "";
  });
  for (const [open, dialog, input] of [["editHiddenPeople", "peopleDialog", "hidePerson"], ["editHighlightWords", "wordsDialog", "highlightWord"]]) {
    $(open).addEventListener("click", () => { $(dialog).showModal(); focusField($(input)); });
    $(dialog).addEventListener("close", () => { $(input).value = ""; $(open).focus(); });
  }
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
    const revision = chatRevision;
    chatPromise = invoke("audience_snapshot")
      .then((update) => {
        if (revision !== chatRevision) return;
        twitchBadgeStatus = update.twitch_badge_status || "";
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
        if (settingsChanged || emoteChanged) renderChatSettings();
        state.remembered = update.remembered || [];
        renderTwitchStrip();
        state.chatOverlayOn = Boolean(update.overlay_enabled);
        state.streamPolicy = update.stream_policy || state.streamPolicy;
        previews.forEach((view) => view.setHideMarks(update.hide_marks));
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
  // The chat and viewers docks share one link token; each has its own entry in OBS.
  const docks = {
    chat: {
      added: "dockAdded", add: "addObsDock", edit: "editChatDock", manual: "dockManualToggle", dialog: "kindsDialog", result: "dockResult",
      link: () => state.dock?.link,
      title: () => t("Add Mora chat yourself"),
      name: () => t("Name the dock Mora chat and paste this link."),
      already: () => t("Mora chat is already in OBS. If you can't see it, tick it under Docks, then close OBS once so it keeps the dock in place."),
      done: () => t("Added. When OBS opens, Mora chat is at its right edge; if not, tick it under Docks. Drag it where you want it, then close OBS once so it keeps the spot."),
    },
    viewers: {
      added: "viewersDockAdded", add: "addViewersDock", edit: "editViewersDock", manual: "viewersManualToggle", dialog: "viewersDialog", result: "viewersDockResult",
      link: () => state.dock?.viewers_link,
      title: () => t("Add Mora viewers yourself"),
      name: () => t("Name the dock Mora viewers and paste this link."),
      already: () => t("Mora viewers is already in OBS. If you can't see it, tick it under Docks, then close OBS once so it keeps the dock in place."),
      done: () => t("Added. When OBS opens, Mora viewers is at its right edge; if not, tick it under Docks. Drag it where you want it, then close OBS once so it keeps the spot."),
    },
  };
  // One result shows at a time, under the row it is about.
  function dockSay(id, message) {
    // Under an open pop-up the row can't be read, so the message shows above it instead.
    if (message && document.querySelector("dialog[open]")) { toast(message); return; }
    for (const other of ["dockResult", "viewersDockResult"]) text(other, other === id ? message : "");
  }
  let manualDock = "chat", manualOpener = null;
  function openDockManual(kind, opener) {
    manualDock = kind;
    manualOpener = opener;
    const added = state.encoder === "slobs" || Boolean(state[docks[kind].added]);
    text("dockManualTitle", added ? t("Dock link") : docks[kind].title());
    $("dockManual").hidden = added;
    $("dockManualFind").hidden = !added || state.encoder === "slobs";
    text("dockManualFind", docks[kind].already());
    text("dockManualName", docks[kind].name());
    text("dockManualLink", maskedLink(docks[kind].link()));
    if (!$("dockManualDialog").open) $("dockManualDialog").showModal();
  }
  // Dock and On stream: each example follows its own settings, so a choice shows its result.
  const SAMPLE_VIEWERS = { twitch: 1284, youtube: 342, tiktok: 512, kick: 57 };
  const sampleShows = (settings, surface, source) => chatKindOn(settings, surface, source, "msg") && (surface === "dock" || streamSourceOn(settings, source));
  function sampleTile(source) {
    const el = node("span", "sample-tile"), presentation = window.MoraChatPresentation;
    el.dataset.source = source;
    el.append(presentation.svg(presentation.MARKS[source], "chat-mark"));
    return el;
  }
  function fillViewersSample(host) {
    host.dataset.look = state.dockLook;
    host.dataset.show = state.viewersShow;
    if (!changedSince(host.id, [state.viewersShow])) return;
    const total = node("div", "viewers-total"), head = node("p"), live = node("span", "sample-pill live", t("ON AIR"));
    live.prepend(node("i"));
    live.append(node("b", "num", "0:45:09"));
    head.append(live, node("span", "", t("Viewers")));
    total.append(head, node("strong", "num", number(Object.values(SAMPLE_VIEWERS).reduce((sum, n) => sum + n, 0))));
    const cells = chatSources.map((source) => {
      const cell = node("div", "viewers-cell");
      cell.append(sampleTile(source), node("span", "", labels[source]), node("strong", "num", number(SAMPLE_VIEWERS[source])));
      return cell;
    });
    const caption = head.lastElementChild;
    host.replaceChildren(...(state.viewersShow === "platforms" ? [] : [total]), ...(state.viewersShow === "total" ? [] : cells));
    // The caption is dropped where the time and a long translation leave it no room.
    caption.hidden = head.scrollWidth > head.clientWidth + 1;
  }
  // The Messages example: a bot, one emote from each service, a highlighted word and your own name.
  const COMMON_BOTS = ["nightbot", "streamelements"];
  let filterRound = 0;
  function renderFilterSample(settings) {
    const rows = testRows?.();
    if (rows?.length) { delete renderedKeys.filterSample; previews.forEach((view) => view.update(rows)); return; }
    const name = state.providers.find((p) => p.source === "twitch" && p.channel)?.channel || "yourname";
    const word = settings.highlight_words[0];
    if (!changedSince("filterSample", [settings.emote_providers, settings.hide_bots, settings.hidden_people, settings.highlight_name, word, name])) return;
    const emote = (id, shown, plain) => (settings.emote_providers?.[id] ?? true ? shown : plain);
    const hidden = settings.hidden_people.map((person) => person.toLowerCase());
    const lines = [
      ["twitch", "Nightbot", "Follow the channel for updates!"],
      ["twitch", "clutchfan", "that was close " + emote("native", "😂", "LUL")],
      ["kick", "k_rogue", "no way " + emote("7tv", "🐱", "catJAM")],
      ["twitch", "nightowl_77", emote("bttv", "😰", "monkaS") + " " + emote("ffz", "😴", "LilZ")],
      ["youtube", "Alex T.", `when is the ${word || "giveaway"}?`, Boolean(word)],
      ["tiktok", "sunny.clips", `@${name} what sens?`, settings.highlight_name],
    ].filter(([, author]) => !hidden.includes(author.toLowerCase()) && !(settings.hide_bots && COMMON_BOTS.includes(author.toLowerCase())));
    const first = ++filterRound * 100 - 1e9;
    for (const view of previews) view.update(lines.map(([source, author, said], i) => ({ seq: first + i, source, author, color: null, badges: [], text: said, at: 0 })));
    lines.forEach(([, , , marked], i) => { if (marked) for (const row of $("chatStyle").querySelectorAll(`[data-seq="${first + i}"]`)) row.classList.add("marked"); });
  }
  function renderSamples() {
    const settings = state.chatSettings || defaultChatSettings();
    if ($("viewersDialog").open) fillViewersSample($("viewersDialogSample"));
    if (!$("chatFiltersPanel").hidden) renderFilterSample(settings);
    if (!$("chatDockPanel").hidden) {
      const scene = $("dockScene");
      scene.dataset.look = state.dockLook;
      scene.style.setProperty("--ui", (({ S: 12, L: 15, XL: 17 })[settings.dock_text] || 13) / 13);
      dockPreview.setMode(nameStyle);
      dockPreview.setLook(state.dockLook);
      dockPreview.update(sampleChat.messages.filter((m) => sampleShows(settings, "dock", m.source)));
      if (!$("dockSampleHead").childElementCount) {
        const delay = node("span", "sample-pill");
        delay.append(icon("timer"), node("b", "", t("{seconds} s", { seconds: number(30) })));
        $("dockSampleHead").append(...chatSources.map(sampleTile), node("span", "grow"), delay);
      }
      fillViewersSample($("viewersSample"));
    }
    if (!$("chatStreamPanel").hidden) {
      streamPreview.setMode(nameStyle);
      streamPreview.setLook(bubbleLook);
      streamPreview.setHideMarks(settings.hide_marks_on_stream);
      streamPreview.update(sampleChat.messages.filter((m) => sampleShows(settings, "on_stream", m.source)));
      text("badgeSampleValue", t("{seconds} s", { seconds: number(30) }));
      $("badgeScene").toggleAttribute("data-off", !state.snap?.overlay_enabled);
      $("streamScene").toggleAttribute("data-off", !state.chatOverlayOn);
    }
    scheduleSample();
  }
  function renderOverlays() {
    if (state.view !== "chat") return;
    const streamlabs = state.encoder === "slobs";
    $("streamlabsDockNote").hidden = !streamlabs;
    const enabled = Boolean(state.snap?.overlay_enabled);
    $("overlayToggle").setAttribute("aria-checked", String(enabled));
    $("badgeLinkRow").hidden = !enabled;
    $("chatOverlayToggle").setAttribute(
      "aria-checked",
      String(state.chatOverlayOn),
    );
    $("chatLinkRow").hidden = !state.chatOverlayOn;
    for (const dock of Object.values(docks)) {
      // Streamlabs has no docks: there the button copies the link for a browser window.
      const added = !streamlabs && Boolean(state[dock.added]);
      $(dock.add).disabled = dockBusy || !state.dock || added;
      $(dock.add).classList.toggle("added", added);
      text(dock.add, t(streamlabs ? "Copy link" : added ? "Added" : "Add to OBS"));
      // Once the dock is in OBS, its link is all the pop-up still has to offer.
      text(dock.manual, t(streamlabs || added ? "Dock link" : "Add it yourself"));
    }
    text("dockManualLink", maskedLink(docks[manualDock].link()));
    $("copyDockManual").disabled = !state.dock;
    $("newDockLink").disabled = !state.dock;
    $("dockLook").value = state.dockLook;
    for (const button of document.querySelectorAll("[data-viewers-show]"))
      button.setAttribute("aria-pressed", String(button.dataset.viewersShow === state.viewersShow));
    renderChatSources();
    renderSamples();
  }
  // On-stream chat reaches every enabled output, so it follows their platform rules. The
  // backend enforces the same policy; this only explains it and edits the selection.
  function renderChatSources() {
    const settings = state.chatSettings || defaultChatSettings();
    const policy = state.streamPolicy || { allowed: [], outputs: [], twitch_rule: false, mixed_on_twitch: false, tiktok_reach_risk: false };
    const viewersChoice = document.querySelector(`[data-viewers-show="${state.viewersShow}"]`);
    for (const [id, summary] of [["chatDockSummary", surfaceSummary(settings, "dock")],
      ["viewersDockSummary", viewersChoice?.textContent || ""], ["chatOnStreamSummary", surfaceSummary(settings, "on_stream")]]) {
      text(id, summary); $(id).title = summary;
    }
    const onStream = filterSurface === "on_stream", sourceOn = streamSourceOn(settings, filterPlatform);
    $("streamSourceRow").hidden = !onStream;
    text("streamSourceLabel", t("Show {platform} chat on stream", { platform: labels[filterPlatform] }));
    $("streamSourceToggle").setAttribute("aria-checked", String(sourceOn));
    $("streamSourceToggle").disabled = chatBusy;
    // What a platform shows can be chosen before it is turned on, so the checks stay usable.
    $("chatFilterRows").classList.toggle("quiet", onStream && !sourceOn);
    for (const choice of $("kindsPlatforms").children)
      choice.setAttribute("aria-pressed", String(choice.dataset.kindsPlatform === filterPlatform));
    $("tiktokLinkRow").hidden = !onStream || !state.chatOverlayOn || filterPlatform !== "tiktok";
    // Mixed chat on a Twitch stream is allowed, with its consequence under the platform rows.
    $("streamMixedWarn").hidden = !policy.mixed_on_twitch || !state.chatOverlayOn;
    // TikTok limits pointing viewers elsewhere, so a TikTok output offers hiding the logos.
    const marksRow = $("hideMarksRow");
    marksRow.hidden = filterSurface !== "on_stream" || !policy.outputs.includes("tiktok");
    $("hideMarksToggle").setAttribute("aria-checked", String(Boolean(settings.hide_marks_on_stream)));
    $("hideMarksToggle").disabled = chatBusy;
    $("hideMarksWarn").hidden = !policy.tiktok_reach_risk;
  }
  async function setOverlay() {
    try {
      await invoke("set_overlay", { enabled: !state.snap?.overlay_enabled });
      text("overlayError", "");
      await refresh(true);
    } catch (e) {
      text("overlayError", errorText(e));
    }
  }
  const FELL_BEHIND = "Mora fell behind, so viewers are a little further behind. Set the delay again to correct it.";
  function renderHealth() {
    const runtime = state.snap?.runtime;
    if (runtime) {
      const logging = state.snap?.logging;
      // Only a logging problem is worth a word; a working log file needs none.
      const logIssue = !logging || logging.state === "unavailable" ? t("Log file unavailable.")
        : logging.state === "writing" && logging.dropped_records
          ? translatedCount(logging.dropped_records, "{count} log line skipped.", "{count} log lines skipped.") : "";
      // Report a problem's own pop-up says what the report leaves out.
      text("diagnosticMode", [runtime.mode === "debug" ? t("Debug build.") : "", logIssue].filter(Boolean).join(" "));
      $("diagnosticMode").title = t("Build {id} · {reason}", { id: runtime.build_id, reason: t(runtime.reason.replaceAll("-", " ")) });
    }
    if (state.view !== "health") return;
    const s = state.snap || {},
      rate = Number(s.input_bytes_per_sec) || 0;
    const notice =
      s.error ||
      (inputRows().some(i => i.error) ? "An input needs attention. See its recovery message below." : "") ||
      (!s.broadcasting
        ? "Waiting for your stream"
        : s.lowered_to_ms != null
          ? "Your bitrate is too high for the delay you chose, so Mora lowered it for this stream. Set your bitrate to 8,000 kbps or less."
        : rate > state.rateWarnBytes
          ? "Your stream is above Twitch's 8.5 Mbps limit. Set your bitrate to 8,000 kbps or less."
          : s.forced_cuts
            ? "Mora had to shorten the delay during this broadcast. A lower bitrate leaves room for longer delays."
            : s.timing_resets
              ? FELL_BEHIND
              : s.dropped_total || s.catch_up_skips_total
                ? "An output dropped or skipped video during this broadcast. See History."
                : (s.destinations || []).some(needsAttention)
                  ? "An output needs attention. See its recovery message below."
                : (s.destinations || []).some(d => d.enabled && inputWaiting(d)) ? "Some outputs are waiting for their input" : "");
    text("healthNowSummary", nativeMessage(notice || "Everything is running normally"));
    // An all-clear needs no sentence; a problem leads the page.
    // Before a stream each row already says it waits.
    $("healthNowSummary").hidden = !notice || notice === "Waiting for your stream";
    // Falling behind is corrected by setting the delay again, so offer that here (PA-3).
    const reset = applied();
    $("healthReset").hidden = notice !== FELL_BEHIND || !(reset > 0);
    text("healthReset", reset % 60 === 0 && reset >= 60
      ? t("Set {minutes} min again", { minutes: reset / 60 })
      : t("Set {seconds} s again", { seconds: reset }));
    const inputs = inputRows();
    const inputRate = (orientation) => Number(inputs.find(i => i.orientation === orientation)?.input_bytes_per_sec ?? (orientation === "landscape" ? rate : 0)) || 0;
    const shownInputs = inputs.length ? inputs : [{orientation:"landscape", connected:false, state:"waiting"}, {orientation:"vertical", connected:false, state:"waiting"}];
    const times = n => n === 1 ? t("once") : n === 2 ? t("twice") : t("{number} times", { number: number(n) });
    const rateMark = "\u2063";
    const inputPanels = shownInputs.map((i) => {
      const live = i.connected || i.state === "ending", used = inputUsed(i), measured = live && inputRate(i.orientation);
      const quality = [i.forced_cuts ? t("Delay shortened {times}", { times: times(i.forced_cuts) }) : "",
        i.timing_resets ? t("Mora fell behind {times} (+{seconds} s)", { times: times(i.timing_resets), seconds: decimal.format(i.timing_reset_ms / 1000) }) : "",
        i.connected && i.gop_ms > KEYFRAME_MAX_MS ? t("Keyframes every {seconds} s", { seconds: decimal.format(i.gop_ms / 1000) }) : ""].filter(Boolean).join(" · ");
      const status = t(i.error ? "Needs attention" : i.connected ? "Receiving" : i.state === "ending" ? "Ending" : !used ? "Not used" : "Waiting");
      const panel = node("div", "health-input"), warn = Boolean(i.error || quality);
      panel.dataset.orientation = i.orientation;
      // The input carries the bitrate: Mora never re-encodes, so every output sends the same.
      const figure = node("p", measured ? "health-rate num" : "health-rate none");
      if (measured) {
        const [before, after] = t("{rate} kbps", { rate: rateMark }).split(rateMark).map((part) => part.trim());
        figure.append(before && node("small", "", before + " "), kbps(measured), after && node("small", "", " " + after));
      } else figure.textContent = status;
      panel.append(figure, node("h2", "", inputName(i.orientation)));
      if (measured) {
        const word = node("p", warn ? "output-status warn" : "output-status", status);
        word.dataset.state = i.error ? "error" : i.connected ? "connected" : "ending";
        panel.append(word);
      }
      const problem = [i.error ? nativeMessage(i.error) : "", quality].filter(Boolean).join(" · ");
      if (problem) panel.append(node("p", "health-problem warn", problem));
      return panel;
    });
    if (inputPanels.length !== $("healthInputStates").childElementCount || inputPanels.some((panel, index) => !panel.isEqualNode($("healthInputStates").children[index])))
      $("healthInputStates").replaceChildren(...inputPanels);
    const word = (label, stateKey, warn) => {
      const el = node("span", warn ? "output-status warn" : "output-status", label);
      el.dataset.state = stateKey;
      return el;
    };
    // One row for each output, with its platform's chat beside it; a chat without an output has its own row.
    const chats = new Map(chatSources.map((source) => [source, state.providers?.find((p) => p.source === source)]).filter(([, p]) => configured(p)));
    const chatCell = (source) => {
      const p = chats.get(source);
      if (!p) return { cell: node("span", "none", "–"), note: "" };
      chats.delete(source);
      const off = Boolean(state.chatSettings?.disabled_sources?.[source]), connected = !off && p.state === "connected";
      const label = t(off ? "Off" : connected ? "Connected" : "Waiting"), why = connected || off ? "" : nativeMessage(p.message || p.state);
      return { cell: word(label, off ? "off" : connected ? "connected" : "waiting", !off && !connected), note: why === label ? "" : why };
    };
    const healthRow = (lead, name, output, chat, problem = "") => ({ lead, name, note: [problem, chat.note].filter(Boolean).join(" · "), warn: Boolean(problem || chat.note), cells: [output, chat.cell] });
    const platforms = (s.destinations || []).map((d) => healthRow(tile(d.service), d.name,
      word(t(outputState(d)), outputState(d).toLowerCase(), needsAttention(d)), chatCell(d.service),
      // A line appears only for a problem: the recovery message, drops or skips.
      [outputProblem(d, "health"),
        d.enabled && d.dropped ? t("{count} dropped", { count: number(d.dropped) }) : "",
        d.enabled && d.catch_up_skips ? t("jumped ahead to catch up {times}", { times: times(d.catch_up_skips) }) : ""].filter(Boolean).join(" · ")));
    for (const source of [...chats.keys()]) platforms.push(healthRow(tile(source), labels[source], node("span", "none", "–"), chatCell(source)));
    $("healthPlatforms").hidden = !platforms.length;
    showMatrix($("healthPlatforms"), [t("Output"), t("Chat")], platforms);
  }
  async function refreshHistory() {
    try {
      history = await invoke("health_events");
      renderHistory();
    } catch {
      historyNote(t("Could not read history. Open History again to retry."));
    }
  }
  let historyExpanded = false;
  const HISTORY_DELAY_DETAIL = {
    "Delay {from} s → {to} s. Viewers replayed {seconds} s.": "{from} s → {to} s. Viewers replayed {seconds} s.",
    "Delay {from} s → {to} s. Viewers skipped {seconds} s.": "{from} s → {to} s. Viewers skipped {seconds} s.",
  };
  function renderHistory() {
    if (state.view !== "health") return;
    const grouped = [];
    for (const event of history) {
      const previous = grouped.at(-1);
      if (previous && previous.kind === event.kind && previous.subject === event.subject && previous.detail === event.detail && JSON.stringify(previous.fields) === JSON.stringify(event.fields)) { previous.count++; previous.at_ms = Math.max(previous.at_ms, event.at_ms); }
      else grouped.push({ ...event, count: 1 });
    }
    // Newest first, as Rust sends them.
    const visible = historyExpanded ? grouped : grouped.slice(0, 10);
    // When, who (an output, or Mora's own delay and buffer) and what, in warning colour when viewers were affected.
    const warnKinds = new Set(["down", "drop", "cut", "skip", "reset"]);
    const services = new Map((state.snap?.destinations || []).map((d) => [d.id, d.service]));
    const today = new Date().toDateString();
    const clock = new Intl.DateTimeFormat(language, { hour: "numeric", minute: "2-digit" });
    const dated = new Intl.DateTimeFormat(language, { weekday: "short", hour: "numeric", minute: "2-digit" });
    const repeats = (n) => n === 2 ? t("twice") : t("{number} times", { number: number(n) });
    $("healthEvents").replaceChildren(...visible.map(event => {
      const row = node("div", "history-row");
      // Mora's own events are named for what they concern: the delay, or Mora for a buffer cut.
      const relay = !event.subject, cut = relay && event.kind === "cut";
      const lead = relay ? tile(null, cut ? "scissors" : "timer") : tile(services.get(event.destination_id) || null);
      const name = cut ? "Mora" : relay ? t("Delay") : event.subject;
      const title = node("h3", "", name);
      title.title = name;
      if (cut) title.translate = false;
      // Under the Delay title, a delay change drops its leading "Delay".
      const template = HISTORY_DELAY_DETAIL[event.detail] || event.detail || "";
      const said = t(template, event.fields || {});
      const detail = event.count > 1 ? said.replace(/\.$/, "") + " · " + repeats(event.count) : said;
      const line = node("p", warnKinds.has(event.kind) ? "warn" : "", detail);
      line.title = detail;
      const at = new Date(event.at_ms);
      const when = node("time", "history-time num", (at.toDateString() === today ? clock : dated).format(at));
      when.dateTime = at.toISOString();
      row.append(when, lead, title, line);
      return row;
    }));
    const hidden = grouped.length - visible.length;
    $("historyShowAll").hidden = !hidden;
    text("historyShowAll", t("Show all {count}", { count: number(grouped.length) }));
    historyNote(history.length ? "" : t("No events recorded yet"));
  }
  function historyNote(message) {
    $("historyCount").hidden = !message;
    if (message) $("historyCount").textContent = message;
  }
  function selectHealth(id, focus = false) {
    chooseTab(id, focus);
    renderLastStreamActions();
    if (id === "tabHistory") void refreshHistory();
    if (id === "tabLastStream") void refreshLastStream();
  }
  function shortcutLabel(value) {
    return value
      ? value.replace(KEY_CODE, "$1").replace(DIGIT_CODE, "$1")
      : t("Set key");
  }
  // The keyboard above the list: each shortcut's key says what it does, and pointing at a
  // shortcut shows the keys held with it.
  const KEYBOARD = [
    [["Backquote", "`"], ...[..."1234567890"].map((n) => ["Digit" + n, n]), ["Minus", "-"], ["Equal", "="], ["Backspace", "Back", 2]],
    [["Tab", "Tab", 1.5], ...[..."QWERTYUIOP"].map((n) => ["Key" + n, n]), ["BracketLeft", "["], ["BracketRight", "]"], ["Backslash", "\\", 1.5]],
    [["CapsLock", "Caps", 1.75], ...[..."ASDFGHJKL"].map((n) => ["Key" + n, n]), ["Semicolon", ";"], ["Quote", "'"], ["Enter", "Enter", 2.25]],
    [["Shift", "Shift", 2.25], ...[..."ZXCVBNM"].map((n) => ["Key" + n, n]), ["Comma", ","], ["Period", "."], ["Slash", "/"], ["", "Shift", 2.75]],
    [["Ctrl", "Ctrl", 1.25], ["Super", "Win", 1.25], ["Alt", "Alt", 1.25], ["Space", "", 6.25], ["", "Alt", 1.25], ["", "Fn", 1.25], ["", "Menu", 1.25], ["", "Ctrl", 1.25]],
  ];
  const FUNCTION_KEYS = [["Escape", "Esc", 1.5], ...Array.from({ length: 12 }, (_, i) => ["F" + (i + 1), "F" + (i + 1), 1.125])];
  let pointedShortcut = null;
  function renderKeyboard() {
    if (!$("shortcutsDialog").open || !changedSince("keyboard", [shortcuts, pointedShortcut, recording])) return;
    const legends = { add: "30 s", p60: "60 s", p120: "2 min", remove: "Live", ahead10: "−10 s", ahead30: "−30 s" };
    const owners = new Map(Object.entries(shortcuts).filter(([, value]) => value).map(([action, value]) => [value.split("+").at(-1), action]));
    const shown = recording ? null : shortcuts[pointedShortcut] ? pointedShortcut : Object.keys(shortcuts).find((action) => shortcuts[action]);
    const held = shown ? shortcuts[shown].split("+").slice(0, -1) : [];
    $("keyboardPicture").replaceChildren(...[FUNCTION_KEYS, ...KEYBOARD].map((keys, line) => {
      const row = node("div", line ? "" : "keys-f");
      row.append(...keys.map(([code, label, width]) => {
        const owner = owners.get(code), key = node("span", owner ? (owner === shown ? "set hot" : "set") : held.includes(code) ? "held" : "", label);
        if (width) key.style.setProperty("--u", width);
        if (owner) key.append(node("small", "", t(legends[owner])));
        return key;
      }));
      return row;
    }));
  }
  // Back up, Restore and Delete all data run one at a time and report where they were chosen.
  const APPEARANCE_KEYS = ["mora.appearance", "mora.accent", "mora.accentCustom", "mora.themeCustom", "mora.darkTheme"];
  const DATA_BUTTONS = ["deleteBackUp", "backUpSettings", "openRestore", "openDeleteData", "chooseBackup", "confirmDeleteData"];
  let dataBusy = false;
  // Restore and Delete all data stop Mora, so they wait for the broadcast to end.
  function renderDataButtons() {
    const live = Boolean(state.snap?.broadcasting);
    for (const id of DATA_BUTTONS) $(id).disabled = dataBusy || (live && !["backUpSettings", "deleteBackUp"].includes(id));
    text("dataHint", live ? t("Stop broadcasting to restore or delete") : "");
  }
  // `work` answers true when Mora is about to restart or close, which keeps everything locked.
  async function withData(status, work) {
    if (dataBusy) return;
    dataBusy = true;
    renderDataButtons();
    text(status, "");
    let leaving = false;
    try { leaving = await work(); }
    catch (error) { text(status, errorText(error)); }
    dataBusy = Boolean(leaving);
    renderDataButtons();
  }
  // "Ctrl+Alt+D" as three key caps; the plus signs stay for screen readers.
  const keyCaps = (label) => label.split(/\+(?=.)/).flatMap((key, index) => [...(index ? [node("span", "sr", "+")] : []), node("kbd", "", key)]);
  // General lists the shortcuts that have a key; pressing one opens where it is changed.
  function renderShortcutRows() {
    const set = Object.keys(shortcutIds).filter((action) => shortcuts[action]);
    if (!changedSince("shortcutRows", set.map((action) => shortcuts[action]).concat(set))) return;
    $("shortcutRows").replaceChildren(...(set.length ? set.map((action) => {
      const key = button("", "keyfield", () => $("openShortcuts").click()), name = t(shortcutNames[action]);
      key.setAttribute("aria-haspopup", "dialog");
      key.append(...keyCaps(shortcutLabel(shortcuts[action])));
      key.setAttribute("aria-label", t("{label}: {value}", { label: name, value: key.textContent }));
      return settingLine(name, key);
    }) : [settingLine(t("None set"), node("span"))]));
  }
  function renderSettings() {
    locale.restartState(state.snap?.restart_blocker || (state.snap?.broadcasting ? "Restart after the broadcast ends." :
      state.update?.phase === "installing" ? "Restart after the update finishes." : ""));
    if (state.view !== "settings") return;
    if (state.alerts) {
      for (const id of ["alertEnabled", "alertEnabledHere"]) $(id).setAttribute("aria-checked", String(state.alerts.enabled));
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
      $("startMinimisedRow").hidden = !prefs.startWithWindows;
      $("closeToTrayHint").hidden = !prefs.closeToTray;
    }
    $("shortcutSound").setAttribute("aria-checked", String(state.shortcutSound));
    renderDataButtons();
    $("longestDelay").value = String(state.max);
    $("longestDelay").disabled = Boolean(state.snap?.broadcasting) || state.update.blocking;
    text(
      "longestHint",
      state.snap?.broadcasting
        ? t("Locked on air")
        : "",
    );
    for (const action of Object.keys(shortcutIds)) {
      const el = $(shortcutIds[action]);
      const label = recording === action ? t("Press keys · Esc cancels") : shortcutLabel(shortcuts[action]);
      if (el.textContent !== label) el.replaceChildren(...(recording === action || !shortcuts[action] ? [label] : keyCaps(label)));
      el.classList.toggle("recording", recording === action);
      // An unset shortcut is an empty key cap ("Set key"); only a set key offers ×.
      el.classList.toggle("empty", recording !== action && !shortcuts[action]);
      document.querySelector(`[data-clear-shortcut="${action}"]`).hidden = !shortcuts[action];
    }
    renderShortcutRows();
    renderKeyboard();
    const phase = state.update.phase;
    const messages = {
      idle: "Checking for updates…",
      disabled: "Updates are off in development builds",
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
        ? t("Version {version} is ready to install", { version })
        : t("Ready to install"));
    } else if (phase === "deferred" && version) {
      text("updateState", t("Version {version} installs after you stop broadcasting", { version }));
    } else text("updateState", t(messages[phase] || "Checking for updates…"));
    $("updateState").dataset.state = phase === "uptodate" ? "connected" : ["deferred", "offline", "error"].includes(phase) ? "waiting" : "off";
    // Install shows only while it can run: never during a broadcast.
    $("installUpdate").hidden = !["deferred", "error"].includes(phase) || Boolean(state.snap?.broadcasting);
    $("installUpdate").disabled =
      Boolean(state.snap?.broadcasting) ||
      state.update.blocking ||
      !["deferred", "error"].includes(phase);
  }
  // Installing an update and a slow close take the window over: the navigation and broadcast
  // controls wait, and the window stays movable and minimisable.
  function takeOver(title, detail) {
    const blocked = Boolean(title), was = !$("updateModal").hidden;
    $("updateModal").hidden = !blocked;
    $("main").inert = blocked;
    $("navigation").inert = blocked;
    document.querySelector("#topBar .status").inert = blocked;
    if (blocked) {
      // An open pop-up sits above this screen and would stay usable.
      for (const dialog of document.querySelectorAll("dialog[open]")) dialog.close();
      text("umTitle", title);
      text("umSub", detail);
      if (!was) {
        restoreFocus = document.activeElement;
        $("updateModal").focus();
      }
    } else if (was) restoreFocus?.focus();
  }
  function applyUpdate(update) {
    if (JSON.stringify(update) === JSON.stringify(state.update)) return;
    state.update = update || { phase: "idle", blocking: false };
    // Only an install blocks (main.rs phase_blocks); a download runs in the background.
    if (state.update.blocking) takeOver(t("Updating Mora"), t("Installing and restarting…"));
    else takeOver();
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
    if (!obsSceneDialog.open) $("obsScenePort").value = String(settings.port || 4455);
  }
  // The OBS connection has its own pop-up; closing it goes back to the steps it came from.
  const obsSceneDialog = $("obsSceneDialog");
  function openObsEditor(focus) {
    $("obsScenePort").value = String(state.obs?.settings?.port || 4455);
    text("obsSceneError", "");
    verticalDialog.close();
    obsSceneDialog.showModal();
    focusField($(focus));
  }
  obsSceneDialog.addEventListener("close", () => {
    $("obsScenePassword").value = "";
    reopen(verticalDialog, $("obsSceneEdit"));
  });
  $("obsSceneEdit").addEventListener("click", () => openObsEditor("obsScenePort"));
  $("obsSceneStop").addEventListener("click", async () => {
    try {
      await invoke("obs_scene_stop");
      state.obs = await invoke("obs_scene_status");
      obsSceneDialog.close();
      renderObsConnection();
    } catch (error) { text("obsSceneError", errorText(error)); }
  });
  $("obsSceneCancel").addEventListener("click", () => dismiss(obsSceneDialog));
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
      obsSceneDialog.close();
      renderObsConnection();
      void refreshAitum();
    } catch (error) { text("obsSceneError", errorText(error)); }
  });
  // A link to another page closes the pop-up it sits in.
  document
    .querySelectorAll("[data-goto]")
    .forEach((el) => el.addEventListener("click", () => { el.closest("dialog")?.close(); show(el.dataset.goto); }));
  $("openSend").addEventListener("click", () => {
    sendDialog.showModal();
    void checkObsAuto();
  });
  $("obsAutoRun").addEventListener("click", setUpObs);
  $("openVertical").addEventListener("click", openVertical);
  // Step 2 opens Outputs, and its Add pop-up when there are none yet.
  $("setupChat").addEventListener("click", () => {
    const none = !state.providers?.some(configured);
    selectChat("chatTabMessages");
    show("chat");
    if (none && !$("addChat").disabled) $("addChat").click();
  });
  $("setupOutputs").addEventListener("click", () => {
    const none = !(state.snap?.destinations || []).some((d) => d.enabled);
    show("outputs");
    if (none && !$("addOutput").disabled) $("addOutput").click();
  });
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
  $("windowMin").append(icon("minus"));
  $("windowClose").append(icon("x"));
  $("windowMin").addEventListener("click", () => native?.minimize());
  $("windowClose").addEventListener("click", () => native?.close());
  const closeDialog = $("closeDialog");
  let closeFocus = null;
  let closing = false;
  function showCloseDialog(detail) {
    if (closing) return;
    // Asking again replaces an earlier "Close when finished", so Cancel keeps Mora open.
    state.closeAfterDrain = false;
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
  // Ending a TikTok stream can hold the close for several seconds.
  TA?.event?.listen?.("mora://closing", () => takeOver(t("Closing Mora"), t("Ending your TikTok stream…")));
  closeDialog.addEventListener("close", () => {
    closeFocus?.focus();
    void invoke("close_prompt_state", { open: false }).catch(() => {});
  });
  holdOpen(closeDialog, () => closing);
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
    closeDialog.close();
    toast(t("Mora closes when viewers have seen the rest."));
    // Read afresh: what the panel holds can be from before OBS stopped.
    void refresh(true);
  });
  function followCloseAfterDrain() {
    if (!state.closeAfterDrain || !state.snap) return;
    if (!state.snap.broadcasting) {
      state.closeAfterDrain = false;
      void closeMora();
    } else if (inputRows().some((input) => input.connected)) {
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
        await refresh(true);
      } catch (e) {
        toast(errorText(e));
      }
      return;
    }
    text("stopError", "");
    stopFocus = document.activeElement;
    stopDialog.showModal();
    renderStop();
    $("keepStream").focus();
  });
  // The question follows the stream while it is open, and goes once there is nothing to stop.
  function renderStop() {
    if (!stopDialog.open || stopping) return;
    const s = state.snap || {};
    if (!s.broadcasting || ending()) { stopDialog.close(); return; }
    const tail = s.output_started ? Math.round((s.delay_ms || 0) / 1000) : 0;
    text(
      "stopDetail",
      t(tail > 0
        ? "Viewers still see the last {tail} s, then every output ends. Stop streaming in {encoder} too."
        : "Every output ends now. Stop streaming in {encoder} too.", { tail, encoder: state.encoder === "slobs" ? "Streamlabs" : "OBS" }),
    );
  }
  stopDialog.addEventListener("close", () => stopFocus?.focus());
  holdOpen(stopDialog, () => stopping);
  $("confirmStop").addEventListener("click", async () => {
    if (stopping) return;
    stopping = true;
    const buttons = ["keepStream", "confirmStop"].map($), focusBack = keepFocus();
    for (const button of buttons) button.disabled = true;
    try {
      await invoke("stop_relay");
      state.stopped = true;
      state.undo = null;
      state.change = null;
      stopDialog.close();
      await refresh(true);
    } catch (e) {
      text("stopError", errorText(e));
    } finally {
      stopping = false;
      for (const button of buttons) button.disabled = false;
      focusBack();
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
      for (const dock of Object.values(docks)) dockSay(dock.result, "");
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
  // Closing the pop-up hides the key again, so the next opening never shows it on stream.
  $("sendDialog").addEventListener("close", () => { publishShown = false; renderLive(); });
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
      if (outputService !== el.dataset.service) {
        markOutputChanged();
        // A message about one platform's form does not carry over to another's.
        text("outputError", "");
        // Nor does a key or server: it would be sent to the wrong platform.
        $("outputKey").value = "";
        $("outputServer").value = "";
      }
      outputService = el.dataset.service;
      outputPicking = false;
      tiktokManual = !managedAvailable();
      $("outputOrientation").value = outputService === "tiktok" && verticalReady() ? "vertical" : "landscape";
      outputFields();
      renderOutputs();
      if (managedEditor()) { void refreshTikTok(); focusField($("tiktokTitle")); }
      else focusField(!$("serverField").hidden ? $("outputServer") : $("outputKey"));
    }),
  );
  $("outputBack").append(icon("chevron-left"));
  $("outputBack").addEventListener("click", () => {
    if (outputBusy) return;
    outputPicking = true;
    text("outputError", "");
    outputFields();
    renderOutputs();
    focusField($("outputServices").querySelector(`[data-service="${outputService}"]`));
  });
  $("outputOrientation").addEventListener("change", renderVerticalHint);
  $("verticalHintSetup").addEventListener("click", () => { if (outputBusy) return; closeOutput(); openVertical(); });
  for (const [id, manual] of [["tiktokAutomatic", false], ["tiktokManual", true]])
    $(id).addEventListener("click", () => {
      if (outputBusy) return;
      if (tiktokManual !== manual) { markOutputChanged(); text("outputError", ""); }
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
  holdOpen(outputDialog, () => outputBusy);
  outputDialog.addEventListener("cancel", (event) => {
    event.preventDefault();
    if (!outputBusy) closeOutput();
  });
  // Each service is a card with its platform tile.
  for (const card of document.querySelectorAll("[data-service]")) card.prepend(tile(card.dataset.service));
  $("outputEditor").addEventListener("submit", submitOutput);
  $("removeOutput").addEventListener("click", () => {
    const id = outputEditing, d = (state.snap?.destinations || []).find((d) => d.id === id);
    if (outputBusy) return;
    askRemove(d?.name || $("outputName").value, d?.tiktok ? t("Its settings are deleted from this PC.") : t("Its settings and stream key are deleted from this PC."), () => removeOutput(id));
  });
  makeChatRows();
  $("chatEditor").addEventListener("submit", submitChat);
  $("cancelChat").addEventListener("click", closeChat);
  holdOpen(chatDialog, () => chatBusy);
  chatDialog.addEventListener("cancel", (event) => {
    event.preventDefault();
    if (!chatBusy) closeChat();
  });
  $("removeChat").addEventListener("click", () => {
    const source = chatEditing;
    if (chatBusy || !source) return;
    askRemove(t("{provider} chat", { provider: labels[source] }), t(chatCredentials[source] ? "Its channel and API key are deleted from this PC." : "Its channel is deleted from this PC."), () => removeChat(source));
  });
  $("chatServices").append(...chatSources.map((source) => {
    const choice = button("", "item go-row", () => openChat(source, $("addChat"), true));
    choice.dataset.source = source;
    choice.append(tile(source), node("span", "row-title grow", labels[source]));
    return choice;
  }));
  $("chatBack").append(icon("chevron-left"));
  $("chatBack").addEventListener("click", pickChat);
  $("addChat").addEventListener("click", pickChat);
  $("tiktokCheckAccess").addEventListener("click", () => tiktokAction("tiktok_check_access"));
  for (const link of document.querySelectorAll("[data-live-center]")) {
    link.addEventListener("click", () => {
      void invoke("tiktok_access_help", { kind: "live_center" }).catch(error => toast(errorText(error)));
    });
  }
  for (const [id, kind] of [["tiktokApplyAccess", "apply"], ["tiktokAccessGuide", "guide"]]) $(id).addEventListener("click", () => {
    void invoke("tiktok_access_help", { kind }).catch(error => { tiktokActionError = errorText(error); renderTikTok(); });
  });
  $("overlayToggle").addEventListener("click", setOverlay);
  $("hideMarksToggle").addEventListener("click", () => saveChatSettings((next) => { next.hide_marks_on_stream = !next.hide_marks_on_stream; }));
  for (const note of [$("streamMixedWarn"), $("hideMarksWarn")]) note.prepend(icon("triangle-alert"));
  $("copyDelayOverlay").addEventListener("click", () =>
    copy(state.snap?.overlay_url)
      .then(() => text("overlayError", ""))
      .catch(() => text("overlayError", t("Could not copy the link. Try again."))),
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
      text("overlayError", "");
    } catch (error) {
      text("overlayError", errorText(error));
    }
  });
  $("copyTikTokChatOverlay").addEventListener("click", async () => {
    try {
      await copy(await invoke("audience_overlay", { enabled: true, scope: "tiktok" }));
      text("overlayError", "");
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
      found = await Promise.all(Object.keys(docks).map(kind => invoke("audience_dock_in_obs", { viewers: kind === "viewers" })));
    } catch {
      return;
    }
    if (dockBusy) return;
    Object.values(docks).forEach((dock, i) => {
      state[dock.added] = found[i] === "current";
    });
    renderOverlays();
  }
  async function addDock(kind) {
    const dock = docks[kind];
    if (dockBusy || !state.dock) return;
    dockBusy = true;
    renderOverlays();
    try {
      const result = await invoke("audience_dock_add_obs", { viewers: kind === "viewers" });
      if (result === "obs_open") {
        dockSay(dock.result, t("OBS is open. Close OBS, then select Add to OBS again. OBS keeps your scenes; Mora only adds the dock."));
      } else {
        state[dock.added] = true;
        // OBS shows a new dock at its right edge when it has a saved layout, hidden on a fresh one;
        // choosing an already ticked Docks entry would hide it, so say "tick" only if it is missing.
        dockSay(dock.result, result === "already" ? dock.already() : dock.done());
      }
    } catch (error) {
      dockSay(dock.result, t("{error} Add it yourself.", { error: errorText(error) }));
      openDockManual(kind, $(dock.add));
    } finally {
      dockBusy = false;
      renderOverlays();
    }
  }
  async function copyDock(link, result) {
    try {
      await copy(link);
      toast(t("Copied dock link"));
    } catch {
      dockSay(result, t("Could not copy the dock link. Try again."));
    }
  }
  for (const [kind, dock] of Object.entries(docks)) {
    $(dock.add).addEventListener("click", () => state.encoder === "slobs" ? copyDock(dock.link(), dock.result) : addDock(kind));
    // One pop-up at a time: the dock's own closes first.
    $(dock.manual).addEventListener("click", () => { $(dock.dialog).close(); openDockManual(kind, $(dock.edit)); });
  }
  $("copyDockManual").addEventListener("click", () => copyDock(docks[manualDock].link(), docks[manualDock].result));
  $("dockManualDialog").addEventListener("close", () => {
    // Not left to the browser: Add to OBS is disabled while it works, which drops its focus.
    manualOpener?.focus();
  });
  for (const button of document.querySelectorAll("[data-viewers-show]"))
    button.addEventListener("click", async () => {
      try {
        await invoke("audience_viewers_show", { show: button.dataset.viewersShow });
        state.viewersShow = button.dataset.viewersShow;
        renderOverlays();
      } catch (error) {
        dockSay("viewersDockResult", errorText(error));
      }
    });
  $("dockLook").addEventListener("change", async () => {
    const look = $("dockLook").value;
    try {
      await invoke("audience_dock_look", { look });
      state.dockLook = look;
    } catch (error) {
      dockSay("dockResult", errorText(error));
    }
    renderOverlays();
  });
  const dockLinkDialog = $("dockLinkDialog");
  function askNewLink() {
    // One pop-up at a time: the link's own closes first, with focus back on its card for this one to return to.
    if ($("dockManualDialog").open) { $("dockManualDialog").close(); manualOpener?.focus(); }
    text("dockLinkError", "");
    dockLinkDialog.showModal();
    $("keepDockLink").focus();
  }
  $("newDockLink").addEventListener("click", askNewLink);
  $("keepDockLink").addEventListener("click", () => dismiss(dockLinkDialog));
  holdOpen(dockLinkDialog, () => dockBusy);
  // Closing returns focus to the row the link was opened from (the dialog's own focus return); a new link then moves
  // focus on to Add to OBS. A close event can arrive after the next open, so none is used here.
  $("confirmDockLink").addEventListener("click", async () => {
    if (dockBusy) return;
    dockBusy = true;
    $("confirmDockLink").disabled = true;
    text("dockLinkError", "");
    try {
      state.dock = await invoke("audience_dock_new_link", { confirmed: true });
      state.dockAdded = false;
      state.viewersDockAdded = false;
      dockBusy = false; // The pop-up stays open while this is set.
      dockLinkDialog.close();
      if (state.encoder === "slobs") dockSay("dockResult", t("New link made"));
      else dockSay("dockResult", t("New link made. Close OBS, then select Add to OBS for each dock."));
      renderOverlays();
      $("addObsDock").focus();
    } catch (error) {
      text("dockLinkError", errorText(error));
      $("confirmDockLink").disabled = false;
      $("confirmDockLink").focus();
    } finally {
      dockBusy = false;
      $("confirmDockLink").disabled = false;
      renderOverlays();
    }
  });
  // The address, its QR code and whether a desktop wallet handles solana: links come from the
  // backend, which keeps the one address constant. Rechecked when Donate opens, so a wallet
  // installed while Mora runs shows Open wallet.
  let donation = null;
  function refreshDonation() {
    return invoke("donation_info").then((info) => {
      donation = info;
      text("donationAddress", info.address);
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
  $("showDonationQr").addEventListener("click", () => {
    if (donation && !$("donateDialog").open) $("donateDialog").showModal();
    void refreshDonation();
  });
  $("openDonationWallet").addEventListener("click", () =>
    invoke("open_donation_wallet").catch((e) => toast(errorText(e))));
  // The pop-ups of Settings say what a report, a restore or a deletion does first.
  function openFrom(trigger, dialog, error) {
    trigger.addEventListener("click", () => {
      text(error, "");
      if (!dialog.open) dialog.showModal();
      renderSettings();
    });
    dialog.addEventListener("close", () => trigger.focus());
  }
  holdOpen($("restoreDialog"), () => dataBusy);
  holdOpen($("deleteDataDialog"), () => dataBusy);
  openFrom($("openShortcuts"), $("shortcutsDialog"), "shortcutError");
  openFrom($("openAlerts"), $("alertsDialog"), "alertError");
  $("shortcutsDialog").addEventListener("close", stopRecording);
  openFrom($("openReport"), $("reportDialog"), "reportError");
  openFrom($("openData"), $("dataDialog"), "dataError");
  // Restoring and deleting ask in the place of Your data, and go back to it.
  for (const [id, dialog, error] of [["openRestore", $("restoreDialog"), "restoreError"], ["openDeleteData", $("deleteDataDialog"), "deleteDataError"]]) {
    $(id).addEventListener("click", () => { text(error, ""); $("dataDialog").close(); dialog.showModal(); renderSettings(); });
    dialog.addEventListener("close", () => { if (state.view === "settings") reopen($("dataDialog"), $(id)); });
  }
  $("openObsSettings").addEventListener("click", () => $("obsSettingsDialog").showModal());
  $("obsSettingsDialog").addEventListener("close", () => $("openObsSettings").focus());
  $("lastStreamDialog").addEventListener("close", () => $("openLastStream")?.focus());
  async function copyReport() {
    text("reportError", "");
    try {
      await copy(await invoke("support_diagnostics"));
      return true;
    } catch {
      text("reportError", t("Could not copy diagnostics. Try again."));
      return false;
    }
  }
  $("copySupportReport").addEventListener("click", copyReport);
  $("copyAndReport").addEventListener("click", async () => {
    if (!await copyReport()) return;
    try { await invoke("open_issue_page"); }
    catch (error) { text("reportError", errorText(error)); }
  });
  for (const [id, status] of [["backUpSettings", "dataError"], ["deleteBackUp", "deleteDataError"]]) $(id).addEventListener("click", () => withData(status, async () => {
    const appearance = Object.fromEntries(APPEARANCE_KEYS.map((key) => [key, store(key)]).filter(([, value]) => value));
    const name = await invoke("back_up_settings", { appearance });
    toast(t("Saved to Downloads as {name}", { name }));
  }));
  $("chooseBackup").addEventListener("click", () => $("restoreFile").click());
  $("restoreFile").addEventListener("change", () => {
    const file = $("restoreFile").files[0];
    if (!file) return;
    void withData("restoreError", async () => {
      text("restoreState", t("Restoring…"));
      try {
        const appearance = await invoke("restore_settings", { text: await file.text() });
        // The theme lives here, not in Mora's own files, and belongs with what was just restored.
        for (const key of APPEARANCE_KEYS) {
          if (appearance[key]) localStorage.setItem(key, appearance[key]);
          else localStorage.removeItem(key);
        }
        try { await invoke("restart_app"); }
        catch (error) {
          throw t("Your settings are restored. Close and reopen Mora to use them. {reason}", { reason: errorText(error) });
        }
        return true;
      } catch (error) {
        text("restoreState", "");
        throw error;
      }
    });
    $("restoreFile").value = "";
  });
  $("confirmDeleteData").addEventListener("click", () => withData("deleteDataError", async () => {
    await invoke("delete_all_data", { confirmed: true });
    localStorage.clear();
    return true;
  }));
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
  // The shared half of choosing a tab: its panel, focus, the moving underline and the entrance.
  function chooseTab(id, focus) {
    const chosen = $(id), list = chosen.closest("[role=tablist]");
    const changed = chosen.getAttribute("aria-selected") !== "true";
    for (const tab of list.querySelectorAll("[role=tab]")) {
      const selected = tab === chosen;
      tab.setAttribute("aria-selected", String(selected));
      tab.tabIndex = selected ? 0 : -1;
      $(tab.getAttribute("aria-controls")).hidden = !selected;
    }
    if (focus) chosen.focus();
    moveIndicator(chosen.parentElement, chosen);
    const panel = $(chosen.getAttribute("aria-controls"));
    if (changed) reveal(panel, 0);
    return { changed, panel };
  }
  bindTabs([$("tabNow"),$("tabLastStream"),$("tabHistory")],selectHealth);
  bindTabs([$("settingsTabGeneral"), $("settingsTabAppearance"), $("settingsTabAbout")], chooseTab);
  $("summaryUpdate").addEventListener("click", () => chooseTab("settingsTabAbout"));
  $("dismissSummary").addEventListener("click", () => void dismissLastStream());
  $("copySummary").addEventListener("click", copyLastStream);
  function selectChat(id, focus = false) {
    const { panel } = chooseTab(id, focus);
    store("mora.chatTab", id);
    for (const view of previews) view.setActive(state.view === "chat" && id === "chatTabFilters");
    if (id !== "chatTabMessages") panel.append($("chatPanelErrors"));
    renderAddChat();
    renderChatSettings();
    renderTwitchStrip();
    if (state.view === "chat" && id === "chatTabDock") void checkDockInObs();
    if (state.view === "chat" && id === "chatTabFilters")
      void invoke("twitch_identity_status").then(view => { twitchIdentity = view; renderTwitchStrip(); }).catch(() => {});
  }
  const chatTabs = [...document.querySelectorAll("#chatTabs [role=tab]")];
  bindTabs(chatTabs, selectChat);
  const savedChatTab = store("mora.chatTab");
  const chatTab = savedChatTab === "chatTabSettings" ? "chatTabFilters" : savedChatTab;
  selectChat(chatTabs.some(tab => tab.id === chatTab) ? chatTab : "chatTabMessages");
  $("healthReset").addEventListener("click", () => {
    const target = applied();
    if (target > 0) void applyDelay(target).then((applied) => { if (applied) toast(t("Delay set again")); });
  });
  $("historyShowAll").addEventListener("click",()=>{historyExpanded=true;renderHistory();$("healthEvents").focus();});
  $("longestDelay").addEventListener("change", async () => {
      const previous = state.max;
      try {
        if (state.snap?.broadcasting) return;
        const n = Number($("longestDelay").value);
        const wasClamped = state.preview > n;
        const wanted = Math.min(state.preview, n);
        if (state.snap?.running) {
          await invoke("start_saved", { maxDelay: n, delay: wanted });
          if (wanted > 0) await invoke("set_delay", { secs: wanted });
        }
        await invoke("set_longest_delay", { maxDelay: n });
        state.max = n;
        state.preview = wanted;
        text("settingsError", "");
        await refresh(true);
        if (wasClamped) toast(t("Delay reduced to {seconds} s to fit the new limit", { seconds: number(n) }));
      } catch (e) {
        state.max = previous;
        text("settingsError", errorText(e));
      }
      renderSettings();
      renderLive();
  });
  for (const action of Object.keys(shortcutIds)) {
    const key = $(shortcutIds[action]), row = key.closest(".item");
    key.addEventListener("click", () => {
      record(recording === action ? null : action);
      pointedShortcut = action;
      settingsProblem("");
      renderSettings();
    });
    for (const event of ["pointerenter", "focusin"]) row.addEventListener(event, () => { pointedShortcut = action; renderKeyboard(); });
  }
  // A problem is said in the pop-up it happened in, else at the top of Settings.
  function settingsProblem(message) {
    text($("shortcutsDialog").open ? "shortcutError" : $("alertsDialog").open ? "alertError" : $("dataDialog").open ? "dataError" : "settingsError", message);
  }
  // Switches save one after another: each starts from what the one before it saved, so quick
  // clicks on two switches never undo each other.
  let settingsWrites = Promise.resolve();
  const saveSwitch = (work) => settingsWrites = settingsWrites.then(async () => {
    try { await work(); settingsProblem(""); }
    catch (error) { settingsProblem(errorText(error)); }
    renderSettings();
  });
  const updateAlerts = (field) => saveSwitch(async () => {
    if (!state.alerts) return;
    const next = { ...state.alerts, [field]: !state.alerts[field] };
    await invoke("set_alert_settings", { settings: next });
    state.alerts = next;
  });
  for (const id of ["alertEnabled", "alertEnabledHere"]) $(id).addEventListener("click", () => updateAlerts("enabled"));
  $("shortcutSound").addEventListener("click", () => saveSwitch(async () => {
    const shortcutSound = !state.shortcutSound;
    await invoke("set_panel_preferences", { shortcutSound });
    state.shortcutSound = shortcutSound;
  }));
  const updateWindowPrefs = (field) => saveSwitch(async () => {
    if (state.windowPrefs)
      state.windowPrefs = await invoke("set_window_preferences", { [field]: !state.windowPrefs[field] });
  });
  for (const id of ["closeToTray", "startWithWindows", "startMinimised"])
    $(id).addEventListener("click", () => updateWindowPrefs(id));
  document.querySelectorAll("[data-alert]").forEach((button) => button.addEventListener("click", () => updateAlerts(button.dataset.alert)));
  $("testAlert").addEventListener("click", () => invoke("test_alert").then(() => toast(t("Test alert sent. If nothing appeared, allow Mora in Windows notification settings."))).catch((error) => settingsProblem(errorText(error))));
  async function applyShortcut(action, accel) {
    let warning = "";
    try {
      await invoke("set_shortcut", { action, accel });
    } catch (error) {
      // This specific response is sent only after the OS binding has already changed.
      if (error !== "This change applies to this session only. Mora could not save the settings.") {
        settingsProblem(errorText(error));
        return;
      }
      warning = errorText(error);
    }
    shortcuts[action] = accel;
    if (recording === action) record(null);
    renderSettings();
    settingsProblem(warning);
  }
  // The × hides once its shortcut is cleared, so focus moves to that shortcut's key.
  document.querySelectorAll("[data-clear-shortcut]").forEach(el =>
    el.addEventListener("click", async () => {
      await applyShortcut(el.dataset.clearShortcut, "");
      if (el.hidden) $(shortcutIds[el.dataset.clearShortcut]).focus();
    }));
  // A key cap records only while it is in view and nothing else is being used, so keys meant
  // for another page, pop-up or app never become the shortcut.
  // The shortcuts already set wait meanwhile: pressing one here must not change the delay on air.
  function record(action) {
    recording = action;
    void invoke("record_shortcut", { recording: Boolean(action) }).catch(() => {});
  }
  function stopRecording() {
    if (!recording) return;
    record(null);
    renderSettings();
  }
  window.addEventListener("blur", stopRecording);
  document.addEventListener("pointerdown", (event) => {
    if (recording && !$(shortcutIds[recording]).contains(event.target)) stopRecording();
  }, true);
  document.addEventListener(
    "keydown",
    async (e) => {
      if (!recording) return;
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") { stopRecording(); return; }
      if (["Control", "Shift", "Alt", "Meta"].includes(e.key)) return;
      const parts = [];
      if (e.ctrlKey) parts.push("Ctrl");
      if (e.altKey) parts.push("Alt");
      if (e.shiftKey) parts.push("Shift");
      if (e.metaKey) parts.push("Super");
      parts.push(e.code);
      if (parts.length > 3) {
        settingsProblem(t("Use up to three keys."));
        return;
      }
      // A bare key would fire while typing in chat or a game; the app enforces the same rule.
      if (!e.ctrlKey && !e.altKey && !e.metaKey && !/^F([1-9]|1\d|2[0-4])$/.test(e.code)) {
        settingsProblem(t("Add Ctrl, Alt or Win, or use F1–F24."));
        return;
      }
      const action = recording;
      const accel = parts.join("+");
      const owner = Object.keys(shortcuts).find((key) => key !== action && shortcuts[key] === accel);
      if (owner) { settingsProblem(t("{shortcut} is already used for {action}.", { shortcut: shortcutLabel(accel), action: t(shortcutNames[owner]) })); return; }
      await applyShortcut(action, accel);
    },
    true,
  );
  $("installUpdate").addEventListener("click", async () => {
    try {
      await invoke("install_update");
      applyUpdate(await invoke("get_update_status"));
      text("settingsError", "");
    } catch (e) {
      text("settingsError", errorText(e));
    }
  });
  document.addEventListener("visibilitychange", () => {
    for (const view of previews) view.setActive(state.view === "chat" && !$("chatFiltersPanel").hidden);
    renderMessages();
    clearInterval(mainTimer);
    // "Close when finished" waits for the delayed end even while the window is hidden.
    if (!document.hidden || state.closeAfterDrain) mainTimer = setInterval(() => void refresh(), 1000);
    if (!document.hidden) {
      void syncUpdate();
      void refresh();
      if (state.view === "chat") void pollChat(true);
    }
    scheduleChat();
  });
  TA?.event?.listen?.("mora://update", (e) => applyUpdate(e.payload));
  TA?.event?.listen?.("mora://last-stream", () => void refreshLastStream(true));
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
        .catch(error => dockSay("dockResult", errorText(error))),
    ]);
    await refresh();
    // Until OBS has streamed through Mora once, open on the setup steps.
    if (state.snap && !state.seen && state.view === "live") show("setup", false);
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
    // The window may have been hidden and shown while Mora started, which sets its own timer.
    clearInterval(mainTimer);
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
      setPreviewMotion: (motion) => previews.forEach((view) => view.setMotion(motion)),
      useRows: (rows) => { testRows = rows; delete renderedKeys.filterSample; previews.forEach((view) => view.rebuild()); renderMessages(); },
    };
  void init();
})();
