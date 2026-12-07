//! Round-trip latency calibration: the click/measurement state machine and the
//! pure test tone used by the output callback.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::state::{Shared, lock};

/// Default round-trip latency used until the user measures or adjusts it.
pub(crate) const DEFAULT_MIC_LATENCY_MS: u32 = 80;
/// How long the whole calibration test runs, including the click delay.
const LATENCY_TEST_WINDOW_MS: u64 = 1_500;
/// Delay before the calibration click, so the output stream is warm.
const LATENCY_TEST_DELAY_MS: u64 = 300;
/// Length of the calibration click.
const LATENCY_TEST_CLICK_MS: u64 = 30;
/// 1 kHz calibration tone amplitude.
const LATENCY_TEST_CLICK_AMPLITUDE: f32 = 0.35;
/// Calibration tone frequency.
const LATENCY_TEST_CLICK_HZ: f32 = 1_000.0;
/// Minimum microphone peak that counts as hearing the calibration click.
pub(crate) const LATENCY_TEST_PEAK_GATE: f32 = 0.03;

/// Number of output frames the calibration click lasts.
pub(crate) fn click_frames(sample_rate: u32) -> usize {
    let sample_rate = sample_rate.max(1);
    (sample_rate as u64 * LATENCY_TEST_CLICK_MS / 1000).max(1) as usize
}

/// One frame of the 1 kHz calibration tone. Pure, so it can be tested without
/// a device.
pub(crate) fn click_tone(index: usize, sample_rate: u32) -> f32 {
    let phase = index as f32 / sample_rate.max(1) as f32;
    (std::f32::consts::TAU * LATENCY_TEST_CLICK_HZ * phase).sin() * LATENCY_TEST_CLICK_AMPLITUDE
}

pub(crate) fn cancel_latency_test(shared: &Shared) {
    shared.latency_test_running.store(false, Ordering::Relaxed);
    shared.latency_test_clicked.store(false, Ordering::Relaxed);
    shared.latency_test_countdown.store(0, Ordering::Relaxed);
    shared
        .latency_test_click_remaining
        .store(0, Ordering::Relaxed);
}

pub(crate) fn start_latency_test(shared: &Shared) -> Result<(), String> {
    if shared.recording.load(Ordering::Relaxed) {
        return Err("录音中不能测试延迟".to_string());
    }
    if !shared.mic_available.load(Ordering::Relaxed) {
        return Err("没有可用的麦克风".to_string());
    }
    let rate = shared.sample_rate.load(Ordering::Relaxed);
    if rate == 0 {
        return Err("音频还没有就绪".to_string());
    }

    *lock(&shared.latency_test_error) = None;
    shared.latency_test_result_ms.store(-1, Ordering::Relaxed);
    shared.latency_test_clicked.store(false, Ordering::Relaxed);
    shared
        .latency_test_click_mic_total
        .store(0, Ordering::Relaxed);
    shared
        .latency_test_peak_mic_total
        .store(0, Ordering::Relaxed);
    shared
        .latency_test_peak_amp
        .store(0.0_f32.to_bits(), Ordering::Relaxed);
    shared.latency_test_countdown.store(
        (rate as u64 * LATENCY_TEST_DELAY_MS / 1000).max(1) as usize,
        Ordering::Relaxed,
    );
    shared
        .latency_test_click_remaining
        .store(0, Ordering::Relaxed);
    shared.playing.store(false, Ordering::Relaxed);
    shared.latency_test_running.store(true, Ordering::Relaxed);
    Ok(())
}

pub(crate) fn poll_latency_test(shared: &Shared, started: &mut Option<Instant>) {
    let Some(start) = *started else {
        return;
    };
    if !shared.latency_test_running.load(Ordering::Relaxed) {
        *started = None;
        return;
    }
    if start.elapsed() < Duration::from_millis(LATENCY_TEST_WINDOW_MS) {
        return;
    }

    let clicked = shared.latency_test_clicked.load(Ordering::Relaxed);
    let click_total = shared.latency_test_click_mic_total.load(Ordering::Relaxed);
    let peak_total = shared.latency_test_peak_mic_total.load(Ordering::Relaxed);
    let mic_rate = shared.mic_sample_rate.load(Ordering::Relaxed) as u64;
    if clicked && peak_total > click_total && mic_rate > 0 {
        let milliseconds = ((peak_total - click_total) as u64 * 1000 / mic_rate) as u32;
        shared
            .latency_test_result_ms
            .store(milliseconds.min(500) as i32, Ordering::Relaxed);
    } else {
        *lock(&shared.latency_test_error) = Some(
            "没有检测到测试音；请确认麦克风可用、系统音量足够，并让麦克风能听到外放声音"
                .to_string(),
        );
    }

    shared.latency_test_running.store(false, Ordering::Relaxed);
    *started = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_tone_is_silent_at_start_and_bounded() {
        let rate = 48_000;
        assert_eq!(click_tone(0, rate), 0.0);
        let peak = (0..click_frames(rate))
            .map(|index| click_tone(index, rate).abs())
            .fold(0.0_f32, f32::max);
        assert!(peak > 0.3 && peak <= LATENCY_TEST_CLICK_AMPLITUDE + 1e-6);
    }

    #[test]
    fn click_frames_cover_the_configured_duration() {
        // 30 ms at 48 kHz, and never zero even for a tiny rate.
        assert_eq!(click_frames(48_000), 1_440);
        assert_eq!(click_frames(0), 1);
    }
}
