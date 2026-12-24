"use strict";
window.MoraProviders = (() => {
  const TWITCH_HOST = ".contribute.live-video.net";
  const REGIONS = {
    "Auto - Nearest": "ingest.global-contribute.live-video.net",
    "US West · Oregon": "usw20" + TWITCH_HOST,
    "US East · N. Virginia": "use10" + TWITCH_HOST,
    "US East · Ohio": "use20" + TWITCH_HOST,
    "Europe · Ireland": "euw10" + TWITCH_HOST,
    "Europe · Paris": "euw30" + TWITCH_HOST,
    "Europe · Frankfurt": "euc10" + TWITCH_HOST,
    "Europe · Stockholm": "eun10" + TWITCH_HOST,
    Tokyo: "apn10" + TWITCH_HOST,
    Seoul: "apn20" + TWITCH_HOST,
    Singapore: "aps10" + TWITCH_HOST,
    Mumbai: "aps30" + TWITCH_HOST,
    Sydney: "aps20" + TWITCH_HOST,
    "São Paulo": "sae10" + TWITCH_HOST,
  };
  return { regions: REGIONS };
})();
