# Mora

**Change your stream delay while you're live, and send one stream to every platform at once.**
Free for Windows.

[![Downloads](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fahizechi%2FMora%2Fbadges%2Fdownloads.json)](https://github.com/ahizechi/Mora/releases)

Mora sits between OBS and your streaming platforms. OBS sends one stream to Mora on your PC,
Mora holds it for as long as you choose, then sends it on to Twitch, YouTube, TikTok, Kick or
any RTMP server. You can add, change or remove the delay at any time without stopping your
stream.

```
OBS  ──►  Mora (holds it for the delay you choose)  ──►  Twitch · YouTube · TikTok · Kick · RTMP
```

<p>
  <img src="images/live.png" alt="Mora's Live screen with a 30 second delay" width="49%">
  <img src="images/languages.png" alt="Mora's Live screen in Spanish with a 30 second delay" width="49%">
</p>

## Download

**[Download Mora for Windows](https://github.com/ahizechi/Mora/releases/latest)**, then run the
`setup.exe` installer from that page. Mora is free and keeps itself up to date. An update waits
until you stop broadcasting.

You need Windows 10 or 11, 64-bit. Mora isn't code-signed, so Windows may show a blue
**Windows protected your PC** box. If it does, choose **More info → Run anyway**. Before an
update installs, Mora checks it against Mora's own signature, and every release lists SHA-256
checksums for its files.

## Features

### Change the delay while you're live

Pick **Live**, 10 s, 30 s, 60 s or 2 min, or nudge it in 2-second steps with − and +. The
longest delay is 2 minutes by default. You can change it to 1 or 3 minutes in Settings.

- **Adding delay** replays the last few seconds, so viewers see them again.
- **Removing delay** jumps ahead to live, so viewers skip those seconds.
- **Undo** goes back to the delay you had before.
- **When you stop streaming,** Mora keeps sending the seconds viewers haven't seen yet, so your
  ending isn't cut off.

### Stream everywhere at once

Add up to 8 outputs: Twitch, YouTube, TikTok, Kick, or any RTMP or RTMPS server. Each output
has its own key, and you can switch it on or off while you're live. Switching one on starts
Mora if it isn't already running. If one platform drops, the others keep going and Mora keeps
reconnecting the one that dropped. Outputs and Health show what went wrong.

<p>
  <img src="images/outputs.png" alt="Outputs: Twitch, YouTube, TikTok and Kick, all live" width="49%">
  <img src="images/setup.png" alt="Setup: send OBS to Mora, choose where to stream, check OBS settings" width="49%">
</p>

### Vertical video for TikTok, Shorts and Reels

Stream a 9:16 vertical video alongside your normal one, using the free
[Aitum Vertical](https://github.com/Aitum/obs-vertical-canvas/releases) plugin for OBS. The same
delay control drives both videos. The vertical video checklist in Setup connects to OBS, checks
that Aitum is installed, and gives you the server and key to paste into Aitum's stream
settings. It then confirms that the vertical stream is reaching Mora.

### TikTok through Streamlabs

If your TikTok account streams through Streamlabs, connect it in Mora and you don't need to
copy a key. Mora starts your TikTok LIVE when your delayed stream starts, and ends it once
viewers have seen the last delayed seconds. TikTok's stream key works too, and either kind of
TikTok output can open TikTok LIVE Center.

### All your chat in one place

Read Twitch, YouTube, TikTok and Kick chat together:
- in Mora;
- in a private OBS dock that only you can see, ahead of your delay;
- or on your stream as a browser source.

Super Chats, subscriptions, gifts, badges, and 7TV, BetterTTV and FrankerFaceZ emotes all show
up. You can hide people, highlight words and choose what appears on stream.

### Overlays

A **delay badge** shows viewers LIVE or the delay they actually have. An **on-stream chat**
shows your combined chat. Add either one to any OBS scene as a browser source from
**Chat → On stream**.

<p>
  <img src="images/chat.png" alt="Twitch, YouTube, TikTok and Kick chats connected, with an example chat" width="49%">
  <img src="images/health.png" alt="Health: four outputs live, both inputs receiving, four chats connected" width="49%">
</p>

### Health, shortcuts and alerts

- **Health:** one page shows every output, input and chat, and tells you what to do when one
  isn't working. It also keeps a summary of your last stream and a history of earlier ones.
- **Shortcuts:** keyboard shortcuts for adding delay, going back to live and each preset. They
  work with a Stream Deck too.
- **Alerts:** sounds and Windows notifications when an output drops or OBS stops sending.

### Five languages

English, Español, Français, Deutsch and Português (Brasil). Pick one in **Settings → General**.
It covers the window, alerts, the chat dock, the overlays and the setup guide.

### Your stream, untouched

- Mora doesn't decode or re-encode anything. Your platforms get exactly the video and audio OBS
  made.
- Your platform keys are stored on your PC in Windows Credential Manager and sent only to the
  services they connect to. OBS only ever gets Mora's own local key.
- Mora has no account to create and nothing to pay for.

## Get started

1. **Send OBS to Mora.** Open Mora's **Setup** tab. In OBS, go to Settings → Stream, set
   Service to *Custom*, and paste the server and key that Setup shows. Streamlabs Desktop works
   the same way.
2. **Check your OBS settings.** Turn **Enhanced Broadcasting** off, and use H.264 video, AAC
   audio, CBR and a 2-second keyframe interval.
3. **Add where you stream.** Open **Outputs**, press **Add output**, pick the platform and paste
   its stream key. Mora tells you where each platform keeps its key.
4. **Go live.** Start streaming in OBS, then change the delay in Mora whenever you like.

The full setup guide opens from Setup or Settings and works offline. Each release also includes
it as `setup-guide.html`.

## What you need

- Windows 10 or 11, 64-bit.
- OBS Studio or Streamlabs Desktop. Vertical video needs OBS 31.1 or newer.
- A stream key for each platform, or TikTok LIVE access through Streamlabs.
- Enough upload speed. Mora sends a full copy of your stream to each platform, so two platforms
  at 8000 kbps need about 17 Mbps of steady upload.

## Help

- **Something not working?** Open **Health**. It says what's wrong and what to do next.
- **Still stuck?** [Open an issue](https://github.com/ahizechi/Mora/issues). If it helps, include
  the report from **Settings → General → Copy support report**. Mora removes your keys from it,
  but issues are public, so read it before you post.
- **What changed?** Open **Settings → General → What's new**, or see the
  [releases](https://github.com/ahizechi/Mora/releases).

Mora is free. If you'd like to support it, **Settings → General** shows an optional Solana
(SOL) donation address.

## Usage and privacy

Mora is free proprietary software for your own broadcasting use. No account, subscription or
licence key is required. Share the [official download link](https://github.com/ahizechi/Mora/releases/latest)
with others; redistribution and modification of Mora itself are restricted by the [licence](LICENSE).
Third-party components keep their own [licences and notices](THIRD-PARTY-NOTICES.txt).

See the [privacy notice](PRIVACY.md) for local storage, platform connections, updates and support reports.
