# Changelog

All notable changes to Mora are recorded here. Format follows
[Keep a Changelog](https://keepachangelog.com/).

## [Unreleased]

## [4.1.0] - 2027-01-01

### Added

- OBS's Twitch VOD Track works through Mora: the second audio track is delayed with the stream and goes only to Twitch, so music can stay out of your VODs.
- Set up OBS for me adds the Twitch VOD Track option to OBS's output settings, which OBS otherwise hides for custom servers.

## [4.0.0] - 2026-12-24

### What's new

- Mora is open source under the GNU GPL v3. You can read the code and build it yourself.
- Every page has a new look, with System, Light and Dark modes and eight colours each for the theme and the accent.
- A Mora viewers dock for OBS shows your viewers in total and per platform.
- Set up OBS for me, in Setup, connects OBS to Mora for you while OBS is closed.
- Setup shows every platform you can stream to, and what vertical video needs.
- Health → Last stream shows when each output dropped, when the delay changed, and your average and highest viewers.
- Back up and restore your settings in Settings → About. Outputs, stream keys and sign-ins are never in the backup.

### Removed

- Brazilian Portuguese. Mora speaks English, Spanish, French and German; if you had chosen Portuguese, it opens in English.

### Added

- A Mora viewers dock for OBS shows your viewers in total and per platform, with how long you have been live. It follows your outputs, and Twitch counts need no sign-in.
- Set up OBS for me, in Setup, fills Mora's server and key into your OBS profile while OBS is closed, and keeps a copy of the settings it replaces.
- Outputs shows about how much upload speed your enabled outputs need.
- New key on a TikTok output opens it ready for the server and key TikTok makes for each LIVE.
- A shortcut sound, in Settings → Shortcuts, plays a short sound when a shortcut changes the delay.
- Settings → About → Your data can back up and restore your settings. Outputs, stream keys and sign-ins are never in the backup.
- Settings → About → Your data → Delete all data removes everything Mora saved on this PC, including stream keys and sign-ins.
- Report a problem copies the support report and opens GitHub's new issue page.

### Changed

- Setup shows every platform you can stream to, and says that vertical video needs the Aitum Vertical plugin in OBS.
- The OBS chat dock is redesigned, shows LIVE or the current delay, and each message's platform and badges line up in one column.
- The on-stream delay badge is redesigned: a red LIVE or an orange DELAY with its time. Its LIVE dot stays steady.
- When another app holds the port OBS uses to reach Mora, Mora says which port and what to do.
- Chat, Health, Setup and Settings are redesigned to match Live and Outputs, with each page's tabs beside its title. Where a page changes how something looks, the result is shown beside its settings.
- Editing an output, a chat, what a platform shows, hidden people or highlighted words now opens in a pop-up. Click outside it or press Esc to close it.
- Setup shows the path from OBS through Mora to your outputs, with its steps on one screen. Each step opens what it needs in a pop-up.
- Settings has three tabs: General, Appearance and About. Shortcuts, Alerts and Donate open in pop-ups.
- Shortcuts shows your keys on a picture of a keyboard.
- Switches have a new look, in your accent colour. Choices between a few things are one strip you can see at once instead of a menu.
- Appearance shows Mora in the theme and accent you pick, and has System, Light and Dark modes. Theme and Accent each have eight colours, with a new Moss theme, and a colour wheel that opens a colour picker.
- Chat → Dock shows the chat dock and the viewers dock side by side, each with an example, what it shows, Add to OBS and its link. Both work the same way. Text size and colours apply to both.
- The orange button is always the main action; buttons that only close a pop-up are grey.
- The viewers dock says ON AIR while you stream, because viewers may be watching with a delay.
- The viewers dock no longer cuts off its first words in a small panel.
- Shortcuts work while you hold another key, such as a movement key in a game.
- Chat keeps trying to reconnect after a longer internet drop instead of stopping after a few tries.
- Add output starts with a list of platforms, then shows only that platform's fields.
- On stream: Twitch's chat rule is part of the platform switches. Turning on another platform shows a warning instead of needing a separate switch.
- Pop-ups opened with the mouse no longer show a focus outline straight away.
- Every pop-up has the same look: its title at the top left and its buttons at the bottom.
- Health's large "Receiving", "Waiting" and "Not used" are easier to read, above all in light mode.
- Add chat starts with a list of platforms, like Add output.
- Removing an output or a chat asks first in its own pop-up.
- Chat → Messages has the message style, emotes, hidden people and highlighted words beside an example chat that follows your choices.
- Health → History shows each event with its platform, what happened and the time, and offers Show all only when there is more.
- The Vertical video steps show their state under each step, with the actions lined up on the right.
- A chat that is switched off opens as Edit, not Add, and can still be removed.
- On stream: you can choose what a platform shows before turning it on.
- Pop-ups fade in and out, and pages and tabs fade in when you switch to them. Reduced motion turns this off.
- In Health → History, a buffer cut shows a scissors icon.
- Chat GIFs keep playing in the dock and on stream when Windows animations are turned off.
- YouTube's standard emoji show as emoji instead of names like :grinning:.
- An output to Twitch, YouTube, TikTok or Kick without its chat shows Add chat, which opens that platform's chat.
- Health → Last stream has a timeline of drops and delay changes for each output.
- Health → Last stream shows each platform's average and highest viewers while you streamed to it.

### Fixed

- Undo can no longer cut off the end of your stream. After OBS stops, viewers get the last delayed seconds in full.
- Choosing another platform for a new output clears the key and server you typed for the first one.
- A delay changed while OBS is away, or as it comes back, is now the delay your viewers get. Before, they could stay several seconds further behind until you set it again.
- Lowering the delay after OBS stops no longer replays up to two seconds your viewers have already seen.
- Close when finished is cancelled if you choose Cancel or OBS starts again, so Mora no longer quits when that next stream ends.
- Mora says it is closing while it ends your TikTok stream, and the Stop buttons wait while a stop is running.
- TikTok through Streamlabs starts for a new stream even when the last one was still being ended.
- Cancelling a TikTok sign-in while you are live keeps the reason TikTok is off and the way to try again.
- A mistyped Twitch or YouTube channel says to check its name instead of reconnecting for ever.
- TikTok and YouTube chat try again by themselves when they are refused partway through a stream.
- Chat keeps updating its status when YouTube is your only chat.
- The chat and viewers docks always say when their link was replaced.
- Chat connection and TikTok sign-in messages show in your language instead of always in English.
- An output that cannot connect says why in plain words and in your language.
- The delay badge and chat dock no longer flash when a steady delay sits near a half second.
- The selected tab's highlight covers the dot that says something needs attention.
- Recording a shortcut no longer also changes the delay.
- Adding an output starts Mora, so OBS can connect straight away.
- Last stream shows the stream that just ended without opening Health first.
- A custom theme colour in System mode shows at once, and never turns the dark look white.
- Set up OBS for me says that your old service and its stream key are kept in a backup file.
- The support report shows your measured bitrate instead of an estimate.
- An update is installed only when its signature was made for the version being offered.
- OBS backups are numbered and never replace an earlier one.
- An output whose server and stream key are too long to save says so before you save it.
- Your OBS stream key is hidden again whenever its pop-up closes.
- Last stream shows its date when it did not end today.
- Large Windows text sizes no longer overlap or cut off text in pop-ups, Setup and Settings.
- Confirmations such as Copied appear above an open pop-up instead of behind it.
- An output that stops taking video says Not responding instead of Live.
- When your bitrate is too high for the delay you chose, Mora says it lowered the delay, and your next stream starts at the delay you chose.
- A stream whose bitrate was far too high for a long delay no longer waits until OBS stops to reach your outputs.
- A stream key that contains a slash is hidden completely in the log.
- The log records when OBS's timestamps jump.
- Alerts, Health and the viewers dock include a TikTok output that could not start through Streamlabs.
- Starting a stream with a delay no longer counts as a recovery in Health → History.
- 7TV, BetterTTV and FrankerFaceZ emotes stay when their service is briefly unreachable.
- A failed save never leaves a half-written settings file, and a damaged alerts file is kept beside the new one.
- Stopping the stream no longer freezes the delay controls while TikTok ends its LIVE.
- The delay badge's dot stays still when Windows animations are turned off.
- New installs set no shortcuts. If Ctrl+Alt+D or Ctrl+Alt+R stops working after you update from an old version, set it again in Settings → Shortcuts.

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
