//! Spotify Connect through Spotify Soloist.
//!
//! Soloist is Spotify's own headless Connect client. It replaced librespot,
//! which Spotify no longer serves for accounts created after a cutoff in
//! 2024/2025. Soloist is closed and may not be redistributed, so the speaker
//! downloads it ([`updater`]), and it needs a newer userspace than the stock
//! rootfs: it runs in the Debian tree at [`root::root`], next to the PulseAudio
//! server it plays through. This subsystem supervises five processes there:
//!
//! - `pulseaudio`, with one null sink in the mixer's own format and flat
//!   volumes on;
//! - `soloist`, the Connect device, named after the speaker (or its group's zone);
//! - `pactl subscribe`, which says when Soloist's stream (its sink input) comes
//!   and goes;
//! - `parec`, recording that stream; [`pcm::feed`] puts what it reads into the
//!   Spotify MixerSlot while Soloist reports playing;
//! - `soloist ctl trace`, Soloist's event stream ([`events`]), which becomes
//!   SpotifyStatus.
//!
//! Soloist applies the Spotify slider as the volume of its stream, and it
//! reports any change made to that volume back to Spotify as a slider move.
//! So the stream volume is left alone: with flat volumes, recording the stream
//! itself (`parec --monitor-stream`) hands over its audio before that volume,
//! and the slider becomes the speaker's master volume instead. (Holding the
//! stream at 100 % made Spotify report 100 % and dragged the speaker to full
//! volume; recording the sink's monitor carries the slider twice.)
//!
//! Commands (SpotifyAction) become `soloist ctl` calls, so the dashboard, Home
//! Assistant, the buttons and group sync drive it as they drove librespot.
//!
//! Soloist needs an API key from a Premium account (Spotify's developer
//! dashboard). It arrives as [`SpotifyAction::SetApiKey`] from the dashboard or
//! `POST /api/spotify/key` and goes straight into Soloist's own store through
//! `soloist setup-api-key` on stdin; it is never logged, kept in config.toml,
//! or sent back out.

mod events;
mod pcm;
mod root;
mod updater;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use joyeuse_common::protocol::{
    ServerMsg, SpotifyAction, SpotifyEngineStatus, SpotifyStatus, SubsystemState,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout};
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, info, warn};

use crate::audio::mixer::MixerSlot;
use crate::subsystem::{Subsystem, SubsystemContext};

const DEFAULT_NAME: &str = "Invoke";
/// How often the subsystem reconciles what runs with what should.
const TICK: Duration = Duration::from_secs(2);
/// How often to ask Spotify whether a new build is out.
const UPDATE_EVERY: Duration = Duration::from_secs(24 * 3600);
/// Restart delays after a crash grow to this.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// After a `ctl volume` returns, how long Soloist's volume reports still count
/// as echoes of it rather than as someone moving the Spotify slider.
const VOLUME_ECHO: Duration = Duration::from_secs(1);
/// How long the master volume has to stay put before Spotify hears of it, so
/// a turn of the ring is one update rather than one per step.
const VOLUME_SETTLE: Duration = Duration::from_millis(400);

/// Spotify Connect subsystem.
pub struct SpotifySubsystem {
    slot: Arc<MixerSlot>,
    device_name: String,
    initial_volume: u8,
    cmd_rx: Option<mpsc::Receiver<SpotifyAction>>,
    ws_tx: Option<broadcast::Sender<String>>,
    suspend_rx: Option<watch::Receiver<bool>>,
    group_cmd_tx: Option<mpsc::Sender<crate::group::GroupCmd>>,
    zone_rx: Option<mpsc::Receiver<(bool, String)>>,
    name_rx: Option<mpsc::Receiver<String>>,
    master_volume_tx: Option<mpsc::Sender<u8>>,
    /// Whether Soloist last reported playing; shared with whoever asks.
    playing: Arc<AtomicBool>,
}

impl SpotifySubsystem {
    pub fn new(
        slot: Arc<MixerSlot>,
        device_name: Option<String>,
        cmd_rx: Option<mpsc::Receiver<SpotifyAction>>,
        ws_tx: Option<broadcast::Sender<String>>,
    ) -> Self {
        Self {
            slot,
            device_name: device_name.unwrap_or_else(|| DEFAULT_NAME.to_string()),
            initial_volume: 50,
            cmd_rx,
            ws_tx,
            suspend_rx: None,
            group_cmd_tx: None,
            zone_rx: None,
            name_rx: None,
            master_volume_tx: None,
            playing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Share whether Spotify plays, e.g. so the top button can pause it.
    pub fn set_playing_flag(&mut self, flag: Arc<AtomicBool>) {
        self.playing = flag;
    }

    /// Set the suspend channel for group sync (follower mode stops Soloist).
    pub fn set_suspend_rx(&mut self, rx: watch::Receiver<bool>) {
        self.suspend_rx = Some(rx);
    }

    /// Set the group command channel for notifying the group subsystem.
    pub fn set_group_tx(&mut self, tx: mpsc::Sender<crate::group::GroupCmd>) {
        self.group_cmd_tx = Some(tx);
    }

    /// The group's Spotify zone: `(advertise, name)`. Not advertised (a
    /// follower) stops Soloist so the speaker leaves the device picker;
    /// advertised runs it under `name`.
    pub fn set_zone_rx(&mut self, rx: mpsc::Receiver<(bool, String)>) {
        self.zone_rx = Some(rx);
    }

    /// Device renames, so Soloist restarts under the new name.
    pub fn set_name_rx(&mut self, rx: mpsc::Receiver<String>) {
        self.name_rx = Some(rx);
    }

    /// Where the Spotify volume slider goes: the master volume (the LED
    /// subsystem, as for Bluetooth's AVRCP volume).
    pub fn set_master_volume_tx(&mut self, tx: mpsc::Sender<u8>) {
        self.master_volume_tx = Some(tx);
    }

    /// The master volume at start, Soloist's first volume.
    pub fn set_initial_volume(&mut self, level: u8) {
        self.initial_volume = level.min(100);
    }
}

/// A process the subsystem keeps running, with its restart backoff.
#[derive(Default)]
struct Supervised {
    child: Option<Child>,
    /// Not before this may it start again.
    not_before: Option<Instant>,
    backoff: Duration,
    started: Option<Instant>,
}

impl Supervised {
    fn running(&self) -> bool {
        self.child.is_some()
    }

    fn may_start(&self) -> bool {
        self.child.is_none() && self.not_before.is_none_or(|t| Instant::now() >= t)
    }

    fn started(&mut self, child: Child) {
        self.child = Some(child);
        self.started = Some(Instant::now());
    }

    /// It exited: back off before the next start, resetting the backoff after
    /// a run of a minute or more.
    fn exited(&mut self) {
        self.child = None;
        let long_run = self
            .started
            .is_some_and(|s| s.elapsed() >= Duration::from_secs(60));
        self.backoff = if long_run || self.backoff.is_zero() {
            Duration::from_secs(2)
        } else {
            (self.backoff * 2).min(MAX_BACKOFF)
        };
        self.not_before = Some(Instant::now() + self.backoff);
    }

    /// Stop it on purpose: no backoff.
    async fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        }
        self.not_before = None;
        self.backoff = Duration::ZERO;
    }
}

/// Wait for `p` to exit; never resolves while it is not running.
async fn wait_exit(p: &mut Supervised) -> std::io::Result<std::process::ExitStatus> {
    match p.child.as_mut() {
        Some(child) => child.wait().await,
        None => std::future::pending().await,
    }
}

/// The next line of the trace; never resolves without one.
async fn next_line(lines: &mut Option<tokio::io::Lines<BufReader<ChildStdout>>>) -> Option<String> {
    match lines.as_mut() {
        Some(l) => l.next_line().await.ok().flatten(),
        None => std::future::pending().await,
    }
}

/// The parec reader thread. Kept until the thread itself reports its end, so
/// a new one never starts while an old one may still push into the slot (the
/// slot takes exactly one producer).
struct Bridge {
    stop: Arc<AtomicBool>,
    child_pid: u32,
}

impl Bridge {
    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        // SAFETY: kill(2) on parec's pid; at worst it is already gone.
        unsafe {
            libc::kill(self.child_pid as i32, libc::SIGTERM);
        }
    }
}

/// Everything the supervisor tracks.
struct Engine {
    slot: Arc<MixerSlot>,
    ws_tx: Option<broadcast::Sender<String>>,
    group_cmd_tx: Option<mpsc::Sender<crate::group::GroupCmd>>,
    master_volume_tx: Option<mpsc::Sender<u8>>,

    device_name: String,
    /// The group's zone: `None` = not advertised (a follower).
    zone: Option<String>,
    suspended: bool,
    enabled: bool,

    pulse: Supervised,
    soloist: Supervised,
    trace: Supervised,
    trace_lines: Option<tokio::io::Lines<BufReader<ChildStdout>>>,
    /// `pactl subscribe`, and the sink input Soloist plays into, if any.
    sinks: Supervised,
    sink_lines: Option<tokio::io::Lines<BufReader<ChildStdout>>>,
    sink_input: Option<u32>,
    bridge: Option<Bridge>,
    bridge_not_before: Option<Instant>,
    bridge_done_tx: mpsc::UnboundedSender<()>,
    /// The name Soloist runs under, to restart it when that changes.
    running_name: Option<String>,

    playback: events::Playback,
    /// Shared with the parec reader: feed the slot.
    playing: Arc<AtomicBool>,
    /// The master volume as the LED subsystem last broadcast it.
    master_volume: u8,
    /// The volume Joyeuse last asked Soloist for, and the `ctl volume` still
    /// running, if any. Each ctl is a process of its own that takes a moment
    /// to start on this CPU; started one per ring step, they ran concurrently,
    /// Soloist applied them out of order, and the late reports of old values
    /// dragged the master volume back up. So at most one runs, and steps taken
    /// meanwhile collapse into the latest value, sent when it returns.
    volume_sent: Option<u8>,
    volume_ctl: Option<tokio::task::JoinHandle<()>>,
    /// Soloist's volume reports before this are echoes of Joyeuse's own sets.
    volume_echo_until: Option<Instant>,
    /// When to send Soloist the master volume, once it has settled.
    volume_due: Option<Instant>,

    status: SpotifyEngineStatus,
    download: Option<tokio::task::JoinHandle<Result<updater::Installed>>>,
    /// After a failed first download, not before this again.
    download_not_before: Option<Instant>,
    last_update_check: Option<Instant>,
    /// A new build is installed; restart Soloist once nothing plays.
    restart_for_update: bool,
    /// When the installed build was made (its expiry needs a synced clock).
    build_time: Option<i64>,
    /// Soloist itself exited saying the build expired.
    expired_reported: bool,
}

impl Engine {
    fn name(&self) -> Option<&str> {
        if !self.enabled || self.suspended {
            return None;
        }
        self.zone.as_deref()
    }

    fn set_state(&mut self, state: &str, message: &str) {
        if self.status.state != state || self.status.message != message {
            self.status.state = state.to_string();
            self.status.message = message.to_string();
            self.broadcast();
        }
    }

    fn broadcast(&self) {
        let Some(tx) = &self.ws_tx else { return };
        let pb = &self.playback;
        let status = SpotifyStatus {
            is_playing: pb.playing,
            shuffle: pb.shuffle,
            repeat_context: pb.repeat_context,
            repeat_track: pb.repeat_track,
            // The Spotify slider is the master volume.
            volume: (self.master_volume as u32 * u16::MAX as u32 / 100) as u16,
            position_ms: pb.position_ms,
            duration_ms: pb.track.as_ref().map_or(0, |t| t.duration_ms),
            track: pb.track.clone(),
            connected_user: None,
            engine: self.status.clone(),
        };
        if let Ok(json) = serde_json::to_string(&ServerMsg::SpotifyStatus(status)) {
            let _ = tx.send(json);
        }
    }

    fn broadcast_track(&self) {
        let (Some(tx), Some(track)) = (&self.ws_tx, &self.playback.track) else {
            return;
        };
        if let Ok(json) = serde_json::to_string(&ServerMsg::TrackChanged(track.clone())) {
            let _ = tx.send(json);
        }
    }

    fn group_notify(&self, started: bool) {
        let Some(tx) = &self.group_cmd_tx else { return };
        let source = "spotify".to_string();
        let _ = tx.try_send(if started {
            crate::group::GroupCmd::LocalAudioStarted { source }
        } else {
            crate::group::GroupCmd::LocalAudioStopped { source }
        });
    }

    /// A build is installed and not known to have expired. Before the clock
    /// syncs (no RTC) its expiry is unknown, and it counts as usable.
    fn usable_build(&self) -> bool {
        !self.status.version.is_empty()
            && !self.expired_reported
            && self.status.expires_in_days != 0
    }

    /// Days the build has left, once the clock can tell: -1 while unknown,
    /// 0 once expired.
    fn refresh_expiry(&mut self) {
        let days = match self.build_time {
            _ if self.expired_reported => 0,
            Some(built) if crate::network::ntp::is_time_synced() => {
                updater::days_left(built, updater::now()).max(0)
            }
            _ => -1,
        };
        if days != self.status.expires_in_days {
            self.status.expires_in_days = days;
            self.broadcast();
        }
    }

    /// Start what should run and is not running; stop what should not.
    async fn reconcile(&mut self) {
        self.refresh_expiry();
        // Without a build that runs, wait for the download; a background
        // update check does not hold anything up.
        if !self.usable_build() {
            if self.download.is_none() {
                self.start_download();
            }
            return;
        }
        let Some(name) = self.name().map(str::to_string) else {
            self.stop_soloist().await;
            let state = if self.enabled { "suspended" } else { "stopped" };
            self.set_state(state, "");
            return;
        };
        if self.running_name.as_deref().is_some_and(|n| n != name) {
            info!("Spotify: restarting Soloist as '{}'", name);
            self.stop_soloist().await;
        }
        if !self.status.api_key_set {
            self.set_state("no_key", "Add a Soloist API key in the Spotify settings.");
            return;
        }
        if self.restart_for_update && !self.playback.playing {
            info!("Spotify: restarting Soloist on the new build");
            self.restart_for_update = false;
            self.stop_soloist().await;
        }

        if self.pulse.may_start() {
            self.start_pulse().await;
        }
        if !self.pulse.running() {
            return;
        }
        if self.sinks.may_start() {
            self.start_sink_watch().await;
        }
        if let Some(index) = self.sink_input {
            if self.bridge.is_none() && self.bridge_not_before.is_none_or(|t| Instant::now() >= t) {
                self.start_bridge(index);
            }
        }
        if self.soloist.may_start() {
            self.start_soloist(&name);
        }
        let settled = self
            .soloist
            .started
            .is_some_and(|s| s.elapsed() >= Duration::from_secs(2));
        if self.soloist.running() && settled && self.trace.may_start() {
            self.start_trace();
        }
        if self.download.is_none() && self.updates_due() {
            self.check_for_update();
        }
    }

    fn updates_due(&self) -> bool {
        self.last_update_check
            .is_none_or(|t| t.elapsed() >= UPDATE_EVERY)
    }

    async fn start_pulse(&mut self) {
        let _ = std::fs::remove_file(root::host("/tmp/pulse/native"));
        let mut cmd = root::command(
            "/usr/bin/pulseaudio",
            &[
                "-n",
                "-F",
                root::pulse_config(),
                "--daemonize=no",
                "--exit-idle-time=-1",
                "--disallow-exit",
                "--use-pid-file=no",
                "--log-target=stderr",
                "--log-level=warning",
            ],
        );
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        match cmd.spawn() {
            Ok(mut child) => {
                log_lines("pulseaudio", child.stderr.take());
                self.pulse.started(child);
                // The socket appears once the configuration has loaded.
                let socket = root::host("/tmp/pulse/native");
                for _ in 0..50 {
                    if socket.exists() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                if !socket.exists() {
                    warn!("Spotify: PulseAudio started but its socket did not appear");
                }
            }
            Err(e) => {
                warn!("Spotify: cannot start PulseAudio: {}", e);
                self.pulse.exited();
            }
        }
    }

    fn start_soloist(&mut self, name: &str) {
        let volume = self.master_volume.to_string();
        let mut cmd = root::command(
            root::IN_BIN,
            &[
                "-n",
                name,
                "-D",
                root::IN_DATA,
                "-C",
                root::IN_CACHE,
                "-z",
                "100",
                "-w",
                root::WS,
                "-i",
                &volume,
            ],
        );
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        match cmd.spawn() {
            Ok(mut child) => {
                info!("Spotify: Soloist running as '{}'", name);
                log_lines("soloist", child.stdout.take());
                log_lines("soloist", child.stderr.take());
                self.soloist.started(child);
                self.running_name = Some(name.to_string());
                // Until the event trace says whether an account is signed in.
                self.set_state("starting", "");
            }
            Err(e) => {
                warn!("Spotify: cannot start Soloist: {}", e);
                self.soloist.exited();
            }
        }
    }

    fn start_trace(&mut self) {
        let mut cmd = root::command(root::IN_BIN, &["ctl", "trace", "-w", root::WS]);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        match cmd.spawn() {
            Ok(mut child) => {
                self.trace_lines = child.stdout.take().map(|s| BufReader::new(s).lines());
                self.trace.started(child);
            }
            Err(e) => {
                warn!("Spotify: cannot start the event trace: {}", e);
                self.trace.exited();
            }
        }
    }

    /// Follow Soloist's stream: `pactl subscribe` reports each sink input as
    /// it comes and goes, and one listing afterwards finds one already there.
    async fn start_sink_watch(&mut self) {
        let mut cmd = root::command("/usr/bin/pactl", &["subscribe"]);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        match cmd.spawn() {
            Ok(mut child) => {
                self.sink_lines = child.stdout.take().map(|s| BufReader::new(s).lines());
                self.sinks.started(child);
            }
            Err(e) => {
                warn!("Spotify: cannot start pactl subscribe: {}", e);
                self.sinks.exited();
                return;
            }
        }
        let listed = root::command("/usr/bin/pactl", &["list", "short", "sink-inputs"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .await;
        if let Ok(out) = listed {
            if let Some(index) = newest_sink_input(&String::from_utf8_lossy(&out.stdout)) {
                self.on_sink_input(Some(index));
            }
        }
    }

    fn on_sink_event(&mut self, line: &str) {
        match sink_event(line) {
            Some(SinkEvent::New(index)) => self.on_sink_input(Some(index)),
            Some(SinkEvent::Removed(index)) if self.sink_input == Some(index) => {
                self.on_sink_input(None)
            }
            _ => {}
        }
    }

    /// Soloist plays into `index` now (or into nothing): record that stream.
    /// A bridge on another stream is stopped, and its end starts the next one.
    fn on_sink_input(&mut self, index: Option<u32>) {
        if self.sink_input == index {
            return;
        }
        debug!("Spotify: Soloist's stream is {:?}", index);
        self.sink_input = index;
        if let Some(bridge) = &self.bridge {
            bridge.stop();
        } else if let Some(index) = index {
            self.start_bridge(index);
        }
    }

    fn start_bridge(&mut self, sink_input: u32) {
        let stream = format!("--monitor-stream={sink_input}");
        let spawned = root::std_command(
            "/usr/bin/parec",
            &[
                &stream,
                "--format=s32le",
                "--rate=48000",
                "--channels=2",
                "--raw",
                "--latency-msec=20",
            ],
        )
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                warn!("Spotify: cannot start parec: {}", e);
                self.bridge_not_before = Some(Instant::now() + Duration::from_secs(5));
                return;
            }
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return;
        };
        let stop = Arc::new(AtomicBool::new(false));
        let bridge = Bridge {
            stop: stop.clone(),
            child_pid: child.id(),
        };
        let slot = self.slot.clone();
        let playing = self.playing.clone();
        let done = self.bridge_done_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("spotify-pcm".into())
            .spawn(move || {
                pcm::feed(stdout, &slot, &playing, &stop);
                let _ = child.kill();
                let _ = child.wait();
                let _ = done.send(());
            });
        match spawned {
            Ok(_) => self.bridge = Some(bridge),
            Err(e) => {
                warn!("Spotify: cannot start the audio reader: {}", e);
                self.bridge_not_before = Some(Instant::now() + Duration::from_secs(5));
            }
        }
    }

    /// Ask the reader thread to end; `bridge` stays set until it has.
    fn stop_bridge(&self) {
        if let Some(b) = &self.bridge {
            b.stop();
        }
    }

    /// Stop following Soloist's stream, and recording it.
    async fn stop_sink_watch(&mut self) {
        self.sinks.stop().await;
        self.sink_lines = None;
        self.sink_input = None;
        self.stop_bridge();
    }

    async fn stop_soloist(&mut self) {
        self.trace.stop().await;
        self.trace_lines = None;
        if self.soloist.running() {
            info!("Spotify: stopping Soloist");
        }
        self.soloist.stop().await;
        self.running_name = None;
        self.volume_sent = None;
        self.set_playing(false);
        if self.playback.track.is_some() || self.playback.logged_in.is_some() {
            self.playback = events::Playback::default();
            self.broadcast();
        }
    }

    async fn stop_all(&mut self) {
        self.stop_soloist().await;
        self.stop_sink_watch().await;
        self.pulse.stop().await;
        if let Some(d) = self.download.take() {
            d.abort();
        }
    }

    fn set_playing(&mut self, playing: bool) {
        let was = self.playing.swap(playing, Ordering::Relaxed);
        if was != playing {
            self.group_notify(playing);
        }
    }

    fn start_download(&mut self) {
        if self.download_not_before.is_some_and(|t| Instant::now() < t) {
            return;
        }
        if !crate::network::ntp::is_time_synced() {
            // TLS needs the right time, and the speaker has no RTC.
            self.set_state(
                "downloading",
                "Waiting for the clock to sync before downloading Soloist.",
            );
            return;
        }
        let what = if self.status.version.is_empty() {
            "Downloading Soloist."
        } else {
            "The Soloist build expired; downloading a new one."
        };
        info!("Spotify: {}", what);
        self.set_state("downloading", what);
        self.last_update_check = Some(Instant::now());
        self.download = Some(tokio::spawn(async {
            let tag = updater::published_tag().await?;
            updater::install(&tag).await
        }));
    }

    /// The daily check: install a new build in the background.
    fn check_for_update(&mut self) {
        if !crate::network::ntp::is_time_synced() {
            return;
        }
        self.last_update_check = Some(Instant::now());
        self.download = Some(tokio::spawn(async {
            let tag = updater::published_tag().await?;
            if updater::installed_tag().as_deref() == Some(tag.as_str()) {
                if let Some(installed) = updater::installed().await {
                    return Ok(installed);
                }
            }
            info!("Spotify: Spotify published a new Soloist build; installing it");
            updater::install(&tag).await
        }));
    }

    async fn download_finished(&mut self, result: Result<updater::Installed>) {
        self.download = None;
        match result {
            Ok(installed) => {
                let new = installed.version != self.status.version;
                self.status.version = installed.version;
                self.build_time = Some(installed.build_time);
                self.expired_reported = false;
                self.refresh_expiry();
                if new {
                    info!(
                        "Spotify: Soloist build '{}' ({} days left)",
                        self.status.version, self.status.expires_in_days
                    );
                    self.restart_for_update = self.soloist.running();
                }
                self.download_not_before = None;
                self.apply_pending_key().await;
                if matches!(self.status.state.as_str(), "downloading" | "error") {
                    self.set_state("starting", "");
                }
            }
            Err(e) => {
                warn!("Spotify: Soloist download failed: {:#}", e);
                if !self.usable_build() {
                    self.set_state("error", &format!("Could not download Soloist: {e:#}"));
                    self.download_not_before = Some(Instant::now() + Duration::from_secs(300));
                }
                // A failed background check tries again in an hour, not a day.
                self.last_update_check =
                    Some(Instant::now() - UPDATE_EVERY + Duration::from_secs(3600));
            }
        }
        self.broadcast();
    }

    /// Store a key in Soloist's own store. Soloist must be installed to do it,
    /// so a key that arrives before the first download waits in a 0600 file.
    async fn set_api_key(&mut self, key: &str) {
        let key = key.trim();
        if key.is_empty() || key.len() > 512 || key.chars().any(char::is_control) {
            let state = self.status.state.clone();
            self.set_state(&state, "That API key does not look right.");
            return;
        }
        if self.status.version.is_empty() {
            match write_private(&root::state("pending-api-key"), key) {
                Ok(()) => {
                    info!("Spotify: API key received; it is stored once Soloist is downloaded");
                    self.status.api_key_set = true;
                    self.broadcast();
                }
                Err(e) => warn!("Spotify: cannot keep the API key: {}", e),
            }
            return;
        }
        self.stop_soloist().await;
        match store_key(key).await {
            Ok(()) => {
                info!("Spotify: API key stored");
                let _ = std::fs::write(root::state("api-key-set"), b"");
                self.status.api_key_set = true;
                self.set_state("starting", "");
            }
            Err(e) => {
                warn!("Spotify: storing the API key failed: {:#}", e);
                self.set_state("error", "Soloist did not accept the API key.");
            }
        }
    }

    async fn apply_pending_key(&mut self) {
        let path = root::state("pending-api-key");
        let Ok(key) = std::fs::read_to_string(&path) else {
            return;
        };
        let _ = std::fs::remove_file(&path);
        self.set_api_key(&key).await;
    }

    async fn on_event(&mut self, line: &str, ctx: &SubsystemContext) {
        let Some(event) = events::parse_line(line) else {
            return;
        };
        let c = self.playback.apply(&event);
        if !c.any {
            return;
        }
        ctx.health.inc_msg();
        if let Some(logged_in) = c.logged_in {
            let state = if logged_in {
                "ready"
            } else {
                "waiting_for_login"
            };
            let message = if logged_in {
                String::new()
            } else {
                format!(
                    "Open Spotify and pick '{}' to sign in.",
                    self.running_name.as_deref().unwrap_or("")
                )
            };
            self.set_state(state, &message);
            if logged_in {
                // The speaker's volume wins over whatever Soloist started
                // with; its report in this same event then reads as an echo.
                self.volume_sent = None;
                self.push_volume();
            }
        }
        if let Some(playing) = c.playing {
            info!(
                "Spotify: {}",
                if playing { "playing" } else { "not playing" }
            );
            self.set_playing(playing);
        }
        if let Some(volume) = c.volume {
            // The Spotify slider is the speaker's master volume. Soloist
            // applies it to its own stream as well, which the recording
            // does not carry (see the module notes).
            if self.is_volume_echo(volume) {
                debug!("Spotify: volume {} (echo of our own)", volume);
            } else if volume.abs_diff(self.master_volume) > 1 {
                // Someone moved the slider in a Spotify app. How late its
                // event got here tells the trace pipe's delay apart from
                // Spotify's own.
                let lag = line
                    .split_once(' ')
                    .and_then(|(stamp, _)| stamp.parse::<i64>().ok())
                    .map(|stamp| unix_ms() - stamp);
                info!(
                    "Spotify: slider to {} ({:?} ms after Soloist stamped it)",
                    volume, lag
                );
                self.volume_sent = Some(volume);
                if let Some(tx) = &self.master_volume_tx {
                    let _ = tx.try_send(volume);
                }
            }
        }
        if c.track {
            // Soloist announces some items before their metadata arrives.
            if let Some(t) = self.playback.track.as_ref().filter(|t| !t.title.is_empty()) {
                info!("Spotify: track changed: {} by {}", t.title, t.artist);
            }
            self.broadcast_track();
        }
        self.broadcast();
    }

    /// The master volume changed (LED ring, dashboard, Home Assistant, group,
    /// or a Spotify slider already forwarded): move Spotify's slider to match.
    fn on_master_volume(&mut self, level: u8) {
        self.master_volume = level;
        self.broadcast();
        self.volume_due = Some(Instant::now() + VOLUME_SETTLE);
    }

    /// Send Soloist the master volume, unless a send still runs (its end
    /// sends again) or Soloist already has it.
    fn push_volume(&mut self) {
        if self.volume_ctl.is_some()
            || !self.soloist.running()
            || self.playback.logged_in != Some(true)
            || self.volume_sent == Some(self.master_volume)
        {
            return;
        }
        self.volume_sent = Some(self.master_volume);
        let args = vec!["volume".into(), self.master_volume.to_string()];
        self.volume_ctl = Some(tokio::spawn(run_ctl(args)));
    }

    /// The running `ctl volume` returned.
    fn volume_ctl_done(&mut self) {
        self.volume_ctl = None;
        self.volume_echo_until = Some(Instant::now() + VOLUME_ECHO);
        self.push_volume();
    }

    /// A volume report from Soloist that only repeats one of Joyeuse's sets:
    /// one is waiting to go out, still running or just returned, or it is the
    /// value last sent (Soloist may round it by one).
    fn is_volume_echo(&self, volume: u8) -> bool {
        self.volume_due.is_some()
            || self.volume_ctl.is_some()
            || self.volume_echo_until.is_some_and(|t| Instant::now() < t)
            || self
                .volume_sent
                .is_some_and(|sent| sent.abs_diff(volume) <= 1)
    }

    async fn on_action(&mut self, action: SpotifyAction) -> bool {
        let args: Vec<String> = match action {
            SpotifyAction::Play => vec!["play".into()],
            SpotifyAction::Pause => vec!["pause".into()],
            SpotifyAction::Next => vec!["next".into()],
            SpotifyAction::Previous => vec!["prev".into()],
            SpotifyAction::SetVolume { level } => {
                // The dashboard's Spotify slider is the master volume too; the
                // LED subsystem's broadcast brings it back to on_master_volume.
                match &self.master_volume_tx {
                    Some(tx) => {
                        let _ = tx.try_send(level.min(100));
                        return true;
                    }
                    None => vec!["volume".into(), level.min(100).to_string()],
                }
            }
            SpotifyAction::Seek { position_ms } => vec!["seek".into(), position_ms.to_string()],
            SpotifyAction::Shuffle { enabled } => {
                vec!["shuffle".into(), if enabled { "on" } else { "off" }.into()]
            }
            SpotifyAction::Repeat { enabled } => {
                vec![
                    "repeat".into(),
                    if enabled { "context" } else { "off" }.into(),
                ]
            }
            SpotifyAction::RepeatTrack { enabled } => {
                let mode = if enabled {
                    "track"
                } else if self.playback.repeat_context {
                    "context"
                } else {
                    "off"
                };
                vec!["repeat".into(), mode.into()]
            }
            SpotifyAction::SetEnabled { enabled } => {
                self.enabled = enabled;
                if !enabled {
                    info!("Spotify: disabled by user");
                    return false;
                }
                return true;
            }
            SpotifyAction::SetApiKey { key } => {
                self.set_api_key(&key.0).await;
                return true;
            }
            SpotifyAction::RequestStatus => {
                self.broadcast();
                return true;
            }
        };
        if self.soloist.running() {
            ctl(args);
        }
        true
    }
}

/// Run `soloist ctl <args>` in the background, logging a failure.
fn ctl(args: Vec<String>) {
    tokio::spawn(run_ctl(args));
}

/// Run `soloist ctl <args>` to the end (10 s at most), logging a failure.
async fn run_ctl(args: Vec<String>) {
    let mut full: Vec<&str> = vec!["ctl"];
    full.extend(args.iter().map(String::as_str));
    full.extend(["-w", root::WS]);
    let mut cmd = root::command(root::IN_BIN, &full);
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => debug!("Spotify: ctl {} ok", args.join(" ")),
        Ok(Ok(out)) => warn!(
            "Spotify: ctl {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Ok(Err(e)) => warn!("Spotify: cannot run ctl {}: {}", args.join(" "), e),
        Err(_) => warn!("Spotify: ctl {} timed out", args.join(" ")),
    }
}

/// The wall clock in milliseconds, as the trace stamps its lines.
fn unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// A sink input appearing or going, from a line of `pactl subscribe`.
#[derive(Debug, PartialEq)]
enum SinkEvent {
    New(u32),
    Removed(u32),
}

/// `Event 'new' on sink-input #3` and `Event 'remove' on sink-input #3`; any
/// other line (sinks, clients, changes) is `None`.
fn sink_event(line: &str) -> Option<SinkEvent> {
    let rest = line.trim().strip_prefix("Event '")?;
    let (kind, rest) = rest.split_once('\'')?;
    let index = rest.trim().strip_prefix("on sink-input #")?.parse().ok()?;
    match kind {
        "new" => Some(SinkEvent::New(index)),
        "remove" => Some(SinkEvent::Removed(index)),
        _ => None,
    }
}

/// The newest sink input in `pactl list short sink-inputs`, should an old one
/// linger beside it (only Soloist plays into this PulseAudio).
fn newest_sink_input(listing: &str) -> Option<u32> {
    listing
        .lines()
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .max()
}

/// Feed `soloist setup-api-key` the key on stdin.
async fn store_key(key: &str) -> Result<()> {
    let mut cmd = root::command(root::IN_BIN, &["setup-api-key", "-D", root::IN_DATA]);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(key.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
    }
    let out = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output()).await??;
    if !out.status.success() {
        anyhow::bail!("setup-api-key exited with {}", out.status);
    }
    Ok(())
}

fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()
}

/// Forward a child's output lines to the log, without terminal colours.
fn log_lines(who: &'static str, out: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>) {
    let Some(out) = out else { return };
    tokio::spawn(async move {
        let mut lines = BufReader::new(out).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let line = strip_ansi(&line);
            // PulseAudio on this kernel: no memfd, so it falls back by itself.
            if line.contains("memfd") {
                continue;
            }
            if line.contains(" E ") || line.starts_with("E: ") {
                warn!("{}: {}", who, line);
            } else {
                debug!("{}: {}", who, line);
            }
        }
    });
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // Skip an escape sequence up to its final letter.
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[async_trait::async_trait]
impl Subsystem for SpotifySubsystem {
    fn name(&self) -> &'static str {
        "spotify"
    }

    async fn run(&mut self, mut ctx: SubsystemContext) -> Result<()> {
        ctx.health.set_state(SubsystemState::Running);

        let (_cmd_keep, cmd_dummy) = mpsc::channel(1);
        let mut cmd_rx = self.cmd_rx.take().unwrap_or(cmd_dummy);
        let has_suspend = self.suspend_rx.is_some();
        let (_suspend_keep, suspend_dummy) = watch::channel(false);
        let mut suspend_rx = self.suspend_rx.take().unwrap_or(suspend_dummy);
        let (_zone_keep, zone_dummy) = mpsc::channel(1);
        let mut zone_rx = self.zone_rx.take().unwrap_or(zone_dummy);
        let (_name_keep, name_dummy) = mpsc::channel(1);
        let mut name_rx = self.name_rx.take().unwrap_or(name_dummy);
        let mut ws_rx = self.ws_tx.as_ref().map(|tx| tx.subscribe());
        let (bridge_done_tx, mut bridge_done_rx) = mpsc::unbounded_channel();

        let mut engine = Engine {
            slot: self.slot.clone(),
            ws_tx: self.ws_tx.clone(),
            group_cmd_tx: self.group_cmd_tx.clone(),
            master_volume_tx: self.master_volume_tx.clone(),
            device_name: self.device_name.clone(),
            zone: Some(self.device_name.clone()),
            suspended: false,
            enabled: true,
            pulse: Supervised::default(),
            soloist: Supervised::default(),
            trace: Supervised::default(),
            trace_lines: None,
            sinks: Supervised::default(),
            sink_lines: None,
            sink_input: None,
            bridge: None,
            bridge_not_before: None,
            bridge_done_tx,
            running_name: None,
            playback: events::Playback::default(),
            playing: self.playing.clone(),
            master_volume: self.initial_volume,
            volume_sent: None,
            volume_ctl: None,
            volume_echo_until: None,
            volume_due: None,
            status: SpotifyEngineStatus {
                state: "starting".into(),
                expires_in_days: -1,
                ..Default::default()
            },
            download: None,
            download_not_before: None,
            last_update_check: None,
            restart_for_update: false,
            build_time: None,
            expired_reported: false,
        };

        if !root::present() {
            warn!(
                "Spotify: this firmware has no Soloist userspace ({})",
                root::root()
            );
            engine.set_state("error", "This firmware has no Soloist userspace.");
            let _ = ctx.shutdown.recv().await;
            return Ok(());
        }
        let leftovers = root::kill_leftovers();
        if leftovers > 0 {
            info!(
                "Spotify: stopped {} process(es) an earlier run left in the Soloist root",
                leftovers
            );
        }
        if let Err(e) = root::prepare() {
            warn!("Spotify: cannot prepare the Soloist root: {}", e);
            engine.set_state("error", &format!("Cannot prepare the Soloist root: {e}"));
            let _ = ctx.shutdown.recv().await;
            return Ok(());
        }
        engine.status.api_key_set =
            root::state("api-key-set").exists() || root::state("pending-api-key").exists();
        if let Some(installed) = updater::installed().await {
            info!("Spotify: Soloist build '{}'", installed.version);
            engine.status.version = installed.version;
            engine.build_time = Some(installed.build_time);
            engine.refresh_expiry();
            engine.last_update_check =
                Some(Instant::now() - UPDATE_EVERY + Duration::from_secs(300));
        }
        engine.apply_pending_key().await;
        engine.reconcile().await;

        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    ctx.health.beat(now);
                    engine.reconcile().await;
                }
                status = wait_exit(&mut engine.pulse) => {
                    warn!("Spotify: PulseAudio exited ({:?})", status.ok());
                    engine.pulse.exited();
                    // Everything else hangs off PulseAudio: start them over.
                    engine.stop_soloist().await;
                    engine.stop_sink_watch().await;
                }
                _ = wait_exit(&mut engine.sinks) => {
                    engine.sinks.exited();
                    engine.sink_lines = None;
                    engine.on_sink_input(None);
                }
                line = next_line(&mut engine.sink_lines) => {
                    match line {
                        Some(line) => engine.on_sink_event(&line),
                        None => engine.sink_lines = None,
                    }
                }
                status = wait_exit(&mut engine.soloist) => {
                    let code = status.ok().and_then(|s| s.code());
                    engine.soloist.exited();
                    engine.trace.stop().await;
                    engine.trace_lines = None;
                    engine.running_name = None;
                    engine.volume_sent = None;
                    engine.set_playing(false);
                    if code == Some(10) {
                        // Soloist's exit code for an expired build.
                        warn!("Spotify: the Soloist build expired");
                        engine.expired_reported = true;
                        engine.status.expires_in_days = 0;
                    } else {
                        warn!("Spotify: Soloist exited ({:?})", code);
                    }
                }
                _ = wait_exit(&mut engine.trace) => {
                    engine.trace.exited();
                    engine.trace_lines = None;
                }
                line = next_line(&mut engine.trace_lines) => {
                    match line {
                        Some(line) => engine.on_event(&line, &ctx).await,
                        None => engine.trace_lines = None,
                    }
                }
                _ = async { engine.volume_ctl.as_mut().unwrap().await }, if engine.volume_ctl.is_some() => {
                    engine.volume_ctl_done();
                }
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(engine.volume_due.unwrap_or_else(Instant::now))), if engine.volume_due.is_some() => {
                    engine.volume_due = None;
                    engine.push_volume();
                }
                Some(()) = bridge_done_rx.recv() => {
                    let stopped = engine
                        .bridge
                        .take()
                        .is_some_and(|b| b.stop.load(Ordering::Relaxed));
                    match engine.sink_input {
                        // Stopped on purpose for another stream: straight on.
                        Some(index) if stopped => engine.start_bridge(index),
                        // parec ended by itself (its stream went, or it failed).
                        _ => engine.bridge_not_before = Some(Instant::now() + Duration::from_secs(1)),
                    }
                }
                result = async { engine.download.as_mut().unwrap().await }, if engine.download.is_some() => {
                    let result = result.unwrap_or_else(|e| Err(anyhow::anyhow!("download task failed: {e}")));
                    engine.download_finished(result).await;
                }
                Some(action) = cmd_rx.recv() => {
                    if !engine.on_action(action).await {
                        engine.stop_all().await;
                        engine.set_state("stopped", "");
                        return Ok(());
                    }
                }
                Ok(()) = suspend_rx.changed(), if has_suspend => {
                    let suspend = *suspend_rx.borrow_and_update();
                    if suspend != engine.suspended {
                        info!("Spotify: {} by group", if suspend { "suspended" } else { "resumed" });
                        engine.suspended = suspend;
                        engine.reconcile().await;
                    }
                }
                Some((advertise, name)) = zone_rx.recv() => {
                    let zone = advertise.then_some(name);
                    if zone != engine.zone {
                        info!("Spotify: zone {:?} -> {:?}", engine.zone, zone);
                        engine.zone = zone;
                        engine.reconcile().await;
                    }
                }
                Some(name) = name_rx.recv() => {
                    // A rename changes the zone only while it is the speaker's own name.
                    if engine.zone.as_deref() == Some(engine.device_name.as_str()) {
                        engine.zone = Some(name.clone());
                    }
                    engine.device_name = name;
                    engine.reconcile().await;
                }
                msg = async { ws_rx.as_mut().unwrap().recv().await }, if ws_rx.is_some() => {
                    match msg {
                        Ok(json) if json.contains("VolumeChanged") => {
                            if let Ok(ServerMsg::VolumeChanged { level, .. }) = serde_json::from_str(&json) {
                                engine.on_master_volume(level);
                            }
                        }
                        Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => ws_rx = None,
                    }
                }
                _ = ctx.shutdown.recv() => {
                    info!("Spotify: shutdown");
                    engine.stop_all().await;
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sink_input_events_are_read_from_pactl_subscribe() {
        assert_eq!(
            sink_event("Event 'new' on sink-input #3"),
            Some(SinkEvent::New(3))
        );
        assert_eq!(
            sink_event("Event 'remove' on sink-input #12\n"),
            Some(SinkEvent::Removed(12))
        );
        assert_eq!(sink_event("Event 'change' on sink-input #3"), None);
        assert_eq!(sink_event("Event 'new' on source-output #4"), None);
        assert_eq!(sink_event("Event 'change' on sink #0"), None);
        assert_eq!(sink_event("garbage"), None);
    }

    #[test]
    fn the_newest_sink_input_wins() {
        let listing = "0\t0\t4\tprotocol-native.c\tfloat32le 2ch 44100Hz\n\
                       7\t0\t9\tprotocol-native.c\tfloat32le 2ch 44100Hz\n";
        assert_eq!(newest_sink_input(listing), Some(7));
        assert_eq!(newest_sink_input(""), None);
    }

    #[test]
    fn ansi_colours_are_stripped() {
        assert_eq!(
            strip_ansi("\u{1b}[1;31mUnable to open\u{1b}[0m file"),
            "Unable to open file"
        );
        assert_eq!(strip_ansi("plain"), "plain");
    }

    #[test]
    fn backoff_grows_and_resets() {
        let mut p = Supervised::default();
        p.exited();
        assert_eq!(p.backoff, Duration::from_secs(2));
        p.exited();
        assert_eq!(p.backoff, Duration::from_secs(4));
        for _ in 0..10 {
            p.exited();
        }
        assert_eq!(p.backoff, MAX_BACKOFF);
        assert!(!p.may_start());
        p.started = Some(Instant::now() - Duration::from_secs(120));
        p.exited();
        assert_eq!(
            p.backoff,
            Duration::from_secs(2),
            "a long run resets the backoff"
        );
    }
}
