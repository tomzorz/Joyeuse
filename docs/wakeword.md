# Wake Words

Encore can listen for wake words on the speaker itself and stream the microphones to Home Assistant only for the turn that follows. This page covers the models, how detection works, and how to check it. The settings are under `[wakeword]` in the [configuration reference](config-reference.md).

## How detection works

The capture pipeline delivers the DSP's beamformed far-field stream at 16 kHz. Every 80 ms the [openWakeWord](https://github.com/dscripka/openWakeWord) pipeline runs on it through [tract](https://github.com/sonos/tract), a pure-Rust ONNX runtime:

```
last 1760 samples  ──► melspectrogram.onnx  ──► 8 mel rows (each value x/10 + 2)
last 76 mel rows   ──► embedding_model.onnx ──► one 96-value embedding
last 16 embeddings ──► <word>.onnx, per word ──► score 0..1
```

The two feature models are shared, so each extra word adds only its small classifier. `wakeword/oww.rs` follows openWakeWord's Python `AudioFeatures` and `Model.predict` step by step, and a reference test checks that it scores the same (below).

A word counts when its score reaches its `threshold`, and then not again for `refractory_ms`. The speaker sends Home Assistant a `detection` event with the word's name and a `run-pipeline` event that starts at speech-to-text (using the word's `pipeline` if one is set), streams the microphones, and closes them again when Home Assistant sends the transcript or an error.

### "Hey Cortana" and the DSP

The DSP firmware has its own "Hey Cortana" detector: a classical filterbank and template matcher that raises `TRIGGER_FOUND`. On the stock speaker it was only the first stage. The `cortana` program re-checked every trigger with Microsoft's keyword spotter and a `heycortana_en-US.table` model, and the cloud checked once more. On its own the DSP's detector triggers too easily.

A word with `dsp_gate = true` uses it as a first stage again: it counts only when the DSP's trigger and the word's model hit arrive within `gate_window_ms` of each other, in either order. This needs a "hey cortana" model and turns DSP event polling on (see the [DSP reference](dsp-reference.md)).

## Models

Put the files in `/lsync/encore/wakewords/` (a word's `model` may also be an absolute path):

| File | What it is | Where to get it |
|------|------------|-----------------|
| `melspectrogram.onnx` | openWakeWord's melspectrogram front end | openWakeWord's [v0.5.1 release assets](https://github.com/dscripka/openWakeWord/releases/tag/v0.5.1), Apache-2.0 |
| `embedding_model.onnx` | Google's speech embedding model as openWakeWord packages it | the same release, Apache-2.0 |
| `<word>.onnx` | one classifier per wake word, input `[1, 16, 96]` | trained with openWakeWord, see below |

Copy them over SSH. The speaker runs Dropbear, so `scp` does not work; pipe through `cat`:

```bash
cat hey_cortana.onnx | ssh root@<device-ip> 'mkdir -p /lsync/encore/wakewords && cat > /lsync/encore/wakewords/hey_cortana.onnx'
```

If a configured model is missing or fails to load, the log says which file, and only the voice button starts a turn.

### Training a word

openWakeWord trains a classifier from synthetic speech: its `notebooks/automatic_model_training.ipynb`, or `openwakeword/train.py` with a YAML config, generates thousands of spoken samples of the phrase with Piper, mixes them with background audio and room reverb, and trains against large sets of negative audio. A GPU makes the sample generation practical. Export to ONNX; the TFLite step is not needed.

Licensing: openWakeWord's code and the two feature models are Apache-2.0, but its pre-trained word models are CC BY-NC-SA 4.0, because their negative training data has unknown or restrictive licences. A model trained the standard way with the same data inherits that caveat, which is why Encore ships no word models.

## Tuning

Each model hit is logged with its score (`VoiceSession: model hit 'hey_mycroft' (score 0.81)`), and so is each DSP trigger. Synthetic training only approximates real rooms, so watch the log while speaking from where you usually stand, and while music or TV plays, and move `threshold` until misses and false wakes balance. A DSP-gated word can use a lower threshold than a word that listens alone, since the DSP's trigger already filters.

## Checking the port against openWakeWord

`scores_match_openwakeword_python` in `wakeword/oww.rs` replays recordings through the Rust pipeline and compares every hop with scores from openWakeWord's own `Model.predict`. It needs a folder that is not in the repository: the two feature models, each word's model, and a `cases.txt` with one line per recording, `<word> <audio.pcm> <expected.txt>`, where the audio is raw 16 kHz s16le and the expected file holds one Python score per 80 ms hop. Point `ENCORE_OWW_FIXTURES` at the folder:

```bash
ENCORE_OWW_FIXTURES=/path/to/fixtures cargo test -p encore-firmware scores_match_openwakeword_python -- --nocapture
```

Without the variable the test skips. Python starts from random noise and a shorter first window, so the comparison begins at hop 27, once every buffer holds the same audio in both.
