//! One playback stack: the audio player, its latest snapshot, and the
//! song/preview bookkeeping the UI needs to describe what is loaded.
//!
//! The root view owns two independent sessions (the sing/library stack and
//! the works stack) and routes transport actions to one of them. Keeping the
//! player, snapshot and loaded-song state together here means a call site
//! cannot accidentally read the wrong stack's snapshot.

use std::path::PathBuf;

use kba_audio::{EngineError, Player, PlayerSnapshot};
use kba_core::{AudioPathsView, Gains};

/// A single player plus the state that describes its current load.
pub struct PlaybackSession {
    player: Option<Player>,
    snapshot: PlayerSnapshot,
    song_id: Option<String>,
    /// The loaded audio is a quick library preview rather than the stems the
    /// sing screen expects.
    preview: bool,
}

impl PlaybackSession {
    pub fn new() -> Self {
        Self {
            player: None,
            snapshot: PlayerSnapshot::default(),
            song_id: None,
            preview: false,
        }
    }

    pub fn player(&self) -> Option<&Player> {
        self.player.as_ref()
    }

    pub fn snapshot(&self) -> &PlayerSnapshot {
        &self.snapshot
    }

    pub fn song_id(&self) -> Option<&str> {
        self.song_id.as_deref()
    }

    pub fn is_preview(&self) -> bool {
        self.preview
    }

    pub fn is_playing(&self) -> bool {
        self.snapshot.transport.playing
    }

    pub fn position_ms(&self) -> u64 {
        self.snapshot.transport.position_ms
    }

    pub fn duration_ms(&self) -> u64 {
        self.snapshot.transport.duration_ms
    }

    /// Polls the audio thread and stores the latest snapshot. Returns `true`
    /// when the snapshot changed, so the caller can request a repaint.
    pub fn refresh(&mut self) -> bool {
        let Some(player) = self.player.as_ref() else {
            return false;
        };
        let snapshot = player.snapshot();
        if snapshot == self.snapshot {
            return false;
        }
        self.snapshot = snapshot;
        true
    }

    /// Creates the player on first use, configured with the preferred input
    /// device and latency.
    pub fn ensure_player(&mut self, settings: &kba_bridge::AudioSettings) -> Option<&Player> {
        if self.player.is_none() {
            let player = Player::new();
            player.set_mic_device(settings.preferred_mic.clone());
            player.set_input_latency_ms(settings.latency_ms);
            self.player = Some(player);
        }
        self.player.as_ref()
    }

    /// Loads the separated stems used by the sing screen.
    #[allow(clippy::too_many_arguments)]
    pub fn load_stems(
        &mut self,
        paths: &AudioPathsView,
        song_id: String,
        settings: &kba_bridge::AudioSettings,
        gains: Gains,
        mic_monitor: bool,
        key_shift: i32,
    ) -> Result<(), EngineError> {
        let Some(player) = self.ensure_player(settings) else {
            return Err(EngineError::Engine("音频引擎未启动".to_string()));
        };
        player.set_gains(gains);
        player.set_mic_monitor(mic_monitor);
        player.set_key_shift(key_shift);
        player.load(
            PathBuf::from(&paths.instrumental),
            paths.vocals.as_ref().map(PathBuf::from),
        )?;
        self.song_id = Some(song_id);
        self.preview = false;
        Ok(())
    }

    /// Loads a single file: a library preview or a saved work.
    #[allow(clippy::too_many_arguments)]
    pub fn load_file(
        &mut self,
        path: &str,
        song_id: String,
        settings: &kba_bridge::AudioSettings,
        gains: Gains,
        mic_monitor: bool,
        key_shift: i32,
    ) -> Result<(), EngineError> {
        let Some(player) = self.ensure_player(settings) else {
            return Err(EngineError::Engine("音频引擎未启动".to_string()));
        };
        player.set_gains(gains);
        player.set_mic_monitor(mic_monitor);
        player.set_key_shift(key_shift);
        player.load(PathBuf::from(path), None)?;
        self.song_id = Some(song_id);
        self.preview = false;
        Ok(())
    }

    pub fn play(&self) {
        if let Some(player) = self.player.as_ref() {
            player.play();
        }
    }

    pub fn pause(&self) {
        if let Some(player) = self.player.as_ref() {
            player.pause();
        }
    }

    pub fn stop(&self) {
        if let Some(player) = self.player.as_ref() {
            player.stop();
        }
    }

    /// Stops and releases the loaded audio so its stems and output stream can
    /// be freed, then forgets what this session described. The player handle is
    /// kept for the next load; the engine ignores the release while a take
    /// still needs the mix.
    pub fn release(&mut self) {
        self.stop();
        if let Some(player) = self.player.as_ref() {
            player.release();
        }
        self.song_id = None;
        self.preview = false;
        self.clear_snapshot();
    }

    pub fn toggle(&self) {
        let Some(player) = self.player.as_ref() else {
            return;
        };
        if self.snapshot.transport.playing {
            player.pause();
        } else {
            player.play();
        }
    }

    pub fn seek(&self, position_ms: u64) {
        if let Some(player) = self.player.as_ref() {
            player.seek(position_ms);
        }
    }

    pub fn seek_by(&self, delta_ms: i64) {
        let Some(player) = self.player.as_ref() else {
            return;
        };
        let duration = self.snapshot.transport.duration_ms;
        if duration == 0 {
            return;
        }
        let target =
            (self.snapshot.transport.position_ms as i64 + delta_ms).clamp(0, duration as i64);
        player.seek(target as u64);
    }

    pub fn set_gains(&self, gains: Gains) {
        if let Some(player) = self.player.as_ref() {
            player.set_gains(gains);
        }
    }

    pub fn set_key_shift(&self, semitones: i32) {
        if let Some(player) = self.player.as_ref() {
            player.set_key_shift(semitones);
        }
    }

    pub fn apply_audio_settings(&self, settings: &kba_bridge::AudioSettings) {
        if let Some(player) = self.player.as_ref() {
            player.set_mic_device(settings.preferred_mic.clone());
            player.set_input_latency_ms(settings.latency_ms);
        }
    }

    /// Forgets the last snapshot without touching the player.
    pub fn clear_snapshot(&mut self) {
        self.snapshot = PlayerSnapshot::default();
    }

    pub fn set_preview(&mut self, preview: bool) {
        self.preview = preview;
    }

    pub fn set_song_id(&mut self, song_id: Option<String>) {
        self.song_id = song_id;
    }
}

impl Default for PlaybackSession {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_session_starts_empty() {
        let session = PlaybackSession::new();
        assert!(session.player().is_none());
        assert_eq!(session.song_id(), None);
        assert!(!session.is_preview());
        assert!(!session.is_playing());
        assert_eq!(session.position_ms(), 0);
        assert_eq!(session.duration_ms(), 0);
        assert_eq!(*session.snapshot(), PlayerSnapshot::default());
    }

    #[test]
    fn song_and_preview_state_round_trip() {
        let mut session = PlaybackSession::new();
        session.set_song_id(Some("song-1".to_string()));
        session.set_preview(true);
        assert_eq!(session.song_id(), Some("song-1"));
        assert!(session.is_preview());

        session.set_preview(false);
        session.set_song_id(None);
        assert_eq!(session.song_id(), None);
        assert!(!session.is_preview());
    }

    #[test]
    fn transport_reads_come_from_the_snapshot() {
        let mut session = PlaybackSession::new();
        session.snapshot.transport.playing = true;
        session.snapshot.transport.position_ms = 12_000;
        session.snapshot.transport.duration_ms = 180_000;
        assert!(session.is_playing());
        assert_eq!(session.position_ms(), 12_000);
        assert_eq!(session.duration_ms(), 180_000);
    }

    #[test]
    fn clear_snapshot_resets_transport() {
        let mut session = PlaybackSession::new();
        session.snapshot.transport.playing = true;
        session.snapshot.transport.position_ms = 42;
        session.snapshot.transport.duration_ms = 99;
        session.clear_snapshot();
        assert!(!session.is_playing());
        assert_eq!(session.position_ms(), 0);
        assert_eq!(session.duration_ms(), 0);
        assert_eq!(*session.snapshot(), PlayerSnapshot::default());
    }

    #[test]
    fn release_forgets_song_preview_and_snapshot() {
        let mut session = PlaybackSession::new();
        session.set_song_id(Some("song-9".to_string()));
        session.set_preview(true);
        session.snapshot.transport.playing = true;
        session.snapshot.transport.position_ms = 4_200;
        session.snapshot.transport.duration_ms = 180_000;

        session.release();

        assert_eq!(session.song_id(), None);
        assert!(!session.is_preview());
        assert_eq!(*session.snapshot(), PlayerSnapshot::default());
    }

    #[test]
    fn release_without_a_player_is_a_noop() {
        let mut session = PlaybackSession::new();
        session.release();
        assert!(session.player().is_none());
        assert_eq!(session.song_id(), None);
        assert!(!session.is_preview());
        assert_eq!(*session.snapshot(), PlayerSnapshot::default());
    }

    #[test]
    fn actions_without_a_player_are_noops() {
        let mut session = PlaybackSession::new();
        assert!(!session.refresh());
        session.play();
        session.pause();
        session.stop();
        session.toggle();
        session.seek(1_000);
        session.seek_by(1_000);
        session.set_gains(Gains {
            microphone: 0.0,
            instrumental: 1.0,
            guide: 0.0,
        });
        session.set_key_shift(2);
        session.apply_audio_settings(&kba_bridge::AudioSettings::default());
    }
}
