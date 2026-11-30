//! Wake word detection framework and voice session state machine.
//!
//! Provides a pluggable `WakeWordDetector` trait fed by the capture pipeline's
//! 16kHz mono S16 recognition stream, and an `Arbiter` that decides which model
//! hits count: a `dsp_gate` word also needs the DSP's own "Hey Cortana" trigger.
//! The `VoiceSession` manages the lifecycle from wake word detection through
//! Wyoming pipeline completion.
//!
//! `oww::OwwDetector` runs openWakeWord models through tract; `StubDetector`
//! (never triggers) stands in when no words are configured or they fail to load.

pub mod detector;
pub mod oww;

#[cfg(target_os = "linux")]
use crate::audio::capture::CaptureConsumer;
#[cfg(target_os = "linux")]
use crate::led;
use crate::wyoming::PipelineTrigger;
use encore_common::config::WakeWordConfig;
#[cfg(target_os = "linux")]
use tokio::sync::mpsc;
#[cfg(target_os = "linux")]
use tracing::{debug, info, warn};

/// Capture stream rate; the arbiter's clock counts samples of it.
const SAMPLE_RATE: u64 = 16_000;

/// Where wake word models live: openWakeWord's `melspectrogram.onnx` and
/// `embedding_model.onnx`, and each word's model unless it names an absolute path.
pub const MODEL_DIR: &str = "/lsync/encore/wakewords";

/// The detector for the configured words: openWakeWord when there are any and
/// their models load, the stub otherwise, so a missing model never takes the
/// voice pipeline down (push-to-talk keeps working).
#[cfg(target_os = "linux")]
pub fn load_detector(cfg: &WakeWordConfig) -> Box<dyn WakeWordDetector> {
    let dir = std::path::Path::new(MODEL_DIR);
    let words: Vec<oww::OwwWord> = cfg
        .active_words()
        .iter()
        .map(|w| oww::OwwWord {
            name: w.name.clone(),
            // join() keeps an absolute model path as it is.
            model: dir.join(&w.model),
            threshold: w.threshold,
        })
        .collect();
    if words.is_empty() {
        return Box::new(detector::StubDetector);
    }
    match oww::OwwDetector::load(dir, &words) {
        Ok(d) => {
            let names: Vec<&str> = words.iter().map(|w| w.name.as_str()).collect();
            info!("Wake word: listening for {}", names.join(", "));
            Box::new(d)
        }
        Err(e) => {
            warn!("Wake word: {:#}; only push-to-talk starts a turn", e);
            Box::new(detector::StubDetector)
        }
    }
}

/// A model hit: the detector scored a wake word over its threshold.
pub struct Detection {
    /// Wake word name as configured (e.g. "hey_cortana").
    pub name: String,
    /// Model score that crossed the threshold, for logs and tuning.
    pub score: f32,
}

/// Pluggable wake word detector. Feed it 16kHz mono S16 audio.
pub trait WakeWordDetector: Send {
    /// Feed audio samples. Returns `Some(Detection)` when a wake word is found.
    fn feed(&mut self, samples: &[i16]) -> Option<Detection>;
    /// Reset internal state (e.g. after a session completes).
    fn reset(&mut self);
}

struct ArbiterWord {
    name: String,
    dsp_gate: bool,
    pipeline: Option<String>,
    /// Model hit still waiting for a DSP trigger (gated words only).
    pending_hit: Option<u64>,
    last_accepted: Option<u64>,
}

/// Decides which model hits count as wake words.
///
/// A word with `dsp_gate` counts only when the DSP's "Hey Cortana" trigger and a
/// model hit land within the gate window of each other, in either order: the model
/// scores in 80 ms frames, while DSP events arrive by polling. Any other word counts
/// on its model hit alone. Times are sample counts of the 16 kHz capture stream.
pub struct Arbiter {
    words: Vec<ArbiterWord>,
    refractory: u64,
    gate_window: u64,
    /// DSP trigger still waiting for a model hit.
    pending_dsp: Option<u64>,
}

impl Arbiter {
    pub fn new(cfg: &WakeWordConfig) -> Self {
        let words = cfg
            .active_words()
            .iter()
            .map(|w| ArbiterWord {
                name: w.name.clone(),
                dsp_gate: w.dsp_gate,
                pipeline: w.pipeline.clone(),
                pending_hit: None,
                last_accepted: None,
            })
            .collect();
        Self {
            words,
            refractory: ms_to_samples(cfg.refractory_ms),
            gate_window: ms_to_samples(cfg.gate_window_ms),
            pending_dsp: None,
        }
    }

    /// A model scored `name` over its threshold at `now`.
    pub fn model_hit(&mut self, name: &str, now: u64) -> Option<PipelineTrigger> {
        let (refractory, gate_window) = (self.refractory, self.gate_window);
        let pending_dsp = self.pending_dsp;
        let word = self.words.iter_mut().find(|w| w.name == name)?;
        if in_window(word.last_accepted, now, refractory) {
            return None;
        }
        if word.dsp_gate && !in_window(pending_dsp, now, gate_window) {
            word.pending_hit = Some(now);
            return None;
        }
        if word.dsp_gate {
            self.pending_dsp = None;
        }
        Some(accept(word, now))
    }

    /// The DSP raised its "Hey Cortana" trigger at `now`.
    pub fn dsp_trigger(&mut self, now: u64) -> Option<PipelineTrigger> {
        let (refractory, gate_window) = (self.refractory, self.gate_window);
        let paired = self.words.iter_mut().find(|w| {
            w.dsp_gate
                && in_window(w.pending_hit, now, gate_window)
                && !in_window(w.last_accepted, now, refractory)
        });
        match paired {
            Some(word) => Some(accept(word, now)),
            None => {
                self.pending_dsp = Some(now);
                None
            }
        }
    }

    /// Drop half-paired hits, e.g. when a voice session ends.
    pub fn clear_pending(&mut self) {
        self.pending_dsp = None;
        for w in &mut self.words {
            w.pending_hit = None;
        }
    }
}

fn accept(word: &mut ArbiterWord, now: u64) -> PipelineTrigger {
    word.pending_hit = None;
    word.last_accepted = Some(now);
    PipelineTrigger::WakeWord {
        name: word.name.clone(),
        pipeline: word.pipeline.clone(),
    }
}

fn in_window(since: Option<u64>, now: u64, window: u64) -> bool {
    since.is_some_and(|t| now.saturating_sub(t) <= window)
}

fn ms_to_samples(ms: u32) -> u64 {
    u64::from(ms) * SAMPLE_RATE / 1000
}

/// Voice session states for the invocation lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceState {
    /// Listening for wake word, all audio flows normally.
    Idle,
    /// Wake word detected, audio suppressed from comms, routing to Wyoming.
    Active,
    /// Wyoming TTS playing response, waiting for completion or follow-up.
    Responding,
}

/// Commands into the voice session (from Wyoming protocol events).
#[derive(Debug)]
pub enum VoiceCmd {
    /// Wyoming pipeline started (detection event received from HA).
    PipelineStarted,
    /// HA is playing TTS.
    TtsStarted,
    /// HA finished TTS.
    TtsDone,
    /// Pipeline complete — resume normal audio flow.
    PipelineComplete,
    /// Error / timeout.
    Abort,
}

/// Voice session task — runs wake word detection and manages session state.
///
/// Receives audio from the capture pipeline and DSP triggers from the audio
/// subsystem, lets the arbiter pick accepted wake words, starts a Wyoming
/// pipeline for each, and follows the session through Wyoming's feedback.
#[cfg(target_os = "linux")]
pub async fn voice_session_task(
    mut mic_rx: CaptureConsumer,
    mut cmd_rx: mpsc::Receiver<VoiceCmd>,
    mut dsp_trigger_rx: Option<mpsc::Receiver<()>>,
    trigger_tx: mpsc::Sender<PipelineTrigger>,
    led_tx: Option<mpsc::Sender<led::LedCmd>>,
    mut detector: Box<dyn WakeWordDetector>,
    mut arbiter: Arbiter,
) {
    let mut state = VoiceState::Idle;
    let timeout_duration = tokio::time::Duration::from_secs(30);
    // Sample clock of the capture stream; the arbiter measures windows in it.
    let mut now: u64 = 0;

    info!("VoiceSession: started (state=Idle)");

    loop {
        // Owned DSP triggers are taken out of the Option for the select below.
        let dsp_trigger = async {
            match dsp_trigger_rx.as_mut() {
                Some(rx) => rx.recv().await,
                None => std::future::pending().await,
            }
        };

        match state {
            VoiceState::Idle => {
                tokio::select! {
                    samples = mic_rx.rx.recv() => {
                        let Some(chunk) = samples else {
                            info!("VoiceSession: mic channel closed, exiting");
                            return;
                        };
                        now += chunk.len() as u64;
                        // Inference takes a while on the Cortex-A7; keep it off the
                        // async worker so the other tasks keep running.
                        let hit = tokio::task::block_in_place(|| detector.feed(&chunk));
                        let Some(hit) = hit else { continue };
                        info!("VoiceSession: model hit '{}' (score {:.2})", hit.name, hit.score);
                        if let Some(trigger) = arbiter.model_hit(&hit.name, now) {
                            state = start_session(trigger, &trigger_tx, led_tx.as_ref());
                        } else {
                            debug!("VoiceSession: '{}' waits for a DSP trigger", hit.name);
                        }
                    }
                    trigger = dsp_trigger => {
                        if trigger.is_none() {
                            warn!("VoiceSession: DSP trigger channel closed");
                            dsp_trigger_rx = None;
                            continue;
                        }
                        info!("VoiceSession: DSP trigger");
                        if let Some(trigger) = arbiter.dsp_trigger(now) {
                            state = start_session(trigger, &trigger_tx, led_tx.as_ref());
                        } else {
                            debug!("VoiceSession: DSP trigger waits for a model hit");
                        }
                    }
                    cmd = cmd_rx.recv() => {
                        match cmd {
                            Some(VoiceCmd::PipelineStarted) => {
                                debug!("VoiceSession: pipeline started while idle (external trigger)");
                                state = VoiceState::Active;
                            }
                            None => {
                                info!("VoiceSession: cmd channel closed, exiting");
                                return;
                            }
                            _ => {}
                        }
                    }
                }
            }

            VoiceState::Active | VoiceState::Responding => {
                tokio::select! {
                    cmd = cmd_rx.recv() => {
                        match (state, cmd) {
                            (VoiceState::Active, Some(VoiceCmd::TtsStarted)) => {
                                debug!("VoiceSession: TTS started");
                                state = VoiceState::Responding;
                            }
                            (_, Some(VoiceCmd::PipelineComplete | VoiceCmd::Abort))
                            | (VoiceState::Responding, Some(VoiceCmd::TtsDone)) => {
                                info!("VoiceSession: session ended ({:?})", state);
                                state = end_session(detector.as_mut(), &mut arbiter);
                            }
                            (_, None) => return,
                            _ => {}
                        }
                    }
                    // Keep capture flowing and the clock running during the session.
                    samples = mic_rx.rx.recv() => {
                        if let Some(chunk) = samples {
                            now += chunk.len() as u64;
                        }
                    }
                    // A DSP trigger mid-session is the session's own audio; drop it.
                    _ = dsp_trigger => {}
                    _ = tokio::time::sleep(timeout_duration) => {
                        warn!("VoiceSession: timeout in {:?} state, aborting", state);
                        state = end_session(detector.as_mut(), &mut arbiter);
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn start_session(
    trigger: PipelineTrigger,
    trigger_tx: &mpsc::Sender<PipelineTrigger>,
    led_tx: Option<&mpsc::Sender<led::LedCmd>>,
) -> VoiceState {
    info!("VoiceSession: wake word accepted: {:?}", trigger);
    if let Err(e) = trigger_tx.try_send(trigger) {
        warn!("VoiceSession: could not start a Wyoming pipeline: {}", e);
        return VoiceState::Idle;
    }
    if let Some(tx) = led_tx {
        let _ = tx.try_send(led::LedCmd::PlayBin {
            name: "L_101_c_listening".into(),
            repeat: true,
        });
    }
    VoiceState::Active
}

#[cfg(target_os = "linux")]
fn end_session(detector: &mut dyn WakeWordDetector, arbiter: &mut Arbiter) -> VoiceState {
    detector.reset();
    arbiter.clear_pending();
    VoiceState::Idle
}

#[cfg(test)]
mod tests {
    use super::*;
    use encore_common::config::{WakeMode, WakeWordEntry};

    const MS: u64 = SAMPLE_RATE / 1000;

    fn word(name: &str, dsp_gate: bool) -> WakeWordEntry {
        WakeWordEntry {
            name: name.into(),
            model: format!("{name}.onnx"),
            threshold: 0.5,
            dsp_gate,
            pipeline: None,
        }
    }

    fn arbiter(words: Vec<WakeWordEntry>) -> Arbiter {
        Arbiter::new(&WakeWordConfig {
            mode: WakeMode::Local,
            words,
            refractory_ms: 2000,
            gate_window_ms: 1500,
        })
    }

    fn accepted(t: Option<PipelineTrigger>) -> Option<String> {
        match t {
            Some(PipelineTrigger::WakeWord { name, .. }) => Some(name),
            _ => None,
        }
    }

    #[test]
    fn ungated_word_counts_on_model_hit() {
        let mut a = arbiter(vec![word("hey_mycroft", false)]);
        assert_eq!(
            accepted(a.model_hit("hey_mycroft", 0)).as_deref(),
            Some("hey_mycroft")
        );
    }

    #[test]
    fn ungated_word_carries_its_pipeline() {
        let mut w = word("hey_mycroft", false);
        w.pipeline = Some("Mycroft".into());
        let mut a = arbiter(vec![w]);
        match a.model_hit("hey_mycroft", 0) {
            Some(PipelineTrigger::WakeWord { pipeline, .. }) => {
                assert_eq!(pipeline.as_deref(), Some("Mycroft"))
            }
            other => panic!("expected a wake word, got {other:?}"),
        }
    }

    #[test]
    fn unknown_word_is_ignored() {
        let mut a = arbiter(vec![word("hey_mycroft", false)]);
        assert!(a.model_hit("hey_jarvis", 0).is_none());
    }

    #[test]
    fn gated_word_needs_the_dsp_trigger() {
        let mut a = arbiter(vec![word("hey_cortana", true)]);
        assert!(a.model_hit("hey_cortana", 0).is_none());
    }

    #[test]
    fn gated_word_pairs_model_then_dsp() {
        let mut a = arbiter(vec![word("hey_cortana", true)]);
        assert!(a.model_hit("hey_cortana", 1000 * MS).is_none());
        assert_eq!(
            accepted(a.dsp_trigger(1400 * MS)).as_deref(),
            Some("hey_cortana")
        );
    }

    #[test]
    fn gated_word_pairs_dsp_then_model() {
        let mut a = arbiter(vec![word("hey_cortana", true)]);
        assert!(a.dsp_trigger(1000 * MS).is_none());
        assert_eq!(
            accepted(a.model_hit("hey_cortana", 2000 * MS)).as_deref(),
            Some("hey_cortana")
        );
    }

    #[test]
    fn gated_word_does_not_pair_outside_the_window() {
        let mut a = arbiter(vec![word("hey_cortana", true)]);
        assert!(a.dsp_trigger(0).is_none());
        assert!(a.model_hit("hey_cortana", 1501 * MS).is_none());

        let mut b = arbiter(vec![word("hey_cortana", true)]);
        assert!(b.model_hit("hey_cortana", 0).is_none());
        assert!(b.dsp_trigger(1501 * MS).is_none());
    }

    #[test]
    fn dsp_trigger_alone_never_counts() {
        let mut a = arbiter(vec![word("hey_cortana", true), word("hey_mycroft", false)]);
        assert!(a.dsp_trigger(0).is_none());
        assert!(a.dsp_trigger(5000 * MS).is_none());
    }

    #[test]
    fn dsp_trigger_does_not_confirm_an_ungated_word() {
        let mut a = arbiter(vec![word("hey_mycroft", false)]);
        assert!(a.dsp_trigger(0).is_none());
        // The ungated word still counts on its own, unaffected by the DSP.
        assert!(a.model_hit("hey_mycroft", 100 * MS).is_some());
    }

    #[test]
    fn a_used_dsp_trigger_does_not_pair_twice() {
        let mut a = arbiter(vec![word("hey_cortana", true)]);
        assert!(a.dsp_trigger(0).is_none());
        assert!(a.model_hit("hey_cortana", 100 * MS).is_some());
        // Past refractory, but the DSP trigger was consumed by the first pairing.
        assert!(a.model_hit("hey_cortana", 2200 * MS).is_none());
    }

    #[test]
    fn refractory_period_suppresses_repeats() {
        let mut a = arbiter(vec![word("hey_mycroft", false)]);
        assert!(a.model_hit("hey_mycroft", 0).is_some());
        assert!(a.model_hit("hey_mycroft", 1999 * MS).is_none());
        assert!(a.model_hit("hey_mycroft", 2001 * MS).is_some());
    }

    #[test]
    fn clear_pending_drops_half_pairs() {
        let mut a = arbiter(vec![word("hey_cortana", true)]);
        assert!(a.model_hit("hey_cortana", 0).is_none());
        a.clear_pending();
        // The model hit is gone, so this DSP trigger finds nothing to pair with.
        assert!(a.dsp_trigger(100 * MS).is_none());
        a.clear_pending();
        // And that DSP trigger is gone too.
        assert!(a.model_hit("hey_cortana", 200 * MS).is_none());
    }

    #[test]
    fn remote_mode_listens_for_nothing() {
        let mut a = Arbiter::new(&WakeWordConfig {
            mode: WakeMode::Remote,
            words: vec![word("hey_mycroft", false)],
            ..Default::default()
        });
        assert!(a.model_hit("hey_mycroft", 0).is_none());
    }
}
