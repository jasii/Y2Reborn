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

Search puts the controls above the letters. With the Mic 11 system image
and the Mic 5 kernel, a fresh search starts on **Mic** when available.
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

### Hardware baseline

Mic 8 decoded the same five seconds in 2,078 / 2,009 / 2,012 ms with two
threads and 1,732 / 1,714 / 1,684 ms with four. Engine creation took 4,573
and 4,619 ms, with peak helper RSS of 128 and 129 MiB respectively. Both
benchmarks kept all five seconds. The separate quick test suggested The Bird
and the Bee from “The burden to be” in 2.8 seconds after capture.

Mic 9 uses four threads, explicit Moonshine model selection and the optimized
ORT files. Disabling graph optimization showed no startup advantage on the
emulator. The search helper disables thread spinning and reuses one engine
with a fresh stream per phrase. It accepts fixed 160,000-byte padded frames
on stdin and flushes one UTF-8 line per result. Only the detected interval
is decoded. Measure the first and second phrases on real hardware separately.

## Y2Linux microphone investigation

The audio sources in jasii.32 and upstream 7aef347e match the local platform
checkout at 133fb2e. The existing Linux image has `arecord` and `amixer`, but
the sound card exposes only one recording source.

- [Sound card](https://github.com/jasii/Y2Linux/blob/627c16431eaba11cc8d250372afb1048199741d9/kernel/audio/y2-cs43131.c#L207-L246)
  has two playback links and one FM capture link. Leave FM at `hw:0,2`.
- [Audio front end](https://github.com/jasii/Y2Linux/blob/627c16431eaba11cc8d250372afb1048199741d9/kernel/audio/mt6582-afe.c#L282-L390)
  sets up the tuner input, 48 kHz stereo, AWB capture buffer and IRQ2.
  The driver has one capture substream and reads the AWB cursor for every
  capture. Opening this device with a resampler will still record FM.
- [Board description](https://github.com/jasii/Y2Linux/blob/627c16431eaba11cc8d250372afb1048199741d9/kernel/dts/innioasis-y2.dts)
  connects the output DAC and amplifier. The MT6323 auxiliary ADC used for
  battery and temperature measurements is separate from audio capture.

### Android evidence

Inspected the local `rom_y2.zip` system image with build display ID
`Y2-v1.0.0`. Its `/system/etc/audio_policy.conf` includes
`AUDIO_DEVICE_IN_BUILTIN_MIC` in the attached inputs. The primary input offers
PCM16 mono/stereo at 8, 16, 32, 44.1 and 48 kHz. These are client formats.

For reproducibility, the SHA-256 of `/system/lib/libaudio.primary.default.so` is
`409430ce670538326110f8f991ead095b0c16df1274fab2e14a8988b69cc4304`.
In this build, `AudioMTKStreamInManager::Do_input_start` calls
`I2SAdcInSet` and `getMemVULSamplerate`. The latter (0x6fafc) selects
48 kHz by default and 32 kHz when feature 1 is enabled.
`IsAudioSupportFeature` (0x30f70) reads `persist.af.feature.dmic` with
default 0 for feature 1. Neither build.prop nor the boot ramdisk supplied an
override. A runtime property or board revision could change this. Check the
property on Android if available and compare the active audio routing before,
during and after recording with headphones unplugged. Confirm input pins,
mic bias, gain, clock sequence, memory interface and active channel before
writing any codec registers. Do not assume the exact PMIC input from the SoC.

### Linux diagnostic status

The companion jasii/Y2Linux checkout now has a default-off
`CONFIG_SND_SOC_Y2_MIC_TEST` option and a four-second signal test at
`tools/audio/y2-mic-check --record`. See its `docs/knowledge/y2-microphone.md`.
The initial experimental route used the analog ADC input with the FM
AWB capture buffer. Only one capture stream may own IRQ2 at a time.
Stock jasii.32 images do not include it.

On a physical Y2, Mic 2 completed the five-second test but reported zero
rounded, DC-removed RMS on both channels during quiet and speech. This
confirms PCM delivery only. The presence and routing of a usable microphone
remain unverified.

Mic 3 uses the same input settings. Open Settings → System → Microphone Test
with playback and FM stopped and headphones unplugged. After about a second
the app reads the audio controller’s state once during capture. A mismatch
identifies the first register whose masked fields differ from the final
programmed values. A match cannot verify external wiring, actual clock signals
or whether this board uses that input. Readback unavailable can indicate
a mismatched kernel. When both RMS values for a channel round to zero,
the display gives its raw minimum and maximum across the measurement windows.
An all-zero result excludes a constant nonzero offset in those windows.
No audio is retained. On hardware, Mic 3 reported matching registers and
literal zeros in both measurement windows on both channels.

Mic 4 switches the microphone input to the Android recording path (VUL).
Run Digital Check on the same page for a separate two-second control using
the chip's internal signal generator. This uses the same digital input pair
and VUL buffer without opening the analog microphone or routing audio to the
speaker. Record both RMS numbers and the route status, then select Start Mic
Test. A nonzero control with a silent microphone points upstream of the
digital connection. A silent control calls for checking the generator,
interconnect, clock and DMA path before drawing conclusions about the mic.
On the test Y2 the Mic 4 digital control returned 181 RMS on both channels.
The microphone still delivered literal zeros with matching registers.
Neither check confirms intelligibility.

Mic 5 is a kernel-only follow-up for the Mic 4 app. The menu still reads
Mic 4. The previous route omitted the PMIC digital interface initialized
by AudioPlatformDevice::AnalogOpen before AudioMachineDevice::AnalogOpen.
The diagnostic kernel now enables the PMIC audio clock and 48 kHz uplink,
checks the interface and the control-change acknowledgement, and restores
the saved fields on shutdown.

### Mic 5 hardware result

On 2026-12-17 one Y2 running the Mic 5 kernel and Mic 4 app reported
“Route registers match” and “Signal increased” during the five-second test.
The left channel rose from 4 to 215 RMS counts and the right from 4 to 209
between the quiet and speech windows. Both exceeded the screening threshold.
Keep this 48 kHz stereo S16_LE configuration as the baseline. The test
retained no audio, so intelligibility and channel phase remain unverified.
Before choosing a mono channel or averaging the pair, compare each channel
with a short, user-initiated playback test and check for cancellation.

Working BOOTIMG SHA-256
`ca2f93ff63ef1cf6b5a553f651826e129ce3453d9ea395c1dee2c6e44843cb18`.

### Mic 6 voice review

Keep the Mic 5 kernel and update only ANDROID. Select This Player, pause
media, stop FM and use the speaker or wired headphones. In Settings → System
→ Microphone Test, choose Record Voice and speak a short search phrase for
five seconds. Compare Play Left and Play Right for clarity, hiss and distortion.
Each plays one capture channel through both outputs with the same gain.
Back or screen sleep discards the clip. Audio stays in memory on the player.

### Mic 7 offline English transcription

The tester reported clear, intelligible speech on both Mic 6 channels. On
the same kernel, choose Record Voice → Transcribe Offline. Try the same clip
twice with Wi-Fi off. Compare a simple phrase with names from the library.
Report the exact words, transcript, seconds and peak MiB. Each run starts
a fresh process. A second run may benefit from Linux's file cache. The timer
includes loading and decoding, excluding recording. Peak RSS covers only the
helper. Cancel, leaving the diagnostic or sleeping stops the helper.
Transcripts stay in the diagnostic and never initiate a search.

The test takes the left channel at 48 kHz, removes DC, applies bounded gain
and low-pass filters before decimating to 16 kHz. The helper receives five
seconds of mono PCM16 on stdin. Stdout carries peak KiB then UTF-8 text.
The helper uses two CPU threads. Only the diagnostic image packages it.

#### Mic 7 hardware results

| Spoken phrase | Displayed transcript | Elapsed | Helper peak RSS |
| --- | --- | --- | --- |
| the bird and the bee | The burden to be. | 7.6 s | 129 MiB |
| hello how are you doing today? lets party | Hello, how are you doing today? Lets party. | 7.3 s | 129 MiB |

Repeating the second recording took 7.3 s again. Each invocation recreated
the engine and decoded all five seconds. To measure the benefit of reuse,
time model initialization separately and decode the same audio twice with
one engine and independent streams. Compare with silence trimmed, checking
for missing syllables. Keep the artist example as a search matching test.

### Mic 8 comparison on one recording

Open Navidrome → Artists while connected once to populate artist names.
Pause playback, stop FM and turn off Wi-Fi. Under Settings → System →
Microphone Test choose **Voice Search Test** and speak for up to five seconds.
Model initialization starts alongside capture. The headline time measures the
wait after capture through display preparation, including catalog matching.
For manual capture use **Record Voice** and **Transcribe Offline**. This starts
the model after recording. Scroll the result and press Select on any line to
return to the same clip.

Run **Benchmark 2 Threads** and **Benchmark 4 Threads** on that clip. Each
starts its own helper and reports its total time and peak RSS. Within each run
compare the individual times in milliseconds.

- Load measures creation of the recognizer.
- First decodes the trimmed input on a new engine.
- Repeat decodes the same input with a new stream on that engine.
- Full decodes all five seconds on the same engine. Check any differing text
  for dropped words. A silent input skips inference.

The detector uses mean absolute deviation within 20 ms windows, requires
two consecutive active windows and keeps up to 240 ms of context on each
side. The diagnostic holds the display awake during these bounded runs.
Leaving the test, explicit sleep and shutdown discard the clip.

Only a suggestion is displayed. The preview considers the first 10,000 local
tracks, up to 500 published Navidrome pages and up to 100 published pages per
visible Audiobookshelf library list and sort, with a combined 40,000-name
limit. Service reads use account keys and read-only connections. Missing or
busy caches may leave out names. Exact text takes priority over approximate
English sound keys. The preview never submits the phrase or starts playback.

#### Building the diagnostic

Build Reborn with `Y2_MIC_DIAGNOSTIC=1`. For the system image use the
[ARM hard-float shared SDK](https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.4/sherpa-onnx-v2.0.4-linux-arm-gnueabihf-shared.tar.bz2)
(SHA-256 `ee9d6eb4ed7c07992b03870181d41c7f488c6eef956810578c8746c8a464a8e8`)
and [English Moonshine Tiny](https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-moonshine-tiny-en-quantized-2026-02-27.tar.bz2)
(SHA-256 `9ec31b342d8fa3240c3b81b8f82e1cf7e3ac467c93ca5a999b741d5887164f8d`).
Extract as sdk/ and model/. Place the [matching header](https://raw.githubusercontent.com/k2-fsa/sherpa-onnx/v2.0.4/sherpa-onnx/c-api/c-api.h)
in include/sherpa-onnx/c-api/. Build outside the normal release package.

```sh
arm-linux-gnueabihf-gcc -Wall -Wextra -Werror -O2 -Iinclude tools/dev/mic-transcribe.c \
  -Lsdk/lib -Wl,--allow-shlib-undefined -Wl,-rpath,'$ORIGIN' -lsherpa-onnx-c-api -o transcribe
```

Install transcribe (0755), sdk/lib/libonnxruntime.so, sdk/lib/libsherpa-onnx-c-api.so,
model/encoder_model.ort, model/decoder_model_merged.ort, model/tokens.txt and
`tools/dev/mic-cpu.conf` as `cpu.conf`, and the model, sherpa-onnx and
ONNX Runtime 1.28.2 licenses and notices together in
`/usr/lib/y2-speech`. Keep the system ALSA library. Test with the bundled
24 kHz example converted to 16 kHz mono S16_LE and padded to five seconds.
Pass `serve` for search or `quick`, `2` or `4` for diagnostics. The Mic 8 header line gives
peak KiB, load ms, audio ms and first, repeat and full decode ms. Three
transcript lines follow, with empty lines for skipped passes.
Under qemu-arm emulate ARM /proc/cpuinfo and four cores in sysfs as well as
selecting cortex-a7. Host x86 topology caused a CPU detection crash in emulation.

### Remaining hardware checks

1. Compare Android routing on the test unit with the analog mic hypothesis.
   Verify existing PCM numbers stay stable and the new `Y2 Mic Capture`
   device can be discovered by name.
2. Check that simultaneous FM and mic opens return `EBUSY`.
   Release FM capture before voice input and restore it
   on exit. Exercise failed open, close, suspend and resume. Mic bias and
   clocks must turn off on all exit paths without stopping playback clocks.
3. Boot a test kernel with matching device tree and verify the new capture
   device with `arecord -l`. Test at its native rate first, then convert the
   verified speech channel to mono PCM16 at 16 kHz for the recognizer.
   Check for dropped first syllables, DC offset, clipping and silent channels.
   Compare FM, speaker and headphone playback before and after repeated
   recordings. A Reborn-only update cannot add the missing kernel route.

## Original voice input design notes

[Classy's December beta](https://github.com/ClassyPlayer/Classy/releases/tag/20261213-beta)
uses an optional English Moonshine Tiny model on Android. The 44 MB download
doesn't establish the memory cost of decoding on Linux.
[Sherpa-ONNX supports 32-bit ARM Linux](https://k2-fsa.github.io/sherpa/onnx/install/arm-embedded-linux.html).
Verify the player ABI, runtime operators and model files together before packaging.

1. **Prove microphone capture on Y2Linux.** With the user's permission on a test
   player, inspect `arecord -l` and `amixer -c 0 contents`. Identify the built-in
   microphone route. Reborn's FM capture device is not proof of a working mic.
   Record a short known phrase to RAM, listen back, then discard it. Check silence,
   speaker bleed, clipping and recovery of mixer settings with and without headphones.
2. **Benchmark separately from the UI.** Feed the same mono 16 kHz samples to an
   ARM helper using the quantized encoder, merged decoder and tokens. Compare cold
   and warm release-to-text time, peak resident memory and playback underruns with
   music playing, including Bluetooth output. Test names, numbers and accented
   titles. Repeat in airplane mode. Do not keep a model resident until measured.
3. **Make voice optional.** Keep Open Search available. Offer a separate hold
   binding only with a verified microphone and installed model. Give a light
   haptic signal when ready. Release, Back, timeout, shutdown or losing input
   ownership must end capture. Keep raw audio in memory and out of logs. Restore
   playback volume on every exit. Leave the sleep timer controls intact.
4. **Reuse the active search.** Capture the destination and account at button
   down. Discard late replies after navigation or an account change. On release,
   fill the editable field. Let the user confirm before a transcript goes to
   online search providers. In particular, don't send partial speech hypotheses
   through the live typed-search handler. Never send audio to a server.
5. **Start with results.** Highlight the best match and let Select open it.
   Keep the keyboard available for corrections. Evaluate automatic playback only
   after measuring ambiguous matches across services and duplicate downloads.
   Keep screen-off activation disabled until accidental activation and button
   conflicts have been tested on hardware.
