//! Soloist's audio into the mixer.
//!
//! Soloist plays into a PulseAudio null sink in the mixer's own format
//! (S32_LE, 48 kHz, stereo), and `parec` writes that sink's monitor to its
//! stdout as raw PCM. [`feed`] turns that byte stream into the Spotify
//! MixerSlot.
//!
//! The null sink is clocked by the system timer and the DAC by its own
//! crystal, so the two rates differ by some parts per million. Left alone the
//! slot would slowly drain (dropouts) or fill (growing delay), so a
//! LatencyServo trims an AdaptiveResampler to hold the slot's fill at
//! [`TARGET_MS`], as the group follower does for network audio.
//!
//! The monitor keeps delivering silence while nothing plays. That silence is
//! dropped and the slot kept inactive, so the audio subsystem can idle and mute
//! the amplifier; `playing` (what Soloist last reported) is the gate.

use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::audio::mixer::MixerSlot;
use crate::audio::resample::{AdaptiveResampler, LatencyServo, ServoVerdict};

/// The fill the servo holds the slot at.
pub const TARGET_MS: u32 = 120;

/// Interleaved samples buffered before the slot goes active after a start:
/// the target fill, so the servo starts at rest.
const PREBUFFER_SAMPLES: usize = TARGET_MS as usize * 96;

/// One stereo S32 frame.
const FRAME_BYTES: usize = 8;

/// Turns a byte stream into whole stereo frames of S32 samples. Bytes of a
/// frame split across two reads wait for the rest, so left and right never
/// trade places.
#[derive(Default)]
pub struct FrameDecoder {
    pending: Vec<u8>,
}

impl FrameDecoder {
    /// Append the samples of every whole frame in `pending + bytes` to `out`.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<i32>) {
        self.pending.extend_from_slice(bytes);
        let whole = self.pending.len() / FRAME_BYTES * FRAME_BYTES;
        out.extend(
            self.pending[..whole]
                .chunks_exact(4)
                .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        );
        self.pending.drain(..whole);
    }

    pub fn reset(&mut self) {
        self.pending.clear();
    }
}

/// Read `pcm` until it ends or `stop` is set, feeding `slot` while `playing`.
/// Blocking: run it on a thread of its own.
pub fn feed(mut pcm: impl Read, slot: &MixerSlot, playing: &AtomicBool, stop: &AtomicBool) {
    let mut bytes = vec![0u8; 8192];
    let mut decoder = FrameDecoder::default();
    let mut samples = Vec::with_capacity(bytes.len() / 4);
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut servo = LatencyServo::new(TARGET_MS);
    let mut resampler = AdaptiveResampler::new(48_000, 48_000);
    let mut feeding = false;
    loop {
        let n = match pcm.read(&mut bytes) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                tracing::warn!("Spotify: reading the audio from parec failed: {}", e);
                break;
            }
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if !playing.load(Ordering::Relaxed) {
            if feeding {
                // Paused or stopped: let the mixer go quiet and start clean next time.
                slot.set_active(false);
                slot.clear();
                feeding = false;
            }
            continue;
        }
        if !feeding {
            slot.clear();
            decoder.reset();
            servo = LatencyServo::new(TARGET_MS);
            resampler = AdaptiveResampler::new(48_000, 48_000);
            feeding = true;
        }
        samples.clear();
        decoder.feed(&bytes[..n], &mut samples);
        match servo.update(slot.available()) {
            ServoVerdict::Skip => continue,
            ServoVerdict::Correct(ppm) => resampler.set_correction_ppm(ppm),
        }
        out.clear();
        resampler.process(&samples, &mut out);
        push_all(slot, &out, stop);
        if !slot.is_active() && slot.available() >= PREBUFFER_SAMPLES {
            slot.set_active(true);
        }
    }
    slot.set_active(false);
    slot.clear();
}

/// Push every sample, waiting while the ring is full; the wait backs up into
/// parec's pipe. Gives up when `stop` is set.
fn push_all(slot: &MixerSlot, samples: &[i32], stop: &AtomicBool) {
    let mut offset = 0;
    while offset < samples.len() && !stop.load(Ordering::Relaxed) {
        offset += slot.push(&samples[offset..]);
        if offset < samples.len() {
            // About half an ALSA period (10.67 ms at 256 frames, 48 kHz).
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_bytes(l: i32, r: i32) -> Vec<u8> {
        let mut v = l.to_le_bytes().to_vec();
        v.extend_from_slice(&r.to_le_bytes());
        v
    }

    #[test]
    fn frames_split_across_reads_stay_whole() {
        let mut stream = frame_bytes(1, -1);
        stream.extend(frame_bytes(i32::MAX, i32::MIN));
        stream.extend(frame_bytes(7, 8));
        // Split at every awkward place: mid-sample and mid-frame.
        for cut in [1, 3, 4, 5, 8, 11, 13] {
            let mut d = FrameDecoder::default();
            let mut out = Vec::new();
            d.feed(&stream[..cut], &mut out);
            d.feed(&stream[cut..], &mut out);
            assert_eq!(out, vec![1, -1, i32::MAX, i32::MIN, 7, 8], "cut at {cut}");
        }
    }

    #[test]
    fn a_partial_frame_waits() {
        let mut d = FrameDecoder::default();
        let mut out = Vec::new();
        d.feed(&frame_bytes(5, 6)[..7], &mut out);
        assert!(out.is_empty());
        d.reset();
        d.feed(&frame_bytes(9, 10), &mut out);
        assert_eq!(out, vec![9, 10]);
    }

    #[test]
    fn silence_while_not_playing_is_dropped() {
        let slot = MixerSlot::new();
        let pcm: Vec<u8> = (0..4800).flat_map(|_| frame_bytes(0, 0)).collect();
        feed(
            &pcm[..],
            &slot,
            &AtomicBool::new(false),
            &AtomicBool::new(false),
        );
        assert_eq!(slot.available(), 0);
        assert!(!slot.is_active());
    }

    /// Serves a byte stream, recording the slot's state before every read
    /// (feed() deactivates and clears the slot when the stream ends, so the
    /// state is only visible from inside).
    struct Probe<'a> {
        pcm: &'a [u8],
        at: usize,
        slot: &'a MixerSlot,
        seen_active: bool,
        seen_available: usize,
    }

    impl Read for Probe<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.seen_active |= self.slot.is_active();
            self.seen_available = self.seen_available.max(self.slot.available());
            let n = buf.len().min(self.pcm.len() - self.at);
            buf[..n].copy_from_slice(&self.pcm[self.at..self.at + n]);
            self.at += n;
            Ok(n)
        }
    }

    #[test]
    fn playing_audio_reaches_the_slot() {
        let slot = MixerSlot::new();
        // 200 ms of a ramp: more than the prebuffer.
        let pcm: Vec<u8> = (0..9600).flat_map(|i| frame_bytes(i, -i)).collect();
        let mut probe = Probe {
            pcm: &pcm,
            at: 0,
            slot: &slot,
            seen_active: false,
            seen_available: 0,
        };
        feed(
            &mut probe,
            &slot,
            &AtomicBool::new(true),
            &AtomicBool::new(false),
        );
        assert!(
            probe.seen_active,
            "the slot went active once the prebuffer filled"
        );
        assert!(
            probe.seen_available >= PREBUFFER_SAMPLES,
            "{} samples buffered",
            probe.seen_available
        );
    }
}
