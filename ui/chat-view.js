"use strict";
(function () {
  const {MARKS, PLATFORM, nameColour, badgeNode, gifNode, emoteNode, bodyNodes, eventLabel, svg} = window.MoraChatPresentation;
  window.MoraChatView = class {
    // `motion: false` renders without entry/exit/glide animation (the control panel's
    // preview); the on-stream overlay keeps motion for viewers.
    constructor(container, options = {}) {
      this.locale = options.locale || window.MoraLocale.messages(document.documentElement.lang);
      this.t = this.locale.t;
      this.container = container;
      this.motion = options.motion !== false;
      // Rows kept in the stack: seven on stream; the panel's example keeps one above its eight lines.
      this.keep = options.keep || 7;
      this.rows = new Map();
      this.active = true;
      this.mode = "platform";
      this.look = container.dataset.look === "light" ? "light" : "dark";
      container.dataset.look = this.look;
      this.last = [];
      this.emoteLoader = null;
      this.emoteProviders = {};
      this.reduced = matchMedia("(prefers-reduced-motion: reduce)");
      this.reduced.addEventListener("change", () => this.stopMotion());
    }

    setEmoteLoader(loader) { this.emoteLoader = loader; }
    setEmoteProviders(providers) {
      providers ||= {};
      if (JSON.stringify(providers) === JSON.stringify(this.emoteProviders)) return;
      this.emoteProviders = providers; this.rebuild();
    }

    emoteNode(part) {
      return emoteNode(part, {locale: this.locale, providers: this.emoteProviders, loadImage: this.emoteLoader});
    }

    // On stream, platform logos can be omitted (TikTok limits pointing viewers elsewhere).
    setHideMarks(hide) {
      this.container.classList.toggle("no-marks", Boolean(hide));
    }

    setLook(look) {
      if (look !== "light" && look !== "dark") return;
      if (look === this.look) return;
      this.look = look;
      this.container.dataset.look = look;
      this.rebuild();
    }

    setMode(mode) {
      if (mode !== "platform" && mode !== "original") return;
      if (mode === this.mode) return;
      this.mode = mode;
      this.rebuild();
    }

    rebuild() {
      // Rebuild the visible rows in place, without entry motion.
      for (const [, row] of this.rows) row.remove();
      this.rows.clear();
      const was = this.active;
      this.active = false;
      this.update(this.last);
      this.active = was;
    }

    setMotion(motion) {
      this.motion = Boolean(motion);
      if (!this.motion) this.stopMotion();
    }

    setActive(active) {
      this.active = active && !document.hidden;
      if (!this.active) this.stopMotion();
    }

    stopMotion() {
      for (const [id, row] of this.rows) {
        row.getAnimations().forEach((animation) => animation.cancel());
        if (row.dataset.removing) {
          row.remove();
          this.rows.delete(id);
        }
      }
    }

    build(message) {
      const row = document.createElement("div");
      row.className = "chat-pill";
      row.dataset.seq = String(message.seq);
      row.dataset.source = message.source;
      row.dataset.style = this.mode;
      if (message.event) row.classList.add("event");
      if (message.action) row.classList.add("action");
      const author = document.createElement("b");
      author.textContent = message.author;
      const content = document.createElement("span");
      content.className = "chat-body";
      if (message.reply) {
        const reply = document.createElement("span");
        reply.className = "chat-reply";
        reply.textContent = this.t("Reply to {author}: {excerpt}", message.reply);
        content.append(reply);
      }
      if (message.event) {
        const event = document.createElement("span");
        event.className = "chat-event";
        event.textContent = eventLabel(message.event, this.locale);
        row.append(event);
      }
      if (message.first_message) {
        const first = document.createElement("span");
        first.className = "chat-first";
        first.textContent = this.t("First message");
        content.append(first);
      }
      content.append(...bodyNodes(message, part => this.emoteNode(part), part => gifNode(part, this.emoteLoader)));
      if (this.mode === "original") {
        const mark = svg(MARKS[message.source] || "", "chat-mark");
        const who = document.createElement("span");
        who.className = "chat-who";
        const label = document.createElement("span");
        label.className = "chat-sr";
        label.textContent =
          this.t("On {platform}:", { platform: PLATFORM[message.source] || message.source }) + " ";
        who.append(mark, label);
        for (const b of message.badges || []) {
          const node = badgeNode(message.source, b, this.emoteLoader, this.locale);
          if (node) who.append(node);
        }
        author.style.color = nameColour(message, this.look === "light");
        who.append(author);
        row.append(who, content);
      } else {
        const dot = document.createElement("i");
        dot.setAttribute("aria-hidden", "true");
        row.append(dot, author, content);
      }
      return row;
    }

    // Distance from the stack's bottom edge. The stack is bottom-anchored, so this is
    // the layout position that stays meaningful while the stack grows or shrinks.
    fromBottom(row) {
      return this.container.offsetHeight - row.offsetTop;
    }

    update(messages) {
      this.last = messages;
      const latest = messages.slice(-this.keep);
      const keep = new Set(latest.map((message) => String(message.seq)));
      const animate = this.motion && this.active && !document.hidden && !this.reduced.matches;
      // FLIP: record layout positions before any change so surviving rows can glide
      // instead of jumping. Positions are layout-only (transforms excluded), which lets
      // each glide be added on top of any still running, so bursts never snap.
      const before = new Map();
      if (animate)
        for (const [id, row] of this.rows)
          if (!row.dataset.removing && keep.has(id))
            before.set(id, this.fromBottom(row));
      const leaving = [];
      for (const [id, row] of this.rows) {
        if (keep.has(id)) {
          if (row.dataset.removing) {
            delete row.dataset.removing;
            row.removeAttribute("aria-hidden");
            row.getAnimations().forEach((animation) => animation.cancel());
            row.style.removeProperty("position");
            row.style.removeProperty("bottom");
            row.style.removeProperty("left");
            row.style.removeProperty("width");
            row.style.removeProperty("box-sizing");
          }
          continue;
        }
        if (row.dataset.removing) continue;
        row.dataset.removing = "true";
        row.setAttribute("aria-hidden", "true");
        const remove = () => {
          if (!row.dataset.removing) return;
          if (this.rows.get(id) === row) this.rows.delete(id);
          row.remove();
        };
        if (!animate) {
          remove();
          continue;
        }
        // Lift the leaving row out of the flow exactly where it is, so it stops holding
        // space; it then drifts with the stack while it fades.
        const bottom = this.fromBottom(row) - row.offsetHeight,
          left = row.offsetLeft,
          // offsetWidth rounds down; losing that sub-pixel re-wraps the text and hops the row.
          width = row.offsetWidth + 1;
        leaving.push({ row, remove, bottom, left, width });
      }
      for (const { row, bottom, left, width } of leaving) {
        row.style.position = "absolute";
        row.style.bottom = bottom + "px";
        row.style.left = left + "px";
        row.style.width = width + "px";
        row.style.boxSizing = "border-box";
      }
      const added = [];
      for (const message of latest) {
        const id = String(message.seq);
        if (this.rows.has(id)) continue;
        const row = this.build(message);
        this.rows.set(id, row);
        const following = [...this.container.children].find(
          (entry) =>
            !entry.dataset.removing && Number(entry.dataset.seq) > message.seq,
        );
        this.container.insertBefore(row, following || null);
        added.push(row);
      }
      if (animate) {
        const glide = { duration: 480, easing: "cubic-bezier(.33,1,.68,1)" };
        let lift = 0;
        for (const [id, from] of before) {
          const row = this.rows.get(id),
            shift = this.fromBottom(row) - from;
          if (!shift) continue;
          lift = Math.max(lift, shift);
          row.animate(
            [
              { transform: `translateY(${shift}px)` },
              { transform: "translateY(0)" },
            ],
            { ...glide, composite: "add" },
          );
        }
        for (const row of added) {
          if (!lift) lift = row.offsetHeight + 5;
          row.style.transformOrigin = "left bottom";
          row.animate(
            [
              { opacity: 0, transform: "translateY(12px) scale(.96)" },
              { opacity: 1, transform: "translateY(0) scale(1)" },
            ],
            glide,
          );
        }
        for (const { row, remove } of leaving) {
          // Drift with the rows that just moved up; the row is gone once it has faded.
          row.animate(
            [
              { transform: "translateY(0)" },
              { transform: `translateY(${-lift}px)` },
            ],
            { ...glide, composite: "add", fill: "forwards" },
          );
          row
            .animate([{ opacity: 1 }, { opacity: 0 }], {
              duration: 260,
              easing: "ease-out",
              fill: "forwards",
            })
            .finished.then(remove, remove);
        }
      }
    }
  };
})();
