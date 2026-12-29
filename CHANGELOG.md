# Changelog

## [0.4.1]

- **Stopping during a long upload no longer loses the calls waiting behind it.** They are saved, with the one being
  sent, and go out at the next start. A call can be sent twice if the plugin ends just as the server takes it.
- A server that asks for a very long wait (`Retry-After`) no longer crashes the plugin: a day is the most it takes.
- Built with trunk-recorder-plugin 0.28.0. It works with the same Trunk Recorder Pro releases as 0.4.0.

## [0.4.0]

- **Tells your own server what each system is.** As a system's control channel says it, the plugin sends a
  server other than OpenMHz.com the kind of system (P25, SmartNet, …) and its identity (P25's WACN and System ID, SmartNet's
  System ID, NXDN's RAN and system), so you needn't enter them when you sign up there. Trunk Server
  Pro takes it; a server that doesn't (the original trunk-server) is asked once each time recording starts. Turn it
  off with **Send system details**.
- **Health reports to your own server.** Every 5 minutes, how well the recorder hears each system it uploads,
  as the Broadcastify Calls plugin sends: control channel, calls missed, voice lost, radios. Trunk Server Pro shows
  them on the feed's page. A server that doesn't take them is asked less and less often. Turn them off with
  **Send health reports**.
- **Transcripts to your own server.** With a plugin that transcribes calls (Transcribe, Whisper), what it heard
  in each call you upload goes to the server too, once the call is up: uploads don't wait for it. Trunk Server Pro
  shows it under the call, searches it and alerts on it. A server that doesn't take them is asked once each time
  recording starts. Turn it off with **Send transcripts**.
- None of these is ever sent to OpenMHz.com. Uploads there are exactly as before. While the server is OpenMHz.com,
  Trunk Recorder Pro shows the three switched off and greyed (`x-enabled-when`; its release after 0.8.0), and they
  are the copy's alone: a system can't set them again. A system can still set its own **Shortest upload**.

## [0.3.0]

- **One server for each copy of the plugin.** A system can no longer set its own **Upload server**: a system
  that sends to another server is another copy of the plugin (Trunk Recorder Pro's plugin copies,
  trunk-recorder-pro#434). **Shortest upload** can still be set for a system; the API key and the name on
  OpenMHz stay per system and per site. A system that had its own server in an older setup uses the copy's.
- Built with the trunk-recorder-plugin SDK 0.24.0. Needs the Trunk Recorder Pro release with plugin copies.

## [0.2.2]

- Built with trunk-recorder-plugin 0.22.0, which tells a call's sites as its `copies`. A call heard on
  several sites, a site with its own OpenMHz settings among them, again goes to each site's
  settings. Needs Trunk Recorder Pro newer than v0.6.2; with v0.6.2 and earlier, such a call goes
  only to the settings of the site its copy was kept from (use 0.2.1).

## [0.2.1]

- Built with trunk-recorder-plugin 0.20.0, so it keeps working when a later recorder adds a kind of system,
  a reason or a mode it doesn't know. Needs Trunk Recorder Pro newer than v0.5.3 (use 0.1.12
  with v0.5.3 and earlier).

## [0.2.0]

- **Calls OpenMHz turns away are counted as declined** (SDK 0.19.0). A call on a talkgroup OpenMHz
  doesn't take (`Talkgroup does not exist`) is shown as **Declined** on the plugin's card, apart
  from the calls the plugin skips itself (a talkgroup filter, no audio, shorter than **Shortest
  upload**), and counts as OpenMHz answering.
- Built with trunk-recorder-plugin 0.19.0: needs Trunk Recorder Pro newer than v0.5.3 (use 0.1.12
  with v0.5.3 and earlier).

## [0.1.12]

- **Short, stable reasons for skipped and failed calls.** Trunk Recorder Pro after 0.5.1 counts a plugin's
  calls by the reason it gives, on its card: a filtered talkgroup is now **talkgroup filter** (no longer with
  its number; the log says which talkgroup, as an info line), and an audio file that can't be read no longer
  names its path (the recorder's log of the failure names the call).

## [0.1.11]

- Calls with no audio are no longer uploaded (the recorder keeps them when **Keep calls with no
  audio** is on, and OpenMHz showed them as 0-second calls). They are marked skipped.
- **Shortest upload, s**: calls shorter than this stay in your recordings and aren't uploaded. `0`,
  the default, uploads every call that has audio; a system can set its own.
- A busy OpenMHz (`429`/`503`) that says how long to wait (`Retry-After`) isn't sent the call again
  sooner: uploads read its answers as every plugin now does (trunk-recorder-plugin's
  `Attempt::from_status`). Built with trunk-recorder-plugin 0.15.0.

## [0.1.8]

- Four uploads at once for each server, up from two. Every system sending to the same server shares
  them, and at a few thousand calls an hour two couldn't keep up, so calls waited and reached
  OpenMHz late.

## [0.1.7]

- **Talkgroups**: upload every talkgroup, only some or all but some, chosen on each system's
  card. Lists take numbers, ranges (`1000-1099`) and patterns (`507*`); the plugin won't start with
  an entry that's none of them, saying which. Calls on the others are skipped.
- Built with trunk-recorder-plugin 0.8.0 (its `Talkgroups`), for Trunk Recorder Pro v0.2.10.

## [0.1.6]

- Built with trunk-recorder-plugin 0.5.0, for Trunk Recorder Pro v0.2.0: systems are numbered
  from 0 there, conventional ones too, and the call record names every field the recorder writes.

## [0.1.5]

- A system's sites: Trunk Recorder Pro now has systems with several sites, and a
  call heard on more than one is saved once, saying which site it was kept
  from. A site that is a system of its own on OpenMHz can be listed under
  **Sites of their own** with its API key (and its name on OpenMHz); its calls
  go there.
- Built with trunk-recorder-plugin 0.4.0.

## [0.1.4]

- A system can upload to a server of its own (the recorder's per-system override of the server), and each server has its own upload queue, so one that's down doesn't hold up the others.
- Built with trunk-recorder-plugin 0.3.0.

## [0.1.2]

- The API key is marked as needed for each system, so the recorder shows which systems aren't set up for OpenMHz yet.
- Built with trunk-recorder-plugin 0.1.1.

## [0.1.1]

- Releases carry build provenance attestations: proof that GitHub Actions
  built each file from this repository at the tagged commit.

## [0.1.0]

- Uploads recorded calls to OpenMHz as M4A, with the fields Trunk Recorder's
  OpenMHz uploader sends.
- Retries calls OpenMHz couldn't take (the network, the server) after 10 s,
  1 min, 5 min and 15 min, and keeps calls still waiting when recording stops
  for the next start.
- Reads Trunk Recorder's `openmhzSystemId` setting name as well as its own.
