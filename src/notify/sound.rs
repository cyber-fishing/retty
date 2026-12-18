//! Calm, pure-Rust synthesized notification chimes played via `rune::AudioOutput`.
//!
//! No external audio files or codec crates are required: each `AlertKind` renders a short
//! mono 44.1 kHz `f32` PCM tone with soft attack, natural harmonic overtone, and smooth
//! exponential decay. Playback runs off the UI thread and fails open silently when no OS
//! audio output device is available.

use std::f32::consts::TAU;
use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;

use crate::core::notify::AlertKind;

pub const SAMPLE_RATE: u32 = 44_100;

/// Non-blocking chime dispatcher owned by `AppState` (disabled in headless/test runs).
#[derive(Default)]
pub struct ChimePlayer {
    tx: Option<SyncSender<AlertKind>>,
    pub enabled: bool,
}

impl ChimePlayer {
    pub fn new(enabled: bool) -> Self {
        Self { tx: None, enabled }
    }

    pub fn play(&mut self, kind: AlertKind) {
        if !self.enabled {
            return;
        }
        let tx = self.tx.get_or_insert_with(spawn_audio_worker);
        let _ = tx.try_send(kind);
    }
}

fn spawn_audio_worker() -> SyncSender<AlertKind> {
    let (tx, rx) = mpsc::sync_channel::<AlertKind>(4);
    let _ = std::thread::Builder::new()
        .name("retty-chime".into())
        .spawn(move || {
            while let Ok(kind) = rx.recv() {
                play_blocking(kind);
            }
        });
    tx
}

fn play_blocking(kind: AlertKind) {
    let samples = synthesize_chime(kind);
    if samples.is_empty() {
        return;
    }
    let duration_ms = (samples.len() as u64 * 1000) / u64::from(SAMPLE_RATE) + 80;
    let spec = rune::AudioOutputSpec::new(rune::SampleFormat::F32, SAMPLE_RATE, 1)
        .buffer_duration(Duration::from_millis(duration_ms.max(400)));
    let Ok(output) = rune::AudioOutput::open(spec) else {
        return;
    };
    let _ = output.push_f32(&samples);
    output.play();
    std::thread::sleep(Duration::from_millis(duration_ms));
    drop(output);
}

/// Renders a short, calm, non-clipping mono `f32` chime at `SAMPLE_RATE` Hz.
pub fn synthesize_chime(kind: AlertKind) -> Vec<f32> {
    match kind {
        // Warm ascending fifth (E5 -> B5): unmistakable "waiting for you" cue without harshness.
        AlertKind::Blocked => {
            let mut out = render_note(659.25, 0.13, 0.20, 14.0);
            out.extend(render_note(987.77, 0.24, 0.22, 10.5));
            out
        }
        // Soft crystalline single chime (A5): calm "task finished" cue.
        AlertKind::Done => render_note(880.0, 0.24, 0.18, 11.5),
        // Subtle descending minor/major third (E5 -> C5): clear "error" cue.
        AlertKind::Error => {
            let mut out = render_note(659.25, 0.12, 0.20, 14.0);
            out.extend(render_note(523.25, 0.24, 0.22, 10.0));
            out
        }
        // Crisp soft tap (G5): gentle generic terminal bell / OSC notification cue.
        AlertKind::Bell => render_note(783.99, 0.16, 0.16, 16.0),
    }
}

fn render_note(freq_hz: f32, duration_secs: f32, gain: f32, decay: f32) -> Vec<f32> {
    let total = (SAMPLE_RATE as f32 * duration_secs).round().max(1.0) as usize;
    let attack = (SAMPLE_RATE as f32 * 0.008).max(1.0);
    let release = (SAMPLE_RATE as f32 * 0.025).max(1.0);
    let sr = SAMPLE_RATE as f32;
    let mut out = Vec::with_capacity(total);
    for i in 0..total {
        let t = i as f32 / sr;
        let attack_env = ((i as f32 / attack).min(1.0) * std::f32::consts::FRAC_PI_2).sin();
        let tail_left = (total - 1 - i) as f32;
        let release_env = (tail_left / release).min(1.0);
        let exp_env = (-decay * t).exp();
        // Fundamental + soft 2nd harmonic gives a warm bell-like timbre instead of a raw beep.
        let fundamental = (TAU * freq_hz * t).sin();
        let overtone = 0.22 * (TAU * freq_hz * 2.0 * t).sin() * (-decay * 1.6 * t).exp();
        let sample = (fundamental + overtone) * gain * attack_env * exp_env * release_env;
        out.push(sample.clamp(-0.4, 0.4));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesized_chimes_are_bounded_finite_and_distinct() {
        let blocked = synthesize_chime(AlertKind::Blocked);
        let done = synthesize_chime(AlertKind::Done);
        let error = synthesize_chime(AlertKind::Error);
        let bell = synthesize_chime(AlertKind::Bell);

        for (label, samples) in [
            ("blocked", &blocked),
            ("done", &done),
            ("error", &error),
            ("bell", &bell),
        ] {
            assert!(samples.len() > 4000, "{label} chime too short");
            assert!(
                samples.iter().all(|s| s.is_finite() && s.abs() <= 0.4),
                "{label} chime exceeded safe amplitude bounds"
            );
            assert!(
                samples.iter().any(|s| s.abs() > 0.05),
                "{label} chime was silent"
            );
            assert!(
                samples.last().copied().unwrap_or(1.0).abs() < 0.01,
                "{label} chime must taper smoothly to zero"
            );
        }
        assert_ne!(blocked.len(), done.len());
        assert_ne!(blocked, error);
        assert_ne!(done, bell);
    }
}
