# Wake Words

Joyeuse can listen for wake words on the speaker itself and stream the microphones to Home Assistant only for the turn that follows. This page covers the models, how detection works, and how to check it. The settings are under `[wakeword]` in the [configuration reference](config-reference.md).

## How detection works

The capture pipeline delivers the DSP's beamformed far-field stream at 16 kHz. Every 80 ms the [openWakeWord](https://github.com/dscripka/openWakeWord) pipeline runs on it through [tract](https://github.com/sonos/tract), a pure-Rust ONNX runtime:

```
last 1760 samples  ──► melspectrogram.onnx  ──► 8 mel rows (each value x/10 + 2)
last 76 mel rows   ──► embedding_model.onnx ──► one 96-value embedding
last 16 embeddings ──► <word>.onnx, per word ──► score 0..1
```

The two feature models are shared, so each extra word adds only its small classifier. `wakeword/oww.rs` follows openWakeWord's Python `AudioFeatures` and `Model.predict` step by step, and a reference test checks that it scores the same (below).

The embedding model is the expensive step: 91 ms for one embedding on the Invoke's Cortex-A7, more than the 80 ms hop it covers. It is convolutional along time with a stride of 8 mel rows, one hop, so Joyeuse runs it once every 6 hops on 116 rows and gets the 6 embeddings separate runs would give, at about 25 ms per hop. A word is therefore heard up to 480 ms later than it would be hop by hop. Detection runs on a thread of its own at a lower priority, fed 80 ms blocks through a queue of about 1.3 s that drops audio rather than grow, so it can never hold up the rest of the firmware. Every 30 s it logs its cost (`Wake word: inference took 37% of real time over 30 s (slowest block 185 ms), 0.0 s of audio dropped`) and the time per stage; 37% of one core is what the Invoke measures.

A word counts when its score reaches its `threshold`, and then not again for `refractory_ms`. The speaker sends Home Assistant a `detection` event with the word's name and a `run-pipeline` event that starts at speech-to-text (using the word's `pipeline` if one is set), streams the microphones, and closes them again when Home Assistant sends the transcript or an error.

### "Hey Cortana" and the DSP

The DSP firmware has its own "Hey Cortana" detector: a classical filterbank and template matcher that raises `TRIGGER_FOUND`. On the stock speaker it was only the first stage. The `cortana` program re-checked every trigger with Microsoft's keyword spotter and a `heycortana_en-US.table` model, and the cloud checked once more. On its own the DSP's detector triggers too easily.

A word with `dsp_gate = true` uses it as a first stage again: it counts only when the DSP's trigger and the word's model hit arrive within `gate_window_ms` of each other, in either order. This needs a "hey cortana" model and turns DSP event polling on (see the [DSP reference](dsp-reference.md)).

**Not working yet:** under Joyeuse the DSP reports no trigger, nor any other event, so a gated word never fires. The stock `cortana` program probably arms the DSP's detector first; command `0x0B` ("set listening state") is the likely switch, but the states it takes are unknown. Leave `dsp_gate` off until that is worked out.

## Models

Put the files in `/lsync/joyeuse/wakewords/` (a word's `model` may also be an absolute path):

| File | What it is | Where to get it |
|------|------------|-----------------|
| `melspectrogram.onnx` | openWakeWord's melspectrogram front end | openWakeWord's [v0.5.1 release assets](https://github.com/dscripka/openWakeWord/releases/tag/v0.5.1), Apache-2.0 |
| `embedding_model.onnx` | Google's speech embedding model as openWakeWord packages it | the same release, Apache-2.0 |
| `<word>.onnx` | one classifier per wake word, input `[1, 16, 96]` | trained with openWakeWord, see below |

Copy them over SSH. The speaker runs Dropbear, so `scp` does not work; pipe through `cat`:

```bash
cat hey_cortana.onnx | ssh root@<device-ip> 'mkdir -p /lsync/joyeuse/wakewords && cat > /lsync/joyeuse/wakewords/hey_cortana.onnx'
```

If a configured model is missing or fails to load, the log says which file, and only the voice button starts a turn.

### Training a word

openWakeWord trains a classifier from synthetic speech: its `notebooks/automatic_model_training.ipynb`, or `openwakeword/train.py` with a YAML config, generates thousands of spoken samples of the phrase with Piper, mixes them with background audio and room reverb, and trains against large sets of negative audio. A GPU makes the sample generation practical. Export to ONNX; the TFLite step is not needed.

Licensing: openWakeWord's code and the two feature models are Apache-2.0, but its pre-trained word models are CC BY-NC-SA 4.0, because their negative training data has unknown or restrictive licences. A model trained the standard way with the same data inherits that caveat, which is why Joyeuse ships no word models.

## Tuning

Each model hit is logged with its score (`VoiceSession: model hit 'hey_mycroft' (score 0.81)`), and so is each DSP trigger. Synthetic training only approximates real rooms, so watch the log while speaking from where you usually stand, and while music or TV plays, and move `threshold` until misses and false wakes balance. A DSP-gated word can use a lower threshold than a word that listens alone, since the DSP's trigger already filters.

### Recording what the detector hears

A word that scores well on a PC microphone can still miss on the speaker, because the detector hears the DSP's processed beam, not the raw room. To train on that channel, ask the firmware for a recording: writing a number of seconds (1 to 300) to `/run/joyeuse_wakeword_record` starts one within a second, and when it is done the audio lands in `/run/joyeuse_wakeword.wav` as 16 kHz mono 16-bit PCM, exactly the samples the models scored. The detector does the recording, so it works only while at least one wake word is configured and loaded, and it pauses while a voice session streams to Home Assistant (a recording that spans sessions has the gaps cut out, not filled with silence).

```bash
ssh root@<device-ip> 'echo 60 > /run/joyeuse_wakeword_record'
# speak for a minute, then:
ssh root@<device-ip> 'cat /run/joyeuse_wakeword.wav' > speaker.wav
```

The trigger is a file on purpose: the web API has no login, and recording a room's microphone should take root on the speaker. `/run` is a tmpfs, so a recording does not survive a reboot, and a new one replaces the last.

## Checking the port against openWakeWord

`scores_match_openwakeword_python` in `wakeword/oww.rs` replays recordings through the Rust pipeline and compares every hop with scores from openWakeWord's own `Model.predict`. It needs a folder that is not in the repository: the two feature models, each word's model, and a `cases.txt` with one line per recording, `<word> <audio.pcm> <expected.txt>`, where the audio is raw 16 kHz s16le and the expected file holds one Python score per 80 ms hop. Point `JOYEUSE_OWW_FIXTURES` at the folder:

```bash
JOYEUSE_OWW_FIXTURES=/path/to/fixtures cargo test -p joyeuse-firmware scores_match_openwakeword_python -- --nocapture
```

Without the variable the test skips. Python starts from random noise and a shorter first window, so the comparison begins at hop 27, once every buffer holds the same audio in both.
