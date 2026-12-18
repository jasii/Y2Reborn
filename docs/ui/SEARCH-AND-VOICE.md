# Search on the Y2

## Current controls

Select Search on Home or assign **Open Search** to a button in Customize → Buttons.
The shortcut uses the screen where it was pressed. Opening a new search on Home
resets the filter to All. Editing an existing search keeps the filter.

| Starting point | Scope |
| --- | --- |
| Home | Local music, playlists, audiobooks and video, plus available services below |
| Music, Audiobooks and Playlists | Local library |
| Videos | Local video titles |
| Navidrome and Audiobookshelf | The app's existing search, including its downloaded content when offline |
| Plex and Jellyfin | The active server and profile in the selected app. Filter can narrow to a library or switch sources |
| Immich | Album names. Load the album list and match on the Y2 |
| SUB/WAVE | Saved station names |
| Radio | Internet station search. Home matches only stations already loaded |

The shortcut also works on detail screens. Apps without a Search row can be
searched using the shortcut. No default button assignment changed.

## Search controls and voice review

Search puts the controls above the letters. When the capture device and
recognizer are available, a fresh search starts on **Mic**. Otherwise the
keyboard opens for typing.
Tap Back to exit, Select to speak, or Play/Pause to move down to Q.
The microphone stays off until you select it. A prefilled search opens
on **Search**. Previous and Next wrap between the ends of the row.

Back moves up while typing and exits from the controls. Hold Back to
cancel from any letter. **Clear** erases the query and returns to Q.
Turn the wheel to browse live results, choose **Search** or hold Select
to submit. Back from the results returns to the query.

Speak when Listening appears. A pause of about 700 ms ends the phrase.
Select ends it manually, Back cancels and capture stops at five seconds.
Local songs and books pause during capture and resume in place if the
same stream and output remain available. Stop FM or video first.

In unified search, **Searching…** means a service is still answering the
current query. Browse matches as they arrive. **No Matches** means the
search finished without a match. If a service reports an error, the page
shows **Search Incomplete** or **Partial results**. Submit the same search
again to retry failed requests.

The review shows the phrase that will be submitted, up to 40 characters.
Play/Pause switches between a catalog match and your words when they differ.
Use Previous or Next to choose an action, then press Select.

- **Search** starts the displayed search immediately and is selected by default.
- **Edit** opens the keyboard on backspace. Hold Select to submit corrections.
- **Retry** starts a new recording.

Back dismisses the review and keeps the previous query.
Voice edits bypass live network search until submission. Recognition runs
on the player and submitted text uses the same providers as a typed query.
The recognizer never posts audio. Search availability offline still depends
on the selected service, its cache and downloaded media.

Voice is limited to search keyboards. Suggestions use the current search
scope, published service catalogs and names already on the player. Searches
restricted to a particular Plex or Jellyfin library use the transcript only.
Radio directory searches also use only the transcript. The helper preloads
on opening search. Audio capture begins only on Mic or Retry. The model expires after
30 seconds idle. Sleep, shutdown, low memory or a microphone diagnostic can
release it sooner. Starting the helper requires 208 MiB available memory,
with a 64 MiB reserve once loaded. Memory checks run once per second in search
or while the helper is resident.

## Signal test

Open **Settings → System → About**, press Select seven times on **Version**,
then open **Diagnostics → Microphone**. Pause playback and stop FM first.
Select **Start Test**, stay quiet for about two seconds, then speak when
prompted. The test compares the two levels over five seconds. Stop Test,
Back and sleep cancel capture. No audio file is written. This test works
without a speech model.

## Firmware requirements

- The kernel must expose a unique `Y2 Mic Capture` ALSA input at 48 kHz,
  stereo, S16_LE. The app discovers it by name and never falls back to FM.
  A system-only update cannot add this input to an older kernel.
- Include `/usr/bin/arecord` and the speech bundle below. Normal builds
  detect these at runtime. Missing voice support leaves typed search available.
- The tested Mic 5 boot image has SHA-256
  `ca2f93ff63ef1cf6b5a553f651826e129ce3453d9ea395c1dee2c6e44843cb18`.
  On the test Y2, left and right RMS rose from 4 to 215 and 209. Speech
  was intelligible on both channels. Four threads took about 1.7 seconds
  per warm decode and peaked at 129 MiB. Cold model loading added 4.6 seconds.

## Release integration

Y2Reborn CI checks the app and asks Y2Linux to produce the firmware.
Neither repository includes model weights. As of jasii/Y2Linux
`627c1643`, the release build lacks the microphone route and the speech
packaging step. A passing Reborn build alone does not enable voice input.
The firmware builder needs to include the kernel changes, fetch and verify
the pinned dependencies below, and stage them before creating the system
image. The player never downloads the model at runtime.

## Packaging offline English recognition

Use the [ARM hard-float shared SDK](https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-linux-arm-gnueabihf-shared.tar.bz2)
(SHA-256 `ee9d6eb4ed7c07992b03870181d41c7f488c6eef956810578c8746c8a464a8e8`)
and [English Moonshine Tiny](https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-moonshine-tiny-en-quantized-2026-02-27.tar.bz2)
(SHA-256 `9ec31b342d8fa3240c3b81b8f82e1cf7e3ac467c93ca5a999b741d5887164f8d`).
Extract as sdk/ and model/. Place the [matching header](https://raw.githubusercontent.com/k2-fsa/sherpa-onnx/v2.0.4/sherpa-onnx/c-api/c-api.h)
in include/sherpa-onnx/c-api/.

Prepare a speech assets directory with the following files.

- From the model, copy `encoder_model.ort`, `decoder_model_merged.ort`,
  `tokens.txt` and the license as `LICENSE`.
- From the SDK, copy `libonnxruntime.so` and `libsherpa-onnx-c-api.so`.
  Keep the system ALSA library. Include the matching sherpa-onnx and ONNX
  Runtime licenses as `LICENSE-sherpa` and `LICENSE-onnx`, plus
  `ThirdPartyNotices.txt`.

Run this step against the staging directory before generating the root image.

```sh
sh tools/build/stage-voice.sh include speech-assets image-root
```

The script uses `arm-linux-gnueabihf-gcc` by default. Set `VOICE_CC` to
override the compiler. It installs the helper, CPU configuration, model,
libraries and notices in `/usr/lib/y2-speech`. The helper accepts the
`serve` command and reads padded five-second frames of 16 kHz mono PCM
from a private pipe. Check voice search with a first and a repeat query,
then verify Back, sleep, a low-memory condition and switching back to FM.

## Developer builds

Leave `Y2_MIC_DIAGNOSTIC` unset for normal builds. For engineering work,
export `Y2_MIC_DIAGNOSTIC=1` before building **both** Reborn and the
speech bundle. The same Diagnostics page then offers digital loopback,
route readback, channel playback, transcription and two- or four-thread
benchmarks. The developer helper also accepts `quick`, `2` and `4`.
The digital check needs the additional kernel test input. Clips stay in
memory until discarded, leaving the test or sleeping.
