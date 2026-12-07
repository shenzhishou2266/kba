//! Audio output preferences and the user's mixing intentions.
//!
//! The audio thread reports authoritative values in `PlayerSnapshot`, but a
//! slider or a key-shift button must not wait for the next poll to show the
//! value the user just chose. This module holds those intentions, pushes them
//! to the player, and returns to following the snapshot once it catches up.
//!
//! `mic_monitor` is deliberately not stored here: it is a pure mirror of
//! `PlayerSnapshot::mic_monitoring`. `audio_settings_loaded` stays with the
//! request layer because it tracks an in-flight request.

use kba_audio::PlayerSnapshot;
use kba_core::Gains;

use super::{GainChannel, ReviewChannel};

/// Gain sliders move over the same 0..=2 range as the audio engine by default.
const GAIN_MIN: f32 = 0.0;
const GAIN_MAX: f32 = 2.0;
/// The two sliders labelled "人声" (live microphone monitor and dry-vocal
/// playback) get extra headroom; backing/guide stay at 200%.
const VOCAL_GAIN_MAX: f32 = 3.0;
/// Key changes stay within one octave in either direction.
const KEY_SHIFT_MIN: i32 = -12;
const KEY_SHIFT_MAX: i32 = 12;
/// A guide turned back on never starts silently inaudible.
const GUIDE_FLOOR: f32 = 0.1;

pub(crate) struct AudioPreferences {
    settings: kba_bridge::AudioSettings,
    /// What the user asked the mixer to do. This is an intention buffer, not a
    /// copy of the snapshot: the snapshot trails a slider drag by up to one
    /// poll and would otherwise pull the thumb back.
    intended_gains: Gains,
    /// Guide gain remembered while the guide is switched off.
    guide_level: f32,
    /// Latest key shift chosen by the buttons. While this is set it is the base
    /// for further clicks, so rapid clicks cannot lose a step before the audio
    /// thread reports the previous one.
    pending_key_shift: Option<i32>,
    /// Snapshot value when the current pending key shift started. It lets
    /// `observe` tell a stale snapshot from an external change.
    key_shift_anchor: Option<i32>,
    /// Backing/vocal gains the user is dragging, in the same spirit as
    /// `intended_gains`.
    intended_review: (f32, f32),
    /// Intent already pushed to the audio thread and not yet seen back.
    pending_gains: Option<Gains>,
    pending_review: Option<(f32, f32)>,
}

impl AudioPreferences {
    pub(crate) fn new() -> Self {
        Self {
            settings: kba_bridge::AudioSettings::default(),
            intended_gains: Gains {
                microphone: 0.6,
                instrumental: 1.0,
                guide: 0.0,
            },
            guide_level: 0.6,
            pending_key_shift: None,
            key_shift_anchor: None,
            intended_review: (1.0, 1.0),
            pending_gains: None,
            pending_review: None,
        }
    }

    pub(crate) fn settings(&self) -> &kba_bridge::AudioSettings {
        &self.settings
    }

    pub(crate) fn apply_loaded(&mut self, settings: kba_bridge::AudioSettings) {
        self.settings = settings;
    }

    pub(crate) fn set_mic_device(&mut self, device: Option<String>) {
        self.settings.preferred_mic = device;
    }

    pub(crate) fn set_latency_ms(&mut self, milliseconds: u32) {
        self.settings.latency_ms = milliseconds.min(500);
    }

    pub(crate) fn intended_gains(&self) -> Gains {
        self.intended_gains
    }

    /// Gain settings for pure playback (library preview, saved works): always
    /// the original mix, never the singer's mixer or guide intentions.
    pub(crate) fn preview_gains(&self) -> Gains {
        Gains {
            microphone: 0.0,
            instrumental: 1.0,
            guide: 0.0,
        }
    }

    #[allow(dead_code)] // Part of the preference surface used by the tests.
    pub(crate) fn guide_level(&self) -> f32 {
        self.guide_level
    }

    pub(crate) fn set_gain(&mut self, channel: GainChannel, value: f32) {
        match channel {
            GainChannel::Instrumental => {
                self.intended_gains.instrumental = clamp_gain(value);
            }
            GainChannel::Microphone => {
                self.intended_gains.microphone = clamp_vocal(value);
            }
        }
        self.pending_gains = Some(self.intended_gains);
    }

    /// Switches the guide off while remembering its level, or restores that
    /// remembered level. Returns the new guide gain for the caller to push.
    pub(crate) fn toggle_guide(&mut self) -> f32 {
        if self.intended_gains.guide > 0.0 {
            self.guide_level = self.intended_gains.guide;
            self.intended_gains.guide = 0.0;
        } else {
            self.intended_gains.guide = clamp_gain(self.guide_level.max(GUIDE_FLOOR));
        }
        self.pending_gains = Some(self.intended_gains);
        self.intended_gains.guide
    }

    /// The value the key-shift control must show: the pending intention while
    /// the audio thread has not caught up, otherwise the snapshot.
    pub(crate) fn key_shift(&self, snapshot: &PlayerSnapshot) -> i32 {
        self.pending_key_shift
            .unwrap_or(snapshot.mix.key_shift)
            .clamp(KEY_SHIFT_MIN, KEY_SHIFT_MAX)
    }

    /// Clears the pending value when a song change resets the key to zero.
    pub(crate) fn reset_key_shift(&mut self, snapshot: &PlayerSnapshot) -> i32 {
        self.key_shift_anchor = Some(snapshot.mix.key_shift);
        self.pending_key_shift = Some(0);
        0
    }

    /// Applies a button click on top of the pending intention, not on top of a
    /// possibly stale snapshot.
    pub(crate) fn adjust_key_shift(&mut self, delta: i32, snapshot: &PlayerSnapshot) -> i32 {
        let base = self
            .pending_key_shift
            .unwrap_or(snapshot.mix.key_shift)
            .clamp(KEY_SHIFT_MIN, KEY_SHIFT_MAX);
        if self.key_shift_anchor.is_none() {
            self.key_shift_anchor = Some(snapshot.mix.key_shift);
        }
        let next = (base + delta).clamp(KEY_SHIFT_MIN, KEY_SHIFT_MAX);
        self.pending_key_shift = Some(next);
        next
    }

    /// Review mixer values to render. While a drag is in flight the intention
    /// wins; once it is stable the snapshot is authoritative again.
    pub(crate) fn review_gains(&self, snapshot: &PlayerSnapshot) -> (f32, f32) {
        if self.pending_review.is_some() {
            self.intended_review
        } else {
            (
                clamp_gain(snapshot.mix.review_backing),
                clamp_vocal(snapshot.mix.review_vocal),
            )
        }
    }

    pub(crate) fn set_review_gain(&mut self, channel: ReviewChannel, value: f32) {
        match channel {
            ReviewChannel::Backing => self.intended_review.0 = clamp_gain(value),
            ReviewChannel::Vocal => self.intended_review.1 = clamp_vocal(value),
        }
        self.pending_review = Some(self.intended_review);
    }

    /// Reconciles buffered intentions with the latest snapshot. Returns
    /// whether a value the UI shows changed.
    pub(crate) fn observe(&mut self, snapshot: &PlayerSnapshot) -> bool {
        let mut changed = false;

        if let Some(pending) = self.pending_key_shift {
            let anchor = self.key_shift_anchor.unwrap_or(pending);
            let low = anchor.min(pending);
            let high = anchor.max(pending);
            let caught_up = snapshot.mix.key_shift == pending;
            // A snapshot outside the range this pending value can have moved
            // through was changed by someone else (a different song, an
            // external reset), so it wins. A stale snapshot still sitting inside
            // the range is just the audio thread lagging behind.
            let overwritten = snapshot.mix.key_shift < low || snapshot.mix.key_shift > high;
            if caught_up || overwritten {
                self.pending_key_shift = None;
                self.key_shift_anchor = None;
                changed = true;
            }
        }

        match self.pending_gains {
            Some(pending) => {
                if snapshot.mix.gains == pending {
                    self.pending_gains = None;
                }
            }
            None => {
                let observed = clamp_gains(snapshot.mix.gains);
                if self.intended_gains != observed {
                    self.intended_gains = observed;
                    changed = true;
                }
            }
        }

        match self.pending_review {
            Some(pending) => {
                let observed = (
                    clamp_gain(snapshot.mix.review_backing),
                    clamp_vocal(snapshot.mix.review_vocal),
                );
                if observed == pending {
                    self.pending_review = None;
                }
            }
            None => {
                let observed = (
                    clamp_gain(snapshot.mix.review_backing),
                    clamp_vocal(snapshot.mix.review_vocal),
                );
                if self.intended_review != observed {
                    self.intended_review = observed;
                    changed = true;
                }
            }
        }

        changed
    }
}

impl Default for AudioPreferences {
    fn default() -> Self {
        Self::new()
    }
}

fn clamp_gain(value: f32) -> f32 {
    value.clamp(GAIN_MIN, GAIN_MAX)
}

fn clamp_vocal(value: f32) -> f32 {
    value.clamp(GAIN_MIN, VOCAL_GAIN_MAX)
}

fn clamp_gains(gains: Gains) -> Gains {
    Gains {
        microphone: clamp_vocal(gains.microphone),
        instrumental: clamp_gain(gains.instrumental),
        guide: clamp_gain(gains.guide),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(gains: Gains, review: (f32, f32), key_shift: i32) -> PlayerSnapshot {
        PlayerSnapshot {
            mix: kba_audio::MixSnapshot {
                gains,
                review_backing: review.0,
                review_vocal: review.1,
                key_shift,
                ..Default::default()
            },
            ..PlayerSnapshot::default()
        }
    }

    #[test]
    fn gains_clamp_to_the_supported_range() {
        let mut prefs = AudioPreferences::new();
        prefs.set_gain(GainChannel::Microphone, 9.0);
        prefs.set_gain(GainChannel::Instrumental, -1.0);

        assert_eq!(prefs.intended_gains().microphone, 3.0);
        assert_eq!(prefs.intended_gains().instrumental, 0.0);
        assert_eq!(prefs.intended_gains().guide, 0.0);
    }

    #[test]
    fn preview_gains_ignore_the_singer_mixer_intentions() {
        let mut prefs = AudioPreferences::new();
        assert_eq!(
            prefs.preview_gains(),
            Gains {
                microphone: 0.0,
                instrumental: 1.0,
                guide: 0.0,
            }
        );

        prefs.set_gain(GainChannel::Microphone, 1.8);
        prefs.set_gain(GainChannel::Instrumental, 0.2);
        prefs.toggle_guide();

        assert_eq!(
            prefs.preview_gains(),
            Gains {
                microphone: 0.0,
                instrumental: 1.0,
                guide: 0.0,
            }
        );
    }

    #[test]
    fn guide_toggle_remembers_the_level_before_switching_off() {
        let mut prefs = AudioPreferences::new();
        assert_eq!(prefs.guide_level(), 0.6);

        assert_eq!(prefs.toggle_guide(), 0.6);
        assert_eq!(prefs.intended_gains().guide, 0.6);

        assert_eq!(prefs.toggle_guide(), 0.0);
        assert_eq!(prefs.guide_level(), 0.6);

        assert_eq!(prefs.toggle_guide(), 0.6);
    }

    #[test]
    fn rapid_key_shift_clicks_do_not_lose_steps() {
        let mut prefs = AudioPreferences::new();
        let gains = prefs.intended_gains();
        let stale = snapshot(gains, (1.0, 1.0), 0);

        assert_eq!(prefs.adjust_key_shift(1, &stale), 1);
        assert_eq!(prefs.adjust_key_shift(1, &stale), 2);
        assert_eq!(prefs.adjust_key_shift(1, &stale), 3);
        assert_eq!(prefs.key_shift(&stale), 3);

        // The audio thread is still reporting the old value: keep the intent.
        assert!(!prefs.observe(&stale));
        assert_eq!(prefs.key_shift(&stale), 3);

        let caught_up = snapshot(gains, (1.0, 1.0), 3);
        assert!(prefs.observe(&caught_up));
        assert_eq!(prefs.key_shift(&caught_up), 3);

        // Pending is cleared, so a later external change follows the snapshot.
        let moved = snapshot(gains, (1.0, 1.0), 4);
        assert_eq!(prefs.key_shift(&moved), 4);
    }

    #[test]
    fn key_shift_snapshot_past_the_pending_value_wins() {
        let mut prefs = AudioPreferences::new();
        let stale = PlayerSnapshot::default();
        assert_eq!(prefs.adjust_key_shift(1, &stale), 1);
        assert_eq!(prefs.adjust_key_shift(1, &stale), 2);

        let reset_by_someone_else = snapshot(Gains::default(), (1.0, 1.0), 5);
        assert!(prefs.observe(&reset_by_someone_else));
        assert_eq!(prefs.key_shift(&reset_by_someone_else), 5);
    }

    #[test]
    fn negative_key_shift_is_clamped_and_keeps_click_order() {
        let mut prefs = AudioPreferences::new();
        let stale = PlayerSnapshot::default();
        assert_eq!(prefs.adjust_key_shift(-1, &stale), -1);
        assert_eq!(prefs.adjust_key_shift(-1, &stale), -2);
        assert_eq!(prefs.key_shift(&stale), -2);

        // An external reset on the other side still wins over the pending one.
        let reset = snapshot(Gains::default(), (1.0, 1.0), 4);
        assert!(prefs.observe(&reset));
        assert_eq!(prefs.key_shift(&reset), 4);
    }

    #[test]
    fn review_intent_is_clamped_and_follows_the_snapshot_when_stable() {
        let mut prefs = AudioPreferences::new();
        let stale = PlayerSnapshot::default();

        prefs.set_review_gain(ReviewChannel::Backing, 1.5);
        prefs.set_review_gain(ReviewChannel::Vocal, 8.0);
        assert_eq!(prefs.review_gains(&stale), (1.5, 3.0));

        prefs.set_review_gain(ReviewChannel::Backing, -2.0);
        assert_eq!(prefs.review_gains(&stale), (0.0, 3.0));

        // The audio thread has caught up with the clamped intent.
        let caught_up = snapshot(prefs.intended_gains(), (0.0, 3.0), 0);
        assert!(!prefs.observe(&caught_up));
        assert_eq!(prefs.review_gains(&caught_up), (0.0, 3.0));
    }

    #[test]
    fn empty_snapshot_has_safe_defaults() {
        let prefs = AudioPreferences::new();
        let empty = PlayerSnapshot::default();

        assert_eq!(prefs.key_shift(&empty), 0);
        assert_eq!(prefs.review_gains(&empty), (1.0, 1.0));
        assert_eq!(prefs.intended_gains().instrumental, 1.0);
        assert_eq!(prefs.intended_gains().guide, 0.0);
    }

    #[test]
    fn loading_settings_and_resetting_the_key_shift() {
        let mut prefs = AudioPreferences::new();
        assert_eq!(prefs.settings().latency_ms, 80);

        prefs.set_latency_ms(900);
        assert_eq!(prefs.settings().latency_ms, 500);
        prefs.apply_loaded(kba_bridge::AudioSettings {
            preferred_mic: Some("Mic 2".to_string()),
            latency_ms: 120,
        });
        assert_eq!(prefs.settings().preferred_mic.as_deref(), Some("Mic 2"));
        assert_eq!(prefs.settings().latency_ms, 120);

        let gains = prefs.intended_gains();
        let before = snapshot(gains, (1.0, 1.0), 2);
        assert_eq!(prefs.reset_key_shift(&before), 0);
        assert_eq!(prefs.key_shift(&before), 0);
        // The old snapshot is still inside the range the pending zero can have
        // moved through, so it is lag rather than an external change.
        assert!(!prefs.observe(&before));
        assert_eq!(prefs.key_shift(&before), 0);

        let reset = snapshot(gains, (1.0, 1.0), 0);
        assert!(prefs.observe(&reset));
        assert_eq!(prefs.key_shift(&reset), 0);
    }
}
