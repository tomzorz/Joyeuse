//! openWakeWord inference with tract.
//!
//! Reproduces the streaming path of openWakeWord's Python `AudioFeatures`
//! (`utils.py`) and `Model.predict` (`model.py`) step by step, so its models score
//! here as they do in Python:
//!
//! ```text
//!   every 80 ms (1280 samples, int16 values as f32, not normalised):
//!   last 1760 samples ──► melspectrogram.onnx ──► 8 rows × 32 bins, each x/10 + 2
//!   last 76 mel rows  ──► embedding_model.onnx ──► one embedding of 96 values
//!   last 16 embeddings ──► <word>.onnx (one per wake word) ──► score 0..1
//! ```
//!
//! The melspectrogram model clamps to its own input's maximum minus 80 dB, so the
//! 1760-sample window has to match Python's for the scores to match.

use super::{Detection, WakeWordDetector};
use anyhow::{ensure, Context, Result};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tract_onnx::prelude::*;

/// 80 ms at 16 kHz: one prediction per hop.
const HOP: usize = 1280;
/// The hop plus three 10 ms mel frames of context (`utils.py`: `n_samples + 160*3`).
const MEL_WINDOW: usize = HOP + 480;
const MEL_BINS: usize = 32;
/// Mel rows one embedding spans (about 0.78 s).
const EMBEDDING_MEL_ROWS: usize = 76;
const EMBEDDING_SIZE: usize = 96;
/// Embeddings one prediction reads: the classifiers' fixed input (about 1.98 s).
const PREDICTION_EMBEDDINGS: usize = 16;
/// `model.py` forces the first predictions to 0 while the buffers fill.
const WARMUP_PREDICTIONS: usize = 5;
/// Seconds of noise the embedding buffer starts with, as in `utils.py`.
const NOISE_SECONDS: usize = 4;

type Plan = Arc<TypedRunnableModel>;

/// One wake word: its classifier and the score at which it counts.
pub struct OwwWord {
    pub name: String,
    pub model: PathBuf,
    pub threshold: f32,
}

struct Classifier {
    name: String,
    threshold: f32,
    plan: Plan,
}

/// The feature buffers the classifiers read, in arrival order.
#[derive(Clone)]
struct Features {
    /// Last `MEL_WINDOW` samples.
    audio: VecDeque<f32>,
    /// Last `EMBEDDING_MEL_ROWS` scaled mel rows.
    mel: VecDeque<[f32; MEL_BINS]>,
    /// Last `PREDICTION_EMBEDDINGS` embeddings.
    embeddings: VecDeque<[f32; EMBEDDING_SIZE]>,
}

/// openWakeWord detector for any number of words sharing one feature pipeline.
pub struct OwwDetector {
    melspectrogram: Plan,
    embedding: Plan,
    classifiers: Vec<Classifier>,
    features: Features,
    /// Feature buffers as they stand after start-up, restored by `reset`.
    initial: Features,
    /// Samples not yet making up a full hop.
    pending: Vec<f32>,
    predictions: usize,
}

impl OwwDetector {
    /// Load openWakeWord's two feature models from `feature_dir` and one classifier per word.
    pub fn load(feature_dir: &Path, words: &[OwwWord]) -> Result<Self> {
        ensure!(!words.is_empty(), "no wake words to load");
        let melspectrogram = load_plan(&feature_dir.join("melspectrogram.onnx"), &[1, MEL_WINDOW])?;
        let embedding = load_plan(
            &feature_dir.join("embedding_model.onnx"),
            &[1, EMBEDDING_MEL_ROWS, MEL_BINS, 1],
        )?;
        let classifiers = words
            .iter()
            .map(|w| {
                Ok(Classifier {
                    name: w.name.clone(),
                    threshold: w.threshold,
                    plan: load_plan(&w.model, &[1, PREDICTION_EMBEDDINGS, EMBEDDING_SIZE])?,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let empty = Features {
            audio: VecDeque::from(vec![0.0; MEL_WINDOW]),
            mel: VecDeque::from(vec![[1.0; MEL_BINS]; EMBEDDING_MEL_ROWS]),
            embeddings: VecDeque::with_capacity(PREDICTION_EMBEDDINGS + 1),
        };
        let mut detector = Self {
            melspectrogram,
            embedding,
            classifiers,
            features: empty.clone(),
            initial: empty,
            pending: Vec::with_capacity(HOP * 2),
            predictions: 0,
        };
        detector.fill_with_noise()?;
        Ok(detector)
    }

    /// Start like `utils.py`: the mel buffer holds ones and the embedding buffer
    /// the embeddings of a few seconds of low noise, so the first predictions have
    /// a full classifier input. Python draws the noise at random; a fixed
    /// generator keeps start-up reproducible.
    fn fill_with_noise(&mut self) -> Result<()> {
        let mut state: u32 = 0x9E37_79B9;
        for _ in 0..NOISE_SECONDS * 16_000 / HOP {
            let hop: Vec<f32> = (0..HOP)
                .map(|_| {
                    // xorshift32, scaled into Python's randint(-1000, 1000).
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    (state % 2000) as f32 - 1000.0
                })
                .collect();
            self.push_features(&hop)?;
        }
        self.features.audio = self.initial.audio.clone();
        self.features.mel = self.initial.mel.clone();
        self.initial = self.features.clone();
        Ok(())
    }

    /// Advance the feature buffers by one hop of audio.
    fn push_features(&mut self, hop: &[f32]) -> Result<()> {
        let f = &mut self.features;
        f.audio.drain(..hop.len());
        f.audio.extend(hop);

        let audio: Vec<f32> = f.audio.iter().copied().collect();
        let mel = run(&self.melspectrogram, &[1, MEL_WINDOW], audio)?;
        ensure!(
            mel.len() % MEL_BINS == 0,
            "melspectrogram gave {} values, not whole rows of {}",
            mel.len(),
            MEL_BINS
        );
        for row in mel.chunks_exact(MEL_BINS) {
            let mut scaled = [0.0; MEL_BINS];
            for (out, x) in scaled.iter_mut().zip(row) {
                *out = x / 10.0 + 2.0;
            }
            push_capped(&mut f.mel, scaled, EMBEDDING_MEL_ROWS);
        }

        let window: Vec<f32> = f.mel.iter().flatten().copied().collect();
        let embedding = run(
            &self.embedding,
            &[1, EMBEDDING_MEL_ROWS, MEL_BINS, 1],
            window,
        )?;
        let embedding: [f32; EMBEDDING_SIZE] =
            embedding.as_slice().try_into().with_context(|| {
                format!(
                    "embedding model gave {} values, not {}",
                    embedding.len(),
                    EMBEDDING_SIZE
                )
            })?;
        push_capped(&mut f.embeddings, embedding, PREDICTION_EMBEDDINGS);
        Ok(())
    }

    /// One prediction per word from the current embeddings.
    fn predict(&mut self) -> Result<Vec<f32>> {
        self.predictions += 1;
        if self.predictions <= WARMUP_PREDICTIONS {
            return Ok(vec![0.0; self.classifiers.len()]);
        }
        let input: Vec<f32> = self.features.embeddings.iter().flatten().copied().collect();
        self.classifiers
            .iter()
            .map(|c| {
                let out = run(
                    &c.plan,
                    &[1, PREDICTION_EMBEDDINGS, EMBEDDING_SIZE],
                    input.clone(),
                )
                .with_context(|| format!("classifier '{}'", c.name))?;
                out.first()
                    .copied()
                    .with_context(|| format!("classifier '{}' gave no score", c.name))
            })
            .collect()
    }

    /// Feed audio and return every hop's scores, one per word in load order.
    pub fn scores(&mut self, samples: &[i16]) -> Result<Vec<Vec<f32>>> {
        self.pending.extend(samples.iter().map(|&s| f32::from(s)));
        let mut out = Vec::new();
        while self.pending.len() >= HOP {
            let hop: Vec<f32> = self.pending.drain(..HOP).collect();
            self.push_features(&hop)?;
            out.push(self.predict()?);
        }
        Ok(out)
    }
}

impl WakeWordDetector for OwwDetector {
    fn feed(&mut self, samples: &[i16]) -> Option<Detection> {
        let hops = match self.scores(samples) {
            Ok(hops) => hops,
            Err(e) => {
                tracing::warn!("Wake word: inference failed: {:#}", e);
                return None;
            }
        };
        // Like model.py for longer input: the best score over the hops, per word.
        let mut best: Option<Detection> = None;
        for scores in hops {
            for (c, &score) in self.classifiers.iter().zip(&scores) {
                if score >= c.threshold && best.as_ref().is_none_or(|b| score > b.score) {
                    best = Some(Detection {
                        name: c.name.clone(),
                        score,
                    });
                }
            }
        }
        best
    }

    fn reset(&mut self) {
        self.features = self.initial.clone();
        self.pending.clear();
        self.predictions = 0;
    }
}

fn load_plan(path: &Path, shape: &[usize]) -> Result<Plan> {
    tract_onnx::onnx()
        .model_for_path(path)
        .and_then(|m| m.with_input_fact(0, f32::fact(shape.to_vec()).into()))
        .and_then(|m| m.into_optimized())
        .and_then(|m| m.into_runnable())
        .with_context(|| format!("loading wake word model {}", path.display()))
}

fn run(plan: &Plan, shape: &[usize], data: Vec<f32>) -> Result<Vec<f32>> {
    let input = Tensor::from_shape(shape, &data)?;
    let out = plan.run(tvec!(input.into()))?;
    Ok(out[0]
        .to_plain_array_view::<f32>()?
        .iter()
        .copied()
        .collect())
}

fn push_capped<T>(buf: &mut VecDeque<T>, item: T, cap: usize) {
    buf.push_back(item);
    while buf.len() > cap {
        buf.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_arithmetic_matches_openwakeword() {
        // frames = (samples - 512) / 160 + 1: the 1760-sample window yields 8 rows,
        // one hop's worth (1280 / 160), so successive hops tile the 10 ms grid.
        assert_eq!((MEL_WINDOW - 512) / 160 + 1, HOP / 160);
        // 76 mel rows span 75 hops of 160 plus one 512 window.
        assert_eq!(75 * 160 + 512, 12_512);
        // 16 embeddings 8 rows apart cover just under 2 s, the training clip length.
        assert_eq!(15 * HOP + 12_512, 31_712);
    }

    #[test]
    fn push_capped_keeps_the_newest() {
        let mut buf = VecDeque::new();
        for i in 0..5 {
            push_capped(&mut buf, i, 3);
        }
        assert_eq!(buf, VecDeque::from(vec![2, 3, 4]));
    }

    /// Scores against openWakeWord's own `Model.predict`. Needs the models and the
    /// reference recordings, which are not in the repository (see
    /// `docs/wakeword.md`); set `ENCORE_OWW_FIXTURES` to their folder to run it.
    #[test]
    fn scores_match_openwakeword_python() {
        let Ok(dir) = std::env::var("ENCORE_OWW_FIXTURES") else {
            eprintln!("ENCORE_OWW_FIXTURES not set, skipping");
            return;
        };
        let dir = PathBuf::from(dir);
        let cases = std::fs::read_to_string(dir.join("cases.txt")).expect("cases.txt");
        for line in cases.lines().filter(|l| !l.trim().is_empty()) {
            // <word> <audio.pcm> <expected.txt>: raw 16 kHz s16le audio, one score per hop.
            let parts: Vec<&str> = line.split_whitespace().collect();
            let &[word, audio, expected] = parts.as_slice() else {
                panic!("bad cases.txt line: {line}");
            };
            let mut det = OwwDetector::load(
                &dir,
                &[OwwWord {
                    name: word.into(),
                    model: dir.join(format!("{word}.onnx")),
                    threshold: 0.5,
                }],
            )
            .expect("load models");
            let pcm = std::fs::read(dir.join(audio)).expect("audio");
            let samples: Vec<i16> = pcm
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();
            let got: Vec<f32> = det
                .scores(&samples)
                .unwrap()
                .into_iter()
                .map(|s| s[0])
                .collect();
            let want: Vec<f32> = std::fs::read_to_string(dir.join(expected))
                .expect("expected scores")
                .lines()
                .map(|l| l.trim().parse().unwrap())
                .collect();
            assert_eq!(got.len(), want.len(), "{audio}: hop count");
            // Python starts from random noise and a shorter first window; past the
            // first 27 hops every buffer holds the same audio in both.
            for (hop, (g, w)) in got.iter().zip(&want).enumerate().skip(27) {
                assert!(
                    (g - w).abs() < 1e-3,
                    "{audio} hop {hop}: tract {g}, python {w}"
                );
            }
            let peak = got.iter().copied().fold(0.0, f32::max);
            eprintln!("{audio}: {} hops, peak {peak:.3}", got.len());
        }
    }
}
