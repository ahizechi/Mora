"use strict";

// A row's label and value stay separate in both the panel and the clipboard summary.
window.MoraStreamSummary = function createStreamSummary({ t, count, language }) {
  const clock = new Intl.DateTimeFormat(language, { hour: "numeric", minute: "2-digit" });
  const day = new Intl.DateTimeFormat(language, { day: "numeric", month: "short", hour: "numeric", minute: "2-digit" });
  // A stream that didn't end today says its date, so an old one never reads as the latest.
  const ended = (ms) => {
    const at = new Date(ms);
    return (at.toDateString() === new Date().toDateString() ? clock : day).format(at);
  };
  const numbers = new Intl.NumberFormat(language);
  // In the order Rust counts them.
  const PLATFORMS = ["Twitch", "YouTube", "TikTok", "Kick"];
  const times = n => n === 1 ? t("once") : n === 2 ? t("twice") : t("{number} times", { number: numbers.format(n) });
  const counts = [
    ["messages", "{count} message", "{count} messages"], ["subs", "{count} sub", "{count} subs"],
    ["gifted", "{count} gifted sub", "{count} gifted subs"],
    ["raids", "{count} raid", "{count} raids"], ["bits", "{count} bit", "{count} bits"],
    ["super_chats", "{count} Super Chat", "{count} Super Chats"], ["super_stickers", "{count} Super Sticker", "{count} Super Stickers"],
    ["memberships", "{count} membership", "{count} memberships"], ["tiktok_gifts", "{count} TikTok gift", "{count} TikTok gifts"],
    ["coins", "{count} coin", "{count} coins"],
  ];
  const sentence = text => text.charAt(0).toLocaleUpperCase(language) + text.slice(1);
  function duration(ms, unit) {
    const minutes = unit === "minutes";
    const value = Math.round(Math.max(0, Number(ms) || 0) / (minutes ? 60000 : 1000));
    if (value < 60) return t(minutes ? "{value} min" : "{value} s", { value: numbers.format(value) });
    return t(minutes ? "{major} h {minor} min" : "{major} min {minor} s", {
      major: numbers.format(Math.floor(value / 60)), minor: numbers.format(value % 60),
    });
  }
  // `serviceOf` names the platform of an output that was given another name.
  return function format(summary, serviceOf = () => "") {
    const elapsed = duration(summary.duration_ms, "minutes");
    const when = t("{duration} · ended {time}", { duration: elapsed, time: ended(summary.ended_at_ms) });
    const title = t("Last stream · {when}", { when });
    const outputs = summary.outputs || [];
    const interruptions = item => {
      const parts = [];
      if (item.drops) parts.push(t("dropped {times}", { times: times(item.drops) }));
      if (item.off_air_ms) parts.push(t("{duration} off air", { duration: duration(item.off_air_ms, "seconds") }));
      if (item.catch_up_skips) parts.push(t("jumped ahead to catch up {times}", { times: times(item.catch_up_skips) }));
      if (item.queue_drops) parts.push(count(item.queue_drops, "{count} packet dropped (connection too slow)", "{count} packets dropped (connection too slow)"));
      return parts;
    };
    const issues = outputs.flatMap(item => {
      if (item.never_live) return [t("{name} never went live", { name: item.name })];
      const parts = interruptions(item);
      return parts.length ? [t("{name} {details}", { name: item.name, details: parts.join(" · ") })] : [];
    });
    const delay = [t("{seconds} s most of the time", { seconds: numbers.format(Math.round((summary.modal_delay_ms || 0) / 1000)) }),
      summary.delay_changes ? t("changed {times}", { times: times(summary.delay_changes) }) : t("no changes")];
    if (summary.forced_cuts) delay.push(t("shortened by Mora {times}", { times: times(summary.forced_cuts) }));
    if (summary.timing_resets) delay.push(t("Mora fell behind {times}", { times: times(summary.timing_resets) }));
    // A row's third item marks it as one the Problems figure counts, so the panel can show which.
    // Each output issue gets its own line, so the figure and the lines agree.
    const rows = [
      [t("Outputs"), issues.length ? issues.join("\n") : t(outputs.length ? "All outputs stayed live" : "No outputs counted"), issues.length > 0],
      [t("Delay"), delay.join(" · "), Boolean(summary.forced_cuts || summary.timing_resets)],
    ];
    // Read while each platform streamed live; one line per platform, like the output issues.
    const viewers = PLATFORMS.flatMap((platform, index) => {
      const v = summary.chat?.viewers?.[index];
      return v ? [t("{platform}: {average} on average, {highest} at most", {
        platform, average: numbers.format(v.average), highest: numbers.format(v.highest),
      })] : [];
    });
    if (viewers.length) rows.push([t("Viewers"), viewers.join("\n")]);
    const chats = [];
    for (const [index, name] of PLATFORMS.entries()) {
      if (!summary.chat?.connected?.[index]) {
        if (summary.chat?.configured?.[index]) {
          const items = [t("Did not connect")];
          if (name === "TikTok" && summary.chat.tiktok_last_issue) items.push(t(summary.chat.tiktok_last_issue));
          rows.push([t("{platform} chat", { platform: name }), items.join(" · "), true]);
          chats.push({ title: t("{platform} chat", { platform: name }), items: items.map(sentence) });
        }
        continue;
      }
      const values = summary.chat.counts?.[index] || {};
      // YouTube gifts memberships; Twitch and Kick gift subs.
      const items = counts.filter(([key]) => Number(values[key])).map(([key, one, many]) => key === "gifted" && name === "YouTube"
        ? count(Number(values[key]), "{count} gifted membership", "{count} gifted memberships") : count(Number(values[key]), one, many));
      if (!items.length) items.push(t("no messages or events"));
      chats.push({ title: t("{platform} chat", { platform: name }), items: items.map(sentence) });
      if (summary.chat.partial?.[index]) items.push(t("only counted while chat was connected"));
      rows.push([t("{platform} chat", { platform: name }), items.join(" · ")]);
    }
    if (!chats.length) {
      rows.push([t("Chat"), t("no chat connected")]);
      chats.push({ title: t("Chat"), items: [sentence(t("no chat connected"))] });
    }
    const brief = t("Last stream: {duration}, {status}.", {
      duration: elapsed, status: t(issues.length ? "with output interruptions" : "all outputs stayed live"),
    });
    // What the Last stream tab shows. Problems counts what the rows mark as one.
    const missing = PLATFORMS.filter((_, index) => summary.chat?.configured?.[index] && !summary.chat?.connected?.[index]);
    const troubles = [...issues, ...(summary.forced_cuts ? [t("shortened by Mora {times}", { times: times(summary.forced_cuts) })] : []),
      ...(summary.timing_resets ? [t("Mora fell behind {times}", { times: times(summary.timing_resets) })] : [])];
    const problems = troubles.length + missing.length;
    const seen = index => summary.chat?.viewers?.[index];
    const figures = index => seen(index) ? { average: numbers.format(seen(index).average), highest: numbers.format(seen(index).highest) } : {};
    const counted = new Set();
    // An output carries its platform's viewers; the second output on a platform would only repeat them.
    const lines = outputs.map(item => {
      const service = serviceOf(item.name) || item.name.trim().toLowerCase();
      const index = PLATFORMS.findIndex(name => name.toLowerCase() === service);
      const viewed = index >= 0 && !counted.has(index) ? figures(index) : {};
      if (index >= 0) counted.add(index);
      const parts = interruptions(item);
      return {
        name: item.name, service: index >= 0 ? service : "",
        note: item.never_live ? t("Never went live") : item.off_air_ms ? t("{duration} off air", { duration: duration(item.off_air_ms, "seconds") }) : parts.length ? sentence(parts[0]) : t("No drops"),
        problem: Boolean(item.never_live || parts.length),
        offAir: item.never_live ? [[0]] : item.off_air || [],
        ...viewed,
      };
    });
    // Viewers of a platform whose output has since been removed.
    for (const [index, name] of PLATFORMS.entries())
      if (seen(index) && !counted.has(index)) lines.push({ name, service: name.toLowerCase(), note: "", problem: false, offAir: [], ...figures(index) });
    const usual = Math.round((summary.modal_delay_ms || 0) / 1000);
    const usualText = usual ? t("{value} s", { value: numbers.format(usual) }) : t("No delay");
    return {
      title, when, rows, brief, problems, outputs: lines,
      length: elapsed,
      ended: t("Ended {time}", { time: ended(summary.ended_at_ms) }),
      problemText: problems ? count(problems, "{count} problem", "{count} problems") : t("No problems"),
      delay: summary.delay_changes
        ? t("Mostly {delay}", { delay: usualText.charAt(0).toLocaleLowerCase(language) + usualText.slice(1) }) + " · " + t("changed {times}", { times: times(summary.delay_changes) })
        : usualText,
      facts: [...(troubles.length ? [{ title: t("What happened"), problem: true, items: troubles.map(sentence) }] : []), ...chats],
      partial: PLATFORMS.some((_, index) => summary.chat?.connected?.[index] && summary.chat.partial?.[index]),
      timeline: timeline(summary),
    };
  };
  // Drops and delay changes along the stream. Summaries saved before Mora recorded their times have none.
  function timeline(summary) {
    const length = Number(summary.duration_ms), delays = summary.delays || [];
    if (!length || !delays.length) return null;
    const mark = (ms) => { const minutes = Math.floor(ms / 60000); return `${Math.floor(minutes / 60)}:${String(minutes % 60).padStart(2, "0")}`; };
    return {
      length,
      delays: delays.map(([at, delay], index) => ({
        ms: (delays[index + 1]?.[0] ?? length) - at,
        label: delay ? t("{value} s", { value: numbers.format(Math.round(delay / 1000)) }) : "",
      })),
      axis: [mark(0), mark(length)],
    };
  }
};
