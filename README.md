# OpenMHz for Trunk Recorder Pro

Uploads the calls [Trunk Recorder Pro](https://github.com/TrunkRecorder/trunk-recorder-pro)
records to [OpenMHz](https://openmhz.com), so they can be listened to there.
It does what Trunk Recorder's built-in OpenMHz uploader does.

## What it needs

- **Trunk Recorder Pro newer than v0.5.3.** This version is built on
  trunk-recorder-plugin 0.19; for v0.5.3 and earlier, use openmhz 0.1.12.
- **An OpenMHz system** for each system you upload, and its API key. Set one
  up on [openmhz.com](https://openmhz.com).
- **An M4A encoder.** OpenMHz takes M4A, not WAV. On macOS one is built in. On
  Linux and Windows, install [ffmpeg](https://ffmpeg.org) (on Debian and
  Raspberry Pi OS: `sudo apt install ffmpeg`). Without one, the plugin won't
  start, and says so.

## Settings

| Setting | |
|---|---|
| **Upload server** | Leave it as it is, unless you run your own OpenMHz server. One server for each copy of the plugin: to send a system to another server, add another copy. |
| **Shortest upload** (seconds) | Calls with less audio than this stay in your recordings and aren't uploaded. `0` (the default) uploads every call that has audio. A system can set its own. |
| **Send system details** | On: tells your own server what each system is (see below). For your own server only: while the server is OpenMHz.com it is shown switched off and can't be set. The same for every system of the copy. |
| **Send health reports** | On: every 5 minutes, tells your own server how well each system is heard (see [Health reports](#health-reports)). For your own server only: while the server is OpenMHz.com it is shown switched off and can't be set. The same for every system of the copy. |
| **Send transcripts** | On: sends your own server what was said in each call, when another plugin transcribes them (see [Transcripts](#transcripts)). For your own server only: while the server is OpenMHz.com it is shown switched off and can't be set. The same for every system of the copy. |

For each system:

| Setting | |
|---|---|
| **API key** | The system's upload key from OpenMHz. Leave it empty to not upload that system. |
| **Name on OpenMHz** | The system's short name on OpenMHz, if it differs from its short name in the recorder. |
| **Talkgroups** | **Every talkgroup**, **Only some** or **All but some**. |
| **Only these** | With **Only some**: upload these talkgroups and no others. |
| **Except these** | With **Only some** or **All but some**: never upload these. |

Talkgroups can be numbers, ranges or patterns: `1000-1099` is every talkgroup
from 1000 to 1099, `*` stands for any digits and `?` for one, so `507*` is
every talkgroup starting with 507 and `12???` every five-digit one starting
with 12. Separate them with commas or spaces. The plugin won't start with an
entry that's none of these, and says which.

## What it does with calls

For each recorded call of a system with an API key, it sends OpenMHz the
call's M4A audio and its details: talkgroup, frequency, start and stop time,
length, emergency flag, error counts, and the radios heard on it with their
names. Nothing else, and nowhere else. A call with no audio (the recorder's
**Keep calls with no audio** keeps them) or shorter than **Shortest upload**
is marked skipped, not sent.

A server of your own (an **Upload server** other than OpenMHz.com) is also told,
once each time recording starts, what kind of system it is and the IDs its
control channel sends (P25's WACN and System ID, say), so you needn't enter them
there. A server that doesn't take this ignores it, and calls upload the same. Turn
it off with **Send system details**.

If OpenMHz can't be reached, the plugin tries the call again after 10 seconds,
1 minute, 5 minutes and 15 minutes, and shows how many calls are waiting.
Calls still waiting when recording stops are kept, and sent when it starts
again. OpenMHz refusing a call (a wrong API key, an unknown system) isn't
retried: the call is marked failed and the log says why. Calls on talkgroups
your OpenMHz system ignores are marked declined.

## Health reports

Every 5 minutes, at a random point of its own, each system with an API key sends
a server of your own (never OpenMHz.com) a
[node health report](https://github.com/TrunkRecorder/trunk-recorder-pro/blob/main/docs/api/node-health.md):
how long it was decoding the control channel, the calls announced and why any
weren't recorded, the voice frames lost, its radios' dropped samples and
clipping, and how far off the computer's clock is. Trunk Server Pro shows it on
the feed's page, and can tell a recorder that's up but quiet from one that's down.

Totals only: no talkgroups, radio IDs, aliases or audio. Site and radio names are
sent as you named them. A site with an API key of its own is reported with that key
alone. Reports go on a thread of their own, so uploads never wait on them, and one
that fails is carried by the next.

## Transcripts

If another plugin transcribes your calls ([Transcribe](https://github.com/TrunkRecorder/trunk-plugin-transcribe), or
[Whisper](https://github.com/connorjfarrell/trunk-plugin-whisper)), a server of your own (never OpenMHz.com) is sent
what it heard in each call this plugin uploaded: the text, its language and model, and when in the call each part was
said. Trunk Server Pro shows it under the call, and uses it for search and keyword alerts. This plugin transcribes
nothing itself.

A call isn't held back for its transcript, which comes some seconds or minutes later and follows on its own. A
transcript of a call that wasn't uploaded (another talkgroup, too short) isn't sent. If the server can't be reached,
transcripts wait and are tried again, and those still waiting when recording stops are sent next time.

## Sites

In Trunk Recorder Pro a system can have several sites, and a call heard on
more than one is saved once, from the site that heard it best. With one
OpenMHz system for all of them there is nothing to set. If a site has an
OpenMHz system of its own (as when each was a system in Trunk Recorder), give
it its **API key** (and **Name on OpenMHz**, if not the site's name) in the
site's row on the system's card in Setup. Every call it heard goes there,
whichever site's copy was kept; a call two such sites heard goes to both, and
one only the system's other sites heard goes to the system's. **Sites** on the
card turns the plugin off for a site.

## Coming from Trunk Recorder

Trunk Recorder's settings map across: `uploadServer` is **Upload server**, and
each system's `apiKey` and `openmhzSystemId` are **API key** and **Name on
OpenMHz**. Trunk Recorder systems that are sites of one system (`multiSite`)
are one system here: give each site that has its own OpenMHz system its API
key in its row on the system's card.

## Building

```sh
cargo build --release
trunk-pro plugin run ./target/release/openmhz ~/TrunkRecorderPro --settings examples/settings.json
```

## License

GPL-3.0-or-later, like Trunk Recorder.
