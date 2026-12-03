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
use joyeuse_common::config::WakeWordConfig;
#[cfg(target_os = "linux")]
use joyeuse_common::protocol::LedAnimation;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use tokio::sync::mpsc;
#[cfg(target_os = "linux")]
use tracing::{debug, info, warn};

/// Capture stream rate; the arbiter's clock counts samples of it.
const SAMPLE_RATE: u64 = 16_000;

/// The ring while the speaker listens after a wake word or the voice button:
/// a blue light running around once a second. Stock's listening animation
/// (`L_101_c_listening`) is not in the firmware image.
#[cfg(target_os = "linux")]
pub const LISTENING: LedAnimation = LedAnimation::Spin {
    r: 0,
    g: 140,
    b: 255,
    speed: 12,
};

/// How long the ring shows a wake word heard with no Home Assistant connected.
#[cfg(target_os = "linux")]
const HEARD_FLASH: std::time::Duration = std::time::Duration::from_millis(1500);

/// Where an accepted wake word goes: a Wyoming pipeline, while a client
/// (Home Assistant) is connected to the satellite.
#[cfg(target_os = "linux")]
pub struct PipelineLink {
    pub trigger_tx: mpsc::Sender<PipelineTrigger>,
    pub connected: Arc<AtomicBool>,
}

/// Where wake word models live: openWakeWord's `melspectrogram.onnx` and
/// `embedding_model.onnx`, and each word's model unless it names an absolute path.
pub const MODEL_DIR: &str = "/lsync/joyeuse/wakewords";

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

/// Samples of capture audio the detector thread takes at a time: 80 ms, one
/// openWakeWord hop. Capture chunks are about 5 ms, far finer than it works in.
#[cfg(target_os = "linux")]
const DETECTOR_BLOCK: usize = 1280;

/// Blocks the detector thread may lag behind (about 1.3 s) before newer audio
/// is dropped. It must never back up into the capture pipeline, but a batched
/// embedding run holds it for up to about 180 ms at a time, so the queue has to
/// span several of those.
#[cfg(target_os = "linux")]
const DETECTOR_QUEUE: usize = 16;

/// How often the detector thread reports how hard it works.
#[cfg(target_os = "linux")]
const STATS_EVERY_SAMPLES: u64 = SAMPLE_RATE * 30;

/// Asks for a recording of what the detector hears (16 kHz mono, after the
/// DSP), for training wake words on the speaker's own microphones: as root on
/// the speaker, `echo <seconds> > RECORD_REQUEST`, and the WAV appears at
/// [`RECORD_OUTPUT`]. Deliberately not on the web API, which has no login:
/// recording the room must take root on the speaker, not just a place on the
/// LAN. Flat names in `/run`, like `joyeuse_next`, because nothing creates a
/// directory there for the shell's `echo` to land in.
#[cfg(target_os = "linux")]
const RECORD_REQUEST: &str = "/run/joyeuse_wakeword_record";
#[cfg(target_os = "linux")]
const RECORD_OUTPUT: &str = "/run/joyeuse_wakeword.wav";
#[cfg(target_os = "linux")]
const RECORD_MAX_SECONDS: u64 = 300;

/// A recording on the detector thread: it looks for a request once a second,
/// then keeps every block until it has the seconds asked for.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct Recorder {
    /// While recording: the samples so far and how many are wanted.
    active: Option<(Vec<i16>, usize)>,
    next_check: Option<std::time::Instant>,
}

#[cfg(target_os = "linux")]
impl Recorder {
    fn feed(&mut self, audio: &[i16]) {
        let Some((recorded, wanted)) = &mut self.active else {
            self.check_request();
            return;
        };
        recorded.extend_from_slice(audio);
        if recorded.len() < *wanted {
            return;
        }
        recorded.truncate(*wanted);
        let recorded = std::mem::take(recorded);
        self.active = None;
        let seconds = recorded.len() as f64 / SAMPLE_RATE as f64;
        match write_atomically(std::path::Path::new(RECORD_OUTPUT), &wav_bytes(&recorded)) {
            Ok(()) => info!("Wake word: recorded {:.0} s to {}", seconds, RECORD_OUTPUT),
            Err(e) => warn!("Wake word: cannot write the recording: {}", e),
        }
    }

    fn check_request(&mut self) {
        let now = std::time::Instant::now();
        if self.next_check.is_some_and(|t| now < t) {
            return;
        }
        self.next_check = Some(now + std::time::Duration::from_secs(1));
        let Ok(request) = std::fs::read_to_string(RECORD_REQUEST) else {
            return;
        };
        let _ = std::fs::remove_file(RECORD_REQUEST);
        let seconds = request
            .trim()
            .parse::<u64>()
            .unwrap_or(30)
            .clamp(1, RECORD_MAX_SECONDS);
        info!(
            "Wake word: recording {} s of what the detector hears",
            seconds
        );
        let wanted = (seconds * SAMPLE_RATE) as usize;
        self.active = Some((Vec::with_capacity(wanted), wanted));
    }
}

#[cfg(target_os = "linux")]
fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let partial = path.with_extension("part");
    std::fs::write(&partial, bytes)?;
    std::fs::rename(&partial, path)
}

/// 16-bit mono PCM at [`SAMPLE_RATE`] as a WAV file.
fn wav_bytes(samples: &[i16]) -> Vec<u8> {
    let rate = SAMPLE_RATE as u32;
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * 2).to_le_bytes()); // bytes per second
    bytes.extend_from_slice(&2u16.to_le_bytes()); // bytes per frame
    bytes.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

/// Audio for the detector thread, with the capture clock at its end and the
/// reset generation it was fed in.
#[cfg(target_os = "linux")]
struct DetectorBlock {
    audio: Vec<i16>,
    at: u64,
    generation: u64,
}

/// The detector on a thread of its own, at a lower scheduling priority.
///
/// Inference costs a large share of a Cortex-A7 core. Run on an async worker
/// (even inside `block_in_place`) it starved the runtime once it could not keep
/// up with real time: the web server, SSH and the watchdog's pets stalled, and
/// the watchdog reset the speaker. Here it runs niced, behind a bounded queue
/// that drops audio rather than grow, so the rest of the firmware always comes
/// first. Nothing on the async side ever waits for it: a reset bumps a
/// generation, and the thread discards audio and hits from older ones.
#[cfg(target_os = "linux")]
struct DetectorThread {
    tx: std::sync::mpsc::SyncSender<DetectorBlock>,
    hits: mpsc::UnboundedReceiver<(Detection, u64, u64)>,
    /// Capture audio not yet a whole block.
    pending: Vec<i16>,
    generation: Arc<AtomicU64>,
    /// Samples dropped since the last report.
    dropped: Arc<AtomicU64>,
}

#[cfg(target_os = "linux")]
impl DetectorThread {
    fn spawn(mut detector: Box<dyn WakeWordDetector>) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<DetectorBlock>(DETECTOR_QUEUE);
        let (hit_tx, hits) = mpsc::unbounded_channel();
        let generation = Arc::new(AtomicU64::new(0));
        let dropped = Arc::new(AtomicU64::new(0));
        let (generation_seen, dropped_seen) = (generation.clone(), dropped.clone());
        let spawned = std::thread::Builder::new()
            .name("wake-word".into())
            .spawn(move || {
                // SAFETY: setpriority(2) on the calling thread (who = 0).
                unsafe {
                    libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                }
                let mut reset_to = 0;
                let mut busy = std::time::Duration::ZERO;
                let mut worst = std::time::Duration::ZERO;
                let mut samples: u64 = 0;
                let mut recorder = Recorder::default();
                while let Ok(block) = rx.recv() {
                    recorder.feed(&block.audio);
                    let current = generation_seen.load(Ordering::Relaxed);
                    if current != reset_to {
                        detector.reset();
                        reset_to = current;
                    }
                    if block.generation != current {
                        continue;
                    }
                    let started = std::time::Instant::now();
                    let hit = detector.feed(&block.audio);
                    let took = started.elapsed();
                    busy += took;
                    worst = worst.max(took);
                    samples += block.audio.len() as u64;
                    if samples >= STATS_EVERY_SAMPLES {
                        let audio = samples as f64 / SAMPLE_RATE as f64;
                        let lost = dropped_seen.swap(0, Ordering::Relaxed) as f64 / SAMPLE_RATE as f64;
                        info!(
                            "Wake word: inference took {:.0}% of real time over {:.0} s (slowest block {} ms), {:.1} s of audio dropped",
                            busy.as_secs_f64() / audio * 100.0,
                            audio,
                            worst.as_millis(),
                            lost,
                        );
                        busy = std::time::Duration::ZERO;
                        worst = std::time::Duration::ZERO;
                        samples = 0;
                    }
                    if let Some(hit) = hit {
                        if hit_tx.send((hit, block.at, block.generation)).is_err() {
                            return;
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            warn!("Wake word: cannot start the detector thread: {}", e);
        }
        Self {
            tx,
            hits,
            pending: Vec::with_capacity(DETECTOR_BLOCK * 2),
            generation,
            dropped,
        }
    }

    /// Gather a capture chunk into the next block, and hand the block over
    /// once whole, or drop it when the detector is behind.
    fn feed(&mut self, chunk: Vec<i16>, at: u64) {
        self.pending.extend_from_slice(&chunk);
        if self.pending.len() < DETECTOR_BLOCK {
            return;
        }
        let audio = std::mem::replace(&mut self.pending, Vec::with_capacity(DETECTOR_BLOCK * 2));
        let samples = audio.len() as u64;
        let generation = self.generation.load(Ordering::Relaxed);
        let block = DetectorBlock {
            audio,
            at,
            generation,
        };
        if self.tx.try_send(block).is_err() {
            self.dropped.fetch_add(samples, Ordering::Relaxed);
        }
    }

    /// Start over: the detector forgets what it heard, and audio and hits
    /// still in flight are discarded.
    fn reset(&mut self) {
        self.pending.clear();
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// The next model hit on audio fed since the last reset.
    async fn hit(&mut self) -> Option<(Detection, u64)> {
        loop {
            let (hit, at, generation) = self.hits.recv().await?;
            if generation == self.generation.load(Ordering::Relaxed) {
                return Some((hit, at));
            }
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
    pipeline: PipelineLink,
    led_tx: Option<mpsc::Sender<led::LedCmd>>,
    detector: Box<dyn WakeWordDetector>,
    mut arbiter: Arbiter,
) {
    let mut state = VoiceState::Idle;
    let timeout_duration = tokio::time::Duration::from_secs(30);
    // Sample clock of the capture stream; the arbiter measures windows in it.
    let mut now: u64 = 0;
    let mut detector = DetectorThread::spawn(detector);
    // Each session state gets `timeout_duration` from when it was entered. A
    // `sleep` made inside the select would start over on every pass, and capture
    // chunks arrive every ~5 ms, so it never fired and a session Home Assistant
    // never answered stayed Active (and the detector deaf) for good.
    let mut timed_state = state;
    let mut deadline = tokio::time::Instant::now() + timeout_duration;

    info!("VoiceSession: started (state=Idle)");

    loop {
        if state != timed_state {
            timed_state = state;
            deadline = tokio::time::Instant::now() + timeout_duration;
        }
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
                        detector.feed(chunk, now);
                    }
                    Some((hit, at)) = detector.hit() => {
                        info!("VoiceSession: model hit '{}' (score {:.2})", hit.name, hit.score);
                        if let Some(trigger) = arbiter.model_hit(&hit.name, at) {
                            state = start_session(trigger, &pipeline, led_tx.as_ref());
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
                            state = start_session(trigger, &pipeline, led_tx.as_ref());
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
                                state = end_session(&mut detector, &mut arbiter, led_tx.as_ref());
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
                    // A DSP trigger mid-session is the session's own audio; drop it,
                    // and model hits still in flight from before the session.
                    _ = dsp_trigger => {}
                    _ = detector.hits.recv() => {}
                    _ = tokio::time::sleep_until(deadline) => {
                        warn!("VoiceSession: timeout in {:?} state, aborting", state);
                        state = end_session(&mut detector, &mut arbiter, led_tx.as_ref());
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn start_session(
    trigger: PipelineTrigger,
    pipeline: &PipelineLink,
    led_tx: Option<&mpsc::Sender<led::LedCmd>>,
) -> VoiceState {
    if !pipeline.connected.load(Ordering::Relaxed) {
        // Nobody to answer: show that the word was heard and keep listening,
        // rather than a session that times out after 30 s, deaf all along.
        info!(
            "VoiceSession: wake word accepted: {:?}, but no Home Assistant is connected",
            trigger
        );
        if let Some(tx) = led_tx.cloned() {
            tokio::spawn(async move {
                let _ = tx.send(led::LedCmd::Animate(LISTENING)).await;
                tokio::time::sleep(HEARD_FLASH).await;
                let _ = tx.send(led::LedCmd::Animate(LedAnimation::Off)).await;
            });
        }
        return VoiceState::Idle;
    }
    info!("VoiceSession: wake word accepted: {:?}", trigger);
    if let Err(e) = pipeline.trigger_tx.try_send(trigger) {
        warn!("VoiceSession: could not start a Wyoming pipeline: {}", e);
        return VoiceState::Idle;
    }
    if let Some(tx) = led_tx {
        let _ = tx.try_send(led::LedCmd::Animate(LISTENING));
    }
    VoiceState::Active
}

#[cfg(target_os = "linux")]
fn end_session(
    detector: &mut DetectorThread,
    arbiter: &mut Arbiter,
    led_tx: Option<&mpsc::Sender<led::LedCmd>>,
) -> VoiceState {
    detector.reset();
    arbiter.clear_pending();
    if let Some(tx) = led_tx {
        let _ = tx.try_send(led::LedCmd::Animate(LedAnimation::Off));
    }
    VoiceState::Idle
}

#[cfg(test)]
mod tests {
    use super::*;
    use joyeuse_common::config::{WakeMode, WakeWordEntry};

    #[test]
    fn recordings_are_16_khz_mono_wav() {
        let bytes = wav_bytes(&[0, 1, -1, i16::MAX]);
        assert_eq!(bytes.len(), 44 + 8);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 36 + 8);
        assert_eq!(&bytes[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 1, "mono");
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            16_000
        );
        assert_eq!(u16::from_le_bytes([bytes[34], bytes[35]]), 16, "bits");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 8);
        assert_eq!(i16::from_le_bytes([bytes[50], bytes[51]]), i16::MAX);
    }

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
