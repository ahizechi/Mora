# Mora

**Change your stream delay while you're live, and send one stream to every platform at once.**
Free and open source, for Windows.

[![Downloads](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Fahizechi%2FMora%2Fbadges%2Fdownloads.json&style=for-the-badge)](https://github.com/ahizechi/Mora/releases)
[![Join the Discord](https://img.shields.io/badge/Discord-Join-5865F2?style=for-the-badge&logo=discord&logoColor=white)](https://discord.gg/JtQRMeSfvD)
[![Donate SOL](https://img.shields.io/badge/Donate-SOL-9945FF?style=for-the-badge&logo=solana&logoColor=white)](#support-mora)

https://github.com/user-attachments/assets/53b2a036-2ffd-48e9-af66-6694d1d5dbbe

Mora sits between OBS and your streaming platforms. OBS sends one stream to Mora on your PC,
Mora holds it for as long as you choose, then sends it on to Twitch, YouTube, TikTok, Kick or
any RTMP server. You can add, change or remove the delay at any time while you're live, without
stopping your stream.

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

## Support Mora

**Mora is free, with no ads and no paid version. If it helps your stream, please consider
donating some SOL.** Donations go towards maintaining Mora: fixing bugs, keeping up with changes
on Twitch, YouTube, TikTok and Kick, and adding new features.

<img src="images/donate-sol.svg" alt="QR code for Mora's Solana donation address" width="200">

Scan the code with a Solana wallet on your phone, or copy the address:

```
BeDDQNYmdGYSMMBtqo1yUxJHo7PEuA674N9fmGSLF27d
```

Send only SOL, on the Solana network. The same address is in Mora under **Settings → About**.

## Features

### Change the delay while you're live

Pick **Live**, 10 s, 30 s, 60 s or 2 min, or nudge it in 2-second steps with − and +. The
longest delay is 2 minutes by default. You can change it to 1 or 3 minutes in Settings.

- **Adding delay** replays the last few seconds, so viewers see them again.
- **Removing delay** jumps ahead to live, so viewers skip those seconds.
- **Undo** goes back to the delay you had before.
- **When you stop streaming in OBS,** Mora keeps sending the seconds viewers haven't seen yet, so your
  ending isn't cut off.

### Stream everywhere at once

Add up to 8 outputs: Twitch, YouTube, TikTok, Kick, or any RTMP or RTMPS server. Each output
has its own settings, and you can switch it on or off while you're live. TikTok through Streamlabs
is the exception: change that one before you stream. Switching an output on starts Mora if it isn't
already running. If one platform drops, the others keep going and Mora keeps
reconnecting the one that dropped. Outputs and Health show what went wrong, and Outputs shows
about how much upload speed you need.

<p>
  <img src="images/outputs.png" alt="Outputs: Twitch, YouTube, TikTok and Kick, all live, with TikTok in vertical" width="49%">
  <img src="images/setup.png" alt="Setup: OBS connected to Mora and on to four platforms, with vertical video ready for TikTok" width="49%">
</p>

### Vertical video for TikTok, Shorts and Reels

Stream a 9:16 vertical video alongside your normal one, using the free
[Aitum Vertical](https://github.com/Aitum/obs-vertical-canvas/releases) plugin for OBS. The same
delay control drives both videos. **Vertical video** in Setup has a checklist: it connects to OBS, checks
that Aitum is installed, and gives you the server and key to paste into Aitum's stream
settings. It then confirms that the vertical stream is reaching Mora.

### TikTok through Streamlabs

If your TikTok account streams through Streamlabs, connect it in Mora and you don't need to
copy a key. Mora starts your TikTok LIVE when your delayed stream starts, and ends it once
viewers have seen the last delayed seconds. TikTok's stream key works too, and either kind of
TikTok output can open TikTok LIVE Center.

### All your chat in one place

Read Twitch, YouTube, TikTok and Kick chat together:
- in a private OBS dock that only you can see, ahead of your delay;
- or on your stream as a browser source.

Super Chats, subscriptions, gifts, badges, and 7TV, BetterTTV and FrankerFaceZ emotes all show
up. You can hide people, highlight words and choose what appears on stream.

A second OBS dock shows your **viewers**, in total and on each platform. Twitch, YouTube, TikTok
and Kick each have their own count.

<p>
  <img src="images/chat.png" alt="Chat: Twitch, YouTube, TikTok and Kick chats connected" width="49%">
  <img src="images/chat-dock.png" alt="The chat dock with messages from four platforms, and the viewers dock with a total and a count for each" width="49%">
</p>

### Overlays

A **delay badge** shows viewers LIVE or the delay they actually have. An **on-stream chat**
shows chat from the platforms you choose. Add either one to any OBS scene as a browser source from
**Chat → On stream**.

<img src="images/chat-on-stream.png" alt="On-stream chat and the delay badge showing a 30 second delay" width="49%">

### Health, shortcuts and more

- **Health:** one page shows every output, input and chat, and tells you what to do when one
  isn't working. **Last stream** has a timeline of drops and delay changes, and your average and
  highest viewers.
- **Shortcuts:** keyboard shortcuts for a 30 s, 60 s or 2 min delay, going back to live and
  skipping ahead. They work with a Stream Deck too. None are set on a new install: choose your
  own in **Settings → Shortcuts**.
- **Alerts:** sounds and Windows notifications when an output drops or OBS stops sending.
- **Twitch VOD Track:** OBS's separate audio track for your VODs, used to leave music out, goes through Mora
  to Twitch only, delayed with your stream. The setup guide has the steps.
- **Out of the way:** Mora can start with Windows and keep running in the system tray.
- **Your data:** back up and restore your settings, or delete everything Mora saved on your PC.

<p>
  <img src="images/health.png" alt="Health: landscape and vertical video arriving, four outputs live and four chats connected" width="49%">
  <img src="images/health-last-stream.png" alt="Last stream: 3 h 12 min, no problems, viewers for each platform and a timeline of the delay" width="49%">
</p>

### Your colours

Use System, Light or Dark mode, and pick a theme and an accent colour or mix your own, in
**Settings → Appearance**.

<p>
  <img src="images/appearance.png" alt="Appearance settings with themes, accents and a preview" width="49%">
  <img src="images/live-slate.png" alt="Mora's Live screen in the Slate theme with the Sky accent" width="49%">
</p>

### Four languages

English, Español, Français and Deutsch. Pick one in **Settings → General**.
It covers the window, alerts, the chat dock, the overlays and the setup guide.

### Your stream, untouched

- Mora doesn't decode or re-encode anything. Your platforms get exactly the video and audio OBS
  made.
- Your platform keys are stored on your PC in Windows Credential Manager and sent only to the
  services they connect to. OBS only ever gets Mora's own local key.
- Mora has no account to create and nothing to pay for.

## Get started

1. **Send OBS to Mora.** Open Mora's **Setup** tab and choose **Send OBS to Mora**. Close OBS and
   press **Set up OBS for me**, or do it yourself: in OBS, go to Settings → Stream, set Service to
   *Custom*, and paste the server and key that Mora shows. In Streamlabs Desktop, paste them yourself.
2. **Check your OBS settings.** Turn **Enhanced Broadcasting** off, and use H.264 video, AAC
   audio, CBR and a 2-second keyframe interval.
3. **Add where you stream.** Open **Outputs**, press **Add output**, pick the platform and paste
   its stream key. Kick, TikTok and custom servers also need the server address. Mora tells you
   where each platform keeps them.
4. **Go live.** Start streaming in OBS, then change the delay in Mora whenever you like.

The full setup guide opens from Setup or Settings and works offline. Each release also includes
it as `setup-guide.html`.

## What you need

- Windows 10 or 11, 64-bit.
- OBS Studio or Streamlabs Desktop. Vertical video needs OBS 31.1 or newer.
- A stream key for each platform (Kick and TikTok also give you a server address), or TikTok LIVE
  access through Streamlabs.
- For YouTube chat, a YouTube API key or the experimental no-key option. For TikTok chat, an
  Euler Stream key. Twitch and Kick chat need neither.
- Enough upload speed. Mora sends a full copy of your stream to each platform, so two platforms
  at 8000 kbps need about 17 Mbps of steady upload.

## Help

- **Something not working?** Open **Health**. It says what's wrong and what to do next.
- **Want to chat or ask something?** Join the [Discord server](https://discord.gg/JtQRMeSfvD).
- **Found a problem?** [Open an issue](https://github.com/ahizechi/Mora/issues/new/choose). If it helps, include
  the report from **Settings → About → Report a problem**. Mora removes your keys from it,
  but issues are public, so read it before you post.
- **Found a security problem?** Report it privately: see [SECURITY.md](SECURITY.md).
- **What changed?** Open **Settings → About → What's new**, or see the
  [releases](https://github.com/ahizechi/Mora/releases).

## Build it yourself

You don't need this to use Mora: the [download](https://github.com/ahizechi/Mora/releases/latest)
is ready to install. To build it from the source here, you need Windows 10 or 11, 64-bit, and:

- [Rust](https://rustup.rs), stable, with the default MSVC toolchain.
- [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/) with
  **Desktop development with C++**.
- Tauri's command line tool: `cargo install tauri-cli --version "^2" --locked`

Then:

```powershell
git clone https://github.com/ahizechi/Mora.git
cd Mora
cargo tauri build
```

The app is `target\release\mora.exe`, and its installer is in `target\release\bundle\nsis`.
Run the tests with `cargo test --workspace`.

- The code here is the latest release, 4.1.0. [CHANGELOG.md](CHANGELOG.md) lists what changed in
  each release.
- Your build uses the same settings and saved keys as an installed Mora. If you install it, it
  updates itself to the official releases.
- Twitch badge sign-in needs a Client ID from your own
  [Twitch application](https://dev.twitch.tv/console/apps). Set `MORA_TWITCH_CLIENT_ID` to it
  before you build, or leave it out and the rest of Mora works as normal.

Want to help? See [CONTRIBUTING.md](CONTRIBUTING.md).

| Folder | What's in it |
| --- | --- |
| `crates/core` | The delay engine |
| `crates/relay` | Receiving from OBS and sending to each platform |
| `src-tauri` | The Windows app: chat, overlays, shortcuts, updates |
| `ui` | The window you see |
| `guide` | The setup guide, in each language |
| `vendor` | Two libraries with small fixes, described in each `MORA-PATCH.txt` |

## Licence and privacy

Mora is free software under the [GNU GPL v3](LICENSE). You can use, change and share it. If you
share a changed version, share its source under the same licence too. Third-party components keep
their own [licences and notices](THIRD-PARTY-NOTICES.txt).

See the [privacy notice](PRIVACY.md) for local storage, platform connections, updates and support reports.
