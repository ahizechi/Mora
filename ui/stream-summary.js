"use strict";

// A row's label and value stay separate in both the panel and the clipboard summary.
window.MoraStreamSummary = function createStreamSummary({ t, count, language }) {
  const clock = new Intl.DateTimeFormat(language, { hour: "2-digit", minute: "2-digit" });
  const numbers = new Intl.NumberFormat(language);
  const times = n => n === 1 ? t("once") : n === 2 ? t("twice") : t("{number} times", { number: numbers.format(n) });
  const counts = [
    ["messages", "{count} message", "{count} messages"], ["subs", "{count} sub", "{count} subs"],
    ["gift_events", "{count} gift event", "{count} gift events"], ["gifted", "{count} gifted", "{count} gifted"],
    ["raids", "{count} raid", "{count} raids"], ["bits", "{count} bit", "{count} bits"],
    ["super_chats", "{count} Super Chat", "{count} Super Chats"], ["super_stickers", "{count} Super Sticker", "{count} Super Stickers"],
    ["memberships", "{count} membership", "{count} memberships"], ["tiktok_gifts", "{count} TikTok gift", "{count} TikTok gifts"],
    ["coins", "{count} coin", "{count} coins"],
  ];
  function duration(ms, unit) {
    const minutes = unit === "minutes";
    const value = Math.round(Math.max(0, Number(ms) || 0) / (minutes ? 60000 : 1000));
    if (value < 60) return t(minutes ? "{value} min" : "{value} s", { value: numbers.format(value) });
    return t(minutes ? "{major} h {minor} min" : "{major} min {minor} s", {
      major: numbers.format(Math.floor(value / 60)), minor: numbers.format(value % 60),
    });
  }
  return function format(summary) {
    const elapsed = duration(summary.duration_ms, "minutes");
    const when = t("{duration} · ended {time}", { duration: elapsed, time: clock.format(new Date(summary.ended_at_ms)) });
    const title = t("Last stream · {when}", { when });
    const outputs = summary.outputs || [];
    const issues = outputs.flatMap(item => {
      if (item.never_live) return [t("{name} never went live", { name: item.name })];
      const parts = [];
      if (item.drops) parts.push(t("dropped {times}", { times: times(item.drops) }));
      if (item.off_air_ms) parts.push(t("{duration} off air", { duration: duration(item.off_air_ms, "seconds") }));
      if (item.catch_up_skips) parts.push(t("skipped ahead {times}", { times: times(item.catch_up_skips) }));
      if (item.queue_drops) parts.push(count(item.queue_drops, "{count} packet dropped (connection too slow)", "{count} packets dropped (connection too slow)"));
      return parts.length ? [t("{name} {details}", { name: item.name, details: parts.join(" · ") })] : [];
    });
    const delay = [t("{seconds} s most of the time", { seconds: numbers.format(Math.round((summary.modal_delay_ms || 0) / 1000)) }),
      summary.delay_changes ? t("changed {times}", { times: times(summary.delay_changes) }) : t("no changes")];
    if (summary.forced_cuts) delay.push(t("shortened by Mora {times}", { times: times(summary.forced_cuts) }));
    if (summary.timing_resets) delay.push(t("fell behind {times}", { times: times(summary.timing_resets) }));
    // A row's third item marks it as one the Problems figure counts, so the panel can show which.
    // Each output issue gets its own line, so the figure and the lines agree.
    const rows = [
      [t("Outputs"), issues.length ? issues.join("\n") : t(outputs.length ? "All outputs stayed live" : "No outputs counted"), issues.length > 0],
      [t("Delay"), delay.join(" · "), Boolean(summary.forced_cuts || summary.timing_resets)],
    ];
    for (const [index, name] of ["Twitch", "YouTube", "TikTok", "Kick"].entries()) {
      if (!summary.chat?.connected?.[index]) {
        if (summary.chat?.configured?.[index]) {
          const items = [t("Did not connect")];
          if (name === "TikTok" && summary.chat.tiktok_last_issue) items.push(t(summary.chat.tiktok_last_issue));
          rows.push([t("{platform} chat", { platform: name }), items.join(" · "), true]);
        }
        continue;
      }
      const values = summary.chat.counts?.[index] || {};
      const items = counts.filter(([key]) => Number(values[key])).map(([key, one, many]) => count(Number(values[key]), one, many));
      if (!items.length) items.push(t("nothing counted"));
      if (summary.chat.partial?.[index]) items.push(t("counted while connected"));
      rows.push([t("{platform} chat", { platform: name }), items.join(" · ")]);
    }
    if (rows.length === 2) rows.push([t("Chat"), t("no chat connected")]);
    const brief = t("Last stream: {duration}, {status}.", {
      duration: elapsed, status: t(issues.length ? "with output interruptions" : "all outputs stayed live"),
    });
    // The four figures the Last stream tab leads with; problems count what the rows explain.
    const unconnected = [0, 1, 2, 3].filter(index => summary.chat?.configured?.[index] && !summary.chat?.connected?.[index]).length;
    const problems = issues.length + unconnected + (summary.forced_cuts ? 1 : 0) + (summary.timing_resets ? 1 : 0);
    const stats = [
      [t("Length"), elapsed],
      [t("Ended"), clock.format(new Date(summary.ended_at_ms))],
      [t("Delay"), t("{value} s", { value: numbers.format(Math.round((summary.modal_delay_ms || 0) / 1000)) })],
      [t("Problems"), numbers.format(problems)],
    ];
    return { title, when, rows, brief, stats, problems };
  };
};
