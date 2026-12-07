//! Overlay stack: which transient panels are open, their draw priority and the
//! navigation/close rules that keep payloads from leaking between screens.
//!
//! The host only tracks *existence*. Each screen still owns the payload
//! (`SongMenu`, `Entity<TextInput>`, `LeaderboardRecordingFilter`, ...) and is
//! responsible for opening/closing the matching id whenever it sets/clears it.

/// The nine overlay classes, declared low priority to high.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum OverlayId {
    Mixer,
    Queue,
    SongMenu,
    SingMenu,
    LeaderboardRecordings,
    AudioSettings,
    PlaylistRename,
    RecordingRename,
    SavePrompt,
}

impl OverlayId {
    /// Fixed draw order: later entries paint above earlier ones.
    #[allow(dead_code)] // Public vocabulary for S11b's Esc/priority work.
    pub(crate) const ALL: [Self; 9] = [
        Self::Mixer,
        Self::Queue,
        Self::SongMenu,
        Self::SingMenu,
        Self::LeaderboardRecordings,
        Self::AudioSettings,
        Self::PlaylistRename,
        Self::RecordingRename,
        Self::SavePrompt,
    ];

    /// Position in [`Self::ALL`]; useful for tests and for callers that sort.
    #[allow(dead_code)] // Public vocabulary for S11b's Esc/priority work.
    pub(crate) const fn rank(self) -> u8 {
        match self {
            Self::Mixer => 0,
            Self::Queue => 1,
            Self::SongMenu => 2,
            Self::SingMenu => 3,
            Self::LeaderboardRecordings => 4,
            Self::AudioSettings => 5,
            Self::PlaylistRename => 6,
            Self::RecordingRename => 7,
            Self::SavePrompt => 8,
        }
    }

    /// The four panels that behave as one mutually-exclusive group.
    pub(crate) const fn is_menu_group(self) -> bool {
        matches!(
            self,
            Self::Mixer | Self::Queue | Self::SongMenu | Self::SingMenu
        )
    }
}

/// An ordered stack of open overlays. The last element is the most recently
/// opened one; rendering uses [`OverlayId::ALL`] for the stable paint order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OverlayHost {
    stack: Vec<OverlayId>,
}

impl OverlayHost {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Opens `id`, moving an existing entry to the top instead of duplicating
    /// it. Opening a menu-group panel closes the other three.
    ///
    /// Returns whether the stack changed.
    pub(crate) fn open(&mut self, id: OverlayId) -> bool {
        let before = self.stack.clone();
        if id.is_menu_group() {
            self.stack
                .retain(|open| !open.is_menu_group() || *open == id);
        }
        if let Some(position) = self.stack.iter().position(|open| *open == id) {
            self.stack.remove(position);
        }
        self.stack.push(id);
        self.stack != before
    }

    /// Closes `id` if present. Returns whether it was open.
    pub(crate) fn close(&mut self, id: OverlayId) -> bool {
        let before = self.stack.len();
        self.stack.retain(|open| *open != id);
        self.stack.len() != before
    }

    /// Closes and returns the most recently opened overlay.
    #[allow(dead_code)] // Esc binding lands in S11b.
    pub(crate) fn close_top(&mut self) -> Option<OverlayId> {
        self.stack.pop()
    }

    /// Closes everything except the blocking save prompt. Returns the closed
    /// ids in stack order so the caller can clear their payloads.
    pub(crate) fn dismiss_transient(&mut self) -> Vec<OverlayId> {
        let mut closed = Vec::new();
        self.stack.retain(|id| {
            if *id == OverlayId::SavePrompt {
                true
            } else {
                closed.push(*id);
                false
            }
        });
        closed
    }

    pub(crate) fn is_open(&self, id: OverlayId) -> bool {
        self.stack.contains(&id)
    }

    #[allow(dead_code)] // Used by S11b and the host tests.
    pub(crate) fn top(&self) -> Option<OverlayId> {
        self.stack.last().copied()
    }

    /// Current stack, low (oldest) to high (newest).
    #[allow(dead_code)] // Used by S11b and the host tests.
    pub(crate) fn order(&self) -> &[OverlayId] {
        &self.stack
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_and_close_track_membership() {
        let mut host = OverlayHost::new();
        assert!(!host.is_open(OverlayId::Queue));
        assert!(host.open(OverlayId::Queue));
        assert!(host.is_open(OverlayId::Queue));
        assert!(host.close(OverlayId::Queue));
        assert!(!host.is_open(OverlayId::Queue));
        assert!(!host.close(OverlayId::Queue));
    }

    #[test]
    fn repeated_open_does_not_duplicate() {
        let mut host = OverlayHost::new();
        assert!(host.open(OverlayId::AudioSettings));
        assert!(!host.open(OverlayId::AudioSettings));
        assert_eq!(host.order(), &[OverlayId::AudioSettings]);
    }

    #[test]
    fn open_moves_an_existing_overlay_to_the_top() {
        let mut host = OverlayHost::new();
        host.open(OverlayId::AudioSettings);
        host.open(OverlayId::LeaderboardRecordings);
        host.open(OverlayId::AudioSettings);
        assert_eq!(
            host.order(),
            &[OverlayId::LeaderboardRecordings, OverlayId::AudioSettings]
        );
        assert_eq!(host.top(), Some(OverlayId::AudioSettings));
    }

    #[test]
    fn top_and_order_follow_open_sequence() {
        let mut host = OverlayHost::new();
        host.open(OverlayId::Mixer);
        host.open(OverlayId::AudioSettings);
        assert_eq!(host.top(), Some(OverlayId::AudioSettings));
        assert_eq!(host.order(), &[OverlayId::Mixer, OverlayId::AudioSettings]);
    }

    #[test]
    fn menu_group_is_mutually_exclusive() {
        let mut host = OverlayHost::new();
        host.open(OverlayId::Mixer);
        host.open(OverlayId::Queue);
        assert!(!host.is_open(OverlayId::Mixer));
        assert!(host.is_open(OverlayId::Queue));

        host.open(OverlayId::SongMenu);
        assert!(!host.is_open(OverlayId::Queue));
        assert!(host.is_open(OverlayId::SongMenu));

        host.open(OverlayId::SingMenu);
        assert!(!host.is_open(OverlayId::SongMenu));
        assert!(host.is_open(OverlayId::SingMenu));
        assert_eq!(host.order(), &[OverlayId::SingMenu]);
    }

    #[test]
    fn non_menu_overlays_do_not_evict_each_other() {
        let mut host = OverlayHost::new();
        host.open(OverlayId::Queue);
        host.open(OverlayId::AudioSettings);
        host.open(OverlayId::PlaylistRename);
        assert!(host.is_open(OverlayId::Queue));
        assert!(host.is_open(OverlayId::AudioSettings));
        assert!(host.is_open(OverlayId::PlaylistRename));
    }

    #[test]
    fn save_prompt_survives_dismiss_transient() {
        let mut host = OverlayHost::new();
        host.open(OverlayId::Mixer);
        host.open(OverlayId::SavePrompt);
        host.open(OverlayId::PlaylistRename);

        let closed = host.dismiss_transient();
        assert!(!host.is_open(OverlayId::Mixer));
        assert!(!host.is_open(OverlayId::PlaylistRename));
        assert!(host.is_open(OverlayId::SavePrompt));
        assert_eq!(host.order(), &[OverlayId::SavePrompt]);
        assert_eq!(closed, vec![OverlayId::Mixer, OverlayId::PlaylistRename]);
    }

    #[test]
    fn dismiss_transient_returns_every_closed_id() {
        let mut host = OverlayHost::new();
        host.open(OverlayId::Queue);
        host.open(OverlayId::SongMenu);
        host.open(OverlayId::AudioSettings);
        host.open(OverlayId::LeaderboardRecordings);

        let closed = host.dismiss_transient();
        assert_eq!(
            closed,
            vec![
                OverlayId::SongMenu,
                OverlayId::AudioSettings,
                OverlayId::LeaderboardRecordings,
            ]
        );
        assert!(host.order().is_empty());
    }

    #[test]
    fn priority_matches_fixed_constant_order() {
        let ranks: Vec<u8> = OverlayId::ALL.iter().map(|id| id.rank()).collect();
        assert_eq!(ranks, (0..9).collect::<Vec<u8>>());
        assert_eq!(
            OverlayId::ALL,
            [
                OverlayId::Mixer,
                OverlayId::Queue,
                OverlayId::SongMenu,
                OverlayId::SingMenu,
                OverlayId::LeaderboardRecordings,
                OverlayId::AudioSettings,
                OverlayId::PlaylistRename,
                OverlayId::RecordingRename,
                OverlayId::SavePrompt,
            ]
        );
    }

    #[test]
    fn close_top_is_safe_on_an_empty_stack() {
        let mut host = OverlayHost::new();
        assert_eq!(host.close_top(), None);
        assert!(host.order().is_empty());
    }

    #[test]
    fn close_top_removes_only_the_top() {
        let mut host = OverlayHost::new();
        host.open(OverlayId::Queue);
        host.open(OverlayId::AudioSettings);
        assert_eq!(host.close_top(), Some(OverlayId::AudioSettings));
        assert_eq!(host.order(), &[OverlayId::Queue]);
        assert!(host.is_open(OverlayId::Queue));
    }
}
