"use strict";
window.MoraLocale = (() => {
  const languages = [
    { code: "en", name: "English" }, { code: "es", name: "Español" },
    { code: "fr", name: "Français" }, { code: "de", name: "Deutsch" },
  ];
  const supported = code => languages.some(entry => entry.code === code);
  async function load(code) {
    if (!supported(code) || code === "en") return "en";
    if (!window.MoraTranslations?.[code]) {
      const script = document.createElement("script");
      script.src = "locales/" + code + ".js";
      const loaded = new Promise(resolve => {
        script.onload = () => resolve(true);
        script.onerror = () => resolve(false);
      });
      document.head.append(script);
      if (!await loaded) return "en";
    }
    return code;
  }
  // These backend messages carry runtime fields in their wording; every other one arrives as a
  // catalogue key, or as a template with its fields. The frozen engine (crates/core) words the
  // ingest rejections.
  const nativeFields = [
    [/^Unsupported video codec \(FLV CodecID (?<codec>\d+)\)\. Mora needs H\.264 \(AVC\)\.$/, "Unsupported video codec (FLV CodecID {codec}). Mora needs H.264 (AVC)."],
    [/^Unsupported audio codec \(FLV SoundFormat (?<codec>\d+)\)\. Mora needs AAC\.$/, "Unsupported audio codec (FLV SoundFormat {codec}). Mora needs AAC."],
    [/^Enhanced Broadcasting \/ multitrack video detected(?<format>(?: \(.{4}\))?)\. Mora needs a single-track H\.264 \(AVC\) CBR stream - turn off Enhanced Broadcasting in OBS \(Settings → Stream\) and start again\.$/, "Multitrack or enhanced video detected{format}. Use single-track H.264 CBR and turn off Enhanced Broadcasting in OBS before restarting the stream."],
    [/^Enhanced Broadcasting \/ multitrack audio detected(?<format>(?: \(.{4}\))?)\. Use single-track AAC - turn off Enhanced Broadcasting in OBS and start again\.$/, "Multitrack or enhanced audio detected{format}. Use single-track AAC and turn off Enhanced Broadcasting in OBS before restarting the stream."],
    [/^Another app is using port (?<port>\d+), which OBS needs to reach Mora\. Close that app, then try again\.$/, "Another app is using port {port}, which OBS needs to reach Mora. Close that app, then try again."],
    [/^The delay badge could not open port (?<port>\d+) \((?<reason>.+)\)\. Close whatever is using that port, then switch it on again\.$/, "The delay badge could not open port {port} ({reason}). Close whatever is using that port, then switch it on again."],
  ];
  // The engine words output failures for its log. Every language, English too, shows these instead.
  const engineErrors = [
    [/^connecting to (?<host>.+):\d+ timed out$|^RTMP handshake with (?<host2>.+) timed out$|^no publish confirmation from (?<host3>.+)$/, "{host} did not answer in time."],
    [/^connecting to (?<host>.+):\d+$/, "Could not reach {host}. Check the server address and your internet connection."],
    [/^"(?<host>.+)" is not a valid TLS server name$/, "{host} is not a valid server address."],
    [/^destination (?<host>.+) stalled: no write progress in \d+s$/, "{host} stopped receiving the stream."],
    [/^closed during handshake$/, "The server closed the connection before the stream started. Check the server address."],
    [/^closed by peer$/, "The server closed the connection. If this keeps happening, check the stream key."],
    [/^destination rejected the connection request$/, "The server refused the connection. Check the server address."],
    [/^destination rejected the publish request$/, "The server refused the stream. Check the stream key."],
    [/^destination could not start publishing$/, "The server could not start the stream."],
    [/^TLS handshake verification failed$/, "The secure connection check failed. Mora will retry."],
    [/^preparing TLS for rtmps:\/\/$/, "A secure connection could not be started. Mora will retry."],
    [/^Stream fault - reconnecting\.$/, "This output stopped unexpectedly. Mora will reconnect it."],
    [/^Egress interrupted - restarting\.$/, "Sending to your outputs was interrupted. Mora is restarting it."],
    // Windows words these itself, in its own language.
    [/\(os error \d+\)$/, "The connection to the server was lost."],
  ];
  function messages(saved) {
    const language = saved && supported(saved) ? saved : "en";
    const catalogue = window.MoraTranslations?.[language];
    const numbers = new Intl.NumberFormat(language);
    const plurals = new Intl.PluralRules(language);
    const field = /\{([a-zA-Z][a-zA-Z0-9]*)\}/g;
    function t(source, values) {
      const translated = catalogue && Object.hasOwn(catalogue, source) ? catalogue[source] : source;
      return values ? translated.replace(field, (token, name) =>
        Object.hasOwn(values, name) ? String(values[name]) : token) : translated;
    }
    function count(amount, singular, plural) {
      return t(plurals.select(amount) === "one" ? singular : plural, { count: numbers.format(amount) });
    }

    function nativeMessage(source) {
      for (const [pattern, template] of engineErrors) {
        const match = pattern.exec(source || "");
        if (match) return t(template, { host: match.groups?.host || match.groups?.host2 || match.groups?.host3 });
      }
      if (!catalogue || !source || Object.hasOwn(catalogue, source)) return t(source || "");
      for (const [pattern, template] of nativeFields) {
        const match = pattern.exec(source);
        if (match) return t(template, match.groups);
      }
      return source;
    }
    return { t, count, number: numbers.format, language, nativeMessage };
  }
  function translateTemplate({ t, language }) {
    const catalogue = window.MoraTranslations?.[language];
    document.documentElement.lang = language;
    // Runs once on the shipped template, before any provider, IPC or user content is rendered.
    if (catalogue) {
      const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
      while (walker.nextNode()) {
        const node = walker.currentNode;
        if (node.parentElement.closest('script,style,[translate="no"]')) continue;
        const source = node.data.trim().replace(/\s+/g, " ");
        if (Object.hasOwn(catalogue, source))
          node.data = node.data.replace(/\S[\s\S]*\S|\S/, () => t(source));
      }
      for (const element of document.querySelectorAll("[aria-label], [title], [placeholder], [alt]"))
        for (const attribute of ["aria-label", "title", "placeholder", "alt"])
          if (element.hasAttribute(attribute))
            element.setAttribute(attribute, t(element.getAttribute(attribute)));
    }
    document.title = t(document.title);
  }
  function start(saved, persist, onSaved, preference = saved) {
    const locale = messages(saved);
    const { t, language } = locale;
    translateTemplate(locale);
    const choice = document.getElementById("panelLanguage");
    const status = document.getElementById("languageStatus");
    choice.replaceChildren(...languages.map(({code, name}) => {
      const option = document.createElement("option");
      option.value = option.lang = code;
      option.setAttribute("translate", "no");
      option.textContent = name;
      return option;
    }));
    let selected = supported(preference) ? preference : language;
    const restart = document.getElementById("restartMora");
    let blocker = "";
    let saving = false;
    let saveFailed = false;
    let restarting = false;
    let restartError = "";
    function showState() {
      choice.disabled = saving || restarting;
      restart.hidden = saveFailed || selected === language;
      restart.disabled = saving || restarting || Boolean(blocker);
      if (saveFailed) return;
      const message = selected === language ? ""
        : restarting ? t("Restarting Mora…") : blocker ? t(blocker) : restartError
          || t("Restart Mora to apply the language.");
      if (status.textContent !== message) status.textContent = message;
    }
    locale.restartState = reason => { blocker = reason || ""; showState(); };
    locale.restart = async (request, errorText) => {
      if (restart.hidden || restart.disabled) return;
      restarting = true;
      restartError = "";
      showState();
      try { await request(); }
      catch (error) {
        restarting = false;
        restartError = errorText(error);
        showState();
      }
    };
    choice.value = selected;
    showState();
    choice.addEventListener("change", async () => {
      const next = choice.value;
      if (choice.disabled || !supported(next)) return;
      const hadFocus = document.activeElement === choice;
      restartError = "";
      saving = true;
      showState();
      try {
        await persist(next);
        selected = next;
        saveFailed = false;
        showState();
        onSaved(status);
      } catch (error) {
        saveFailed = true;
        showState();
        choice.value = selected;
        status.textContent = t(typeof error === "string" ? error : "Mora could not save the language.");
      } finally {
        saving = false;
        showState();
        if (hadFocus && document.activeElement === document.body) choice.focus();
      }
    });
    return locale;
  }
  return { languages, load, start, messages, translateTemplate };
})();
