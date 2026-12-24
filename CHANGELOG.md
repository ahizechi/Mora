# Changelog

All notable changes to Mora are recorded here. Format follows
[Keep a Changelog](https://keepachangelog.com/).

## [Unreleased]

### Changed

- Mora's source is published under the GNU GPL v3, starting with the code of 3.1.0.

## [3.1.0] - 2026-12-08

### What's new

- TikTok gifts, likes, follows, shares and joins now appear in chat. Choose which ones show in the OBS dock and on stream, and set a minimum gift value. A gift streak counts once, when it ends.
- Settings is redesigned into General, Shortcuts, Alerts, Appearance and About tabs.
- Chat is redesigned into Chats, Dock, On stream and Filters tabs, with one tab per platform for choosing what shows.
- Keep Mora running in the system tray when you close its window, start it with Windows, and start it minimised.
- Mora reopens where you last left its window.
- The Donate row in Settings → About shows a QR code in a pop-up, and an Open wallet button when a Solana wallet is installed.
- GIFs posted in Twitch chat now play in the OBS chat dock and the on-stream chat, instead of showing a "GIF" label. With reduced motion turned on, they stay still.

### Changed

- The OBS chat dock is fully translated, and `/me` messages show in italics.
- Shortcuts are now Apply 30 s delay, Apply 60 s delay, Apply 2 min delay, Back to live, Skip 10 s and Skip 30 s. Skip moves viewers forward: they skip that much of the stream and are that much closer to live, stopping at live. Your Add delay shortcut now applies 30 s (or, if it was unset, your Jump to 30 s shortcut takes its place); your 60 s, 2 min and Back to live shortcuts are kept, and the Jump to 10 s shortcut is removed.
- A plain letter or number key can no longer be set as a shortcut on its own, so it can't take that key away from every other app. Add Ctrl, Alt or Windows, or use a function key (F1 to F24).

### Fixed

- Messages that YouTube moderators delete, and messages from users they ban, now disappear from chat when YouTube is connected without an API key.
- The on-stream chat keeps its messages through a brief connection hiccup instead of blanking and replaying them.
- The Last stream summary no longer says all outputs stayed live when it lists an output that skipped ahead.
- Emote warnings clear when you disconnect a chat or turn an emote provider off.
- Opening Mora a second time brings its window forward, never another window titled "Mora".
- Shortcuts with Ctrl, Alt, Shift or Windows plus a key are accepted consistently.
- A saved longest delay that isn't one of the listed choices loads as the nearest choice below it.
- A required update no longer locks the window's minimise and close buttons.
- The update row no longer says "Installs after you stop broadcasting" while Mora is off.
- Example chat names stay readable when the panel and bubble looks differ.

## [3.0.2] - 2026-12-05

### What's new

- Mora's icon on the taskbar, Start menu and desktop now updates to the new character when you install this version.

### Fixed

- Installing or updating Mora now makes Windows reload its icon, so the taskbar, Start menu and desktop shortcuts show the new Mora character instead of the old icon.

## [3.0.1] - 2026-12-03

### What's new

- The setup guide is rewritten in all five languages, with simpler steps, a check before your first stream, fixes for common problems and a glossary.
- Highlighted messages in the OBS chat dock are shown as a tinted row.

### Changed

- Notes in the setup guide no longer have a coloured side stripe.

## [3.0.0] - 2026-12-03

### What's new

- Turning an output on starts Mora automatically. Stopping OBS finishes the broadcast after its delayed tail.
- YouTube channel chat reconnects on the next broadcast. Video links stay with their video.
- See inputs, outputs and chat connections together in Health.
- Open TikTok LIVE Center from a TikTok output configured with Streamlabs or a stream key.
- Reopen these notes or copy the optional Solana donation address in Settings.

### Fixed

- Save the game selected in the TikTok editor, including games with provider-specific category IDs.
- Record TikTok chat joins and reconnections in the Last Stream report.
- Exit cleanly when Windows closes all of Mora's windows during shutdown.
- Exit normally when the Windows installer closes a running copy of Mora during an upgrade.
- Remember newly configured YouTube channel handles that could be mistaken for video links after a restart.
- Check again that OBS is closed immediately before backing up and updating its dock settings.
- Reconnect channel-based YouTube chat on the next Mora broadcast while keeping ended chats quiet. Video-specific connections stay with their video.
- Show output failure details and automatic recovery directly in Outputs and Health, with an accurate Health summary.
- Show the remembered delay amount in the Apply delay shortcut.
- Remove the unsupported Kick gift filter and identify the OBS/Aitum vertical workflow when Streamlabs is selected.
- Keep queued frames after a process scheduling pause when the output has no accumulated media backlog.
- Keep a failed output removal available to retry when its changes could not be saved.
- Correct the setup guide's saved chat-key and off/remove instructions in every language.
- Reconnect promptly after a previously recovered output loses its connection again.
- Translate shortcut conflicts for equivalent saved key combinations.
- Return outputs directly to waiting after a normal stream end, without a reconnect backoff.
- Keep slow secure-connection checks off async relay workers and bound overlapping checks across retries.
- Retry an output save using the output already applied for the session, so a storage failure cannot create a duplicate.
- Report an unexpected input disconnect even when its delayed tail finishes before the next health check. Alert deadlines use elapsed time.
- Keep Mora stopped if an update fails without having stopped a listener itself.
- Explain why managed TikTok output switches are unavailable while a broadcast is active.
- Reject oversized AMF object property names instead of emitting a truncated length.
- Finish unused inputs promptly when OBS stops instead of keeping the stream active for buffered footage with no enabled output. Enabled outputs still send their delayed tail.
- Start Mora's relay automatically when an output is switched on, including returning profiles. An already running relay is kept running.
- Stop switch animations when Windows is set to reduce motion.
- Make the Close button on an open chat editor say what it closes to screen readers.

### Added

- Open TikTok LIVE Center from a TikTok output configured with Streamlabs or a stream key.
- Copy the optional Solana donation address in Settings → General.
- Read offline release notes in Settings → About, with a notice after an update once broadcasting ends.

### Changed

- Updated the Windows app and installer icons with the new Mora character.
- Redesigned the control panel controls: larger, consistent fields, menus and buttons; chips for choosing several options; and clearer Setup steps with the Mora key hidden until you choose Show.
- Every page follows the new layout: a wider column, roomier rows and sections, Health summary cards and event markers, and Setup steps that tick off as you finish them. Settings lists drop their decorative icons, and each warning sits under the setting it belongs to.
- Health shows outputs, inputs and chats in two columns, so eight outputs and four chats fit without scrolling. Bitrate shows once, on its input; an output adds a line only for a problem. Copy support report now lives only in Settings → General.
- Example chat is called Example chat again and shows eight whole lines in a cleaner preview window, with Twitch badge sign-in in a matching bar below. It steps aside while you add or edit a chat instead of being cut off.
- Setup lists vertical video as an always-open checklist (OBS connection, Aitum plugin, vertical stream, keyframes and a vertical output), each with its state, and fits the window without scrolling.
- Custom theme and accent colours use a hue slider beside Brightness and Hex. Reset restores Graphite and Ember.
- Chats now lists only the chats you use, with Edit and a switch on each and Remove inside the editor. Chat style and Twitch badge pictures sit beside the preview; Highlight my channel moves to Dock.
- Hidden people and highlighted words are added by pressing Enter. Health now shows the state of each chat.
