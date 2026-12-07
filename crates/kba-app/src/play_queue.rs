//! Manual play queue: ordering, cursor and loop policy.
//!
//! This module owns the queue's *policy* only: which item is current, what the
//! next/previous item is, and what should happen when a track ends. Playback
//! routing (loading a song, replaying, toggling the player) stays in
//! `RootView`, so everything here is pure and unit-testable without GPUI or
//! the audio engine.

/// How the library player advances after a track finishes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoopMode {
    PlayOnce,
    Single,
    #[default]
    Sequential,
    ListLoop,
    Shuffle,
}

impl LoopMode {
    pub fn next(self) -> Self {
        match self {
            Self::PlayOnce => Self::Single,
            Self::Single => Self::Sequential,
            Self::Sequential => Self::ListLoop,
            Self::ListLoop => Self::Shuffle,
            Self::Shuffle => Self::PlayOnce,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PlayOnce => "单曲播放",
            Self::Single => "单曲循环",
            Self::Sequential => "顺序播放",
            Self::ListLoop => "列表循环",
            Self::Shuffle => "随机播放",
        }
    }
}

/// What `RootView` should do once the current track ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndAction {
    /// Leave the player where it is (the UI offers a replay button).
    Stop,
    /// Seek to the start and play again.
    Replay,
    /// Advance to the next queued item, if any.
    PlayNext,
    /// Pick a random queued item; the caller falls back to `PlayNext` when
    /// there is nothing to shuffle.
    Shuffle,
    /// Wrap to the first queued item.
    RestartList,
}

/// Ordered song ids plus the current position and loop mode.
#[derive(Clone, Debug, Default)]
pub struct PlayQueue {
    items: Vec<String>,
    cursor: Option<usize>,
    loop_mode: LoopMode,
}

impl PlayQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn items(&self) -> &[String] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn index(&self) -> Option<usize> {
        self.cursor
    }

    pub fn loop_mode(&self) -> LoopMode {
        self.loop_mode
    }

    /// The id under the cursor, if any.
    #[allow(dead_code)] // Part of the queue's public surface; exercised by tests.
    pub fn current(&self) -> Option<&str> {
        self.cursor
            .and_then(|index| self.items.get(index))
            .map(String::as_str)
    }

    /// Append `id` unless it is already queued. Returns whether it was added.
    pub fn enqueue(&mut self, id: String) -> bool {
        if self.items.iter().any(|queued| queued == &id) {
            return false;
        }
        self.items.push(id);
        true
    }

    /// Point the cursor at `id`, or clear it when `id` is not queued.
    pub fn set_current_to_id(&mut self, id: &str) {
        self.cursor = self.items.iter().position(|queued| queued == id);
    }

    /// Replace the queue (for example when a playlist is loaded), starting at
    /// the first item.
    pub fn load(&mut self, items: Vec<String>) {
        self.cursor = (!items.is_empty()).then_some(0);
        self.items = items;
    }

    /// Remove the item at `index`, keeping the cursor on the same song where
    /// possible. Returns whether anything was removed.
    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.items.len() {
            return false;
        }
        self.items.remove(index);
        match self.cursor {
            Some(current) if current == index => self.cursor = None,
            Some(current) if current > index => self.cursor = Some(current - 1),
            _ => {}
        }
        true
    }

    /// Move the item at `source` so it sits at `target`, preserving the
    /// current song's cursor position.
    pub fn move_to(&mut self, source: usize, target: usize) -> bool {
        if source >= self.items.len() || target >= self.items.len() || source == target {
            return false;
        }
        let current_id = self.cursor.and_then(|index| self.items.get(index).cloned());
        let id = self.items.remove(source);
        self.items.insert(target, id);
        self.cursor = current_id.and_then(|id| self.items.iter().position(|queued| queued == &id));
        true
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.cursor = None;
    }

    /// Drop every item but leave the cursor untouched.
    ///
    /// Closing the library player clears its queue without resetting the
    /// position, so preserve that quirk here.
    pub fn clear_items(&mut self) {
        self.items.clear();
    }

    /// Select the item at `index` and return its id.
    pub fn select(&mut self, index: usize) -> Option<String> {
        let id = self.items.get(index)?.clone();
        self.cursor = Some(index);
        Some(id)
    }

    /// Step backwards, if there is an earlier item.
    pub fn previous(&mut self) -> Option<(usize, String)> {
        let index = self.cursor?.checked_sub(1)?;
        let id = self.items.get(index)?.clone();
        self.cursor = Some(index);
        Some((index, id))
    }

    /// Step forwards. With no cursor set, a non-empty queue starts at zero.
    pub fn next(&mut self) -> Option<(usize, String)> {
        let index = match self.cursor {
            Some(current) => current.checked_add(1)?,
            None if !self.items.is_empty() => 0,
            None => return None,
        };
        let id = self.items.get(index)?.clone();
        self.cursor = Some(index);
        Some((index, id))
    }

    /// Pick a random item other than the current one, except that a single
    /// item queue always replays itself. `seed` is the caller's clock value.
    pub fn shuffle_next(&mut self, seed: usize) -> Option<(usize, String)> {
        if self.items.is_empty() {
            return None;
        }
        let index = if self.items.len() == 1 {
            0
        } else {
            let candidates: Vec<usize> = (0..self.items.len())
                .filter(|index| Some(*index) != self.cursor)
                .collect();
            if candidates.is_empty() {
                return None;
            }
            candidates[seed % candidates.len()]
        };
        let id = self.items[index].clone();
        self.cursor = Some(index);
        Some((index, id))
    }

    /// Wrap back to the first item, if the queue is non-empty.
    pub fn restart(&mut self) -> Option<(usize, String)> {
        let id = self.items.first()?.clone();
        self.cursor = Some(0);
        Some((0, id))
    }

    pub fn can_previous(&self) -> bool {
        self.cursor.is_some_and(|index| index > 0)
    }

    pub fn can_next(&self) -> bool {
        match self.cursor {
            Some(index) => index + 1 < self.items.len(),
            None => !self.items.is_empty(),
        }
    }

    pub fn cycle_loop_mode(&mut self) -> LoopMode {
        self.loop_mode = self.loop_mode.next();
        self.loop_mode
    }

    /// Decide what to do when the current track ends.
    ///
    /// `allow_queue_navigation` is false outside library playback (for example
    /// on the sing screen), where sequential and list-loop modes must stop
    /// instead of advancing the library queue.
    pub fn end_action(&self, allow_queue_navigation: bool) -> EndAction {
        match self.loop_mode {
            LoopMode::PlayOnce => EndAction::Stop,
            LoopMode::Single => EndAction::Replay,
            LoopMode::Shuffle => EndAction::Shuffle,
            LoopMode::Sequential => {
                if allow_queue_navigation {
                    EndAction::PlayNext
                } else {
                    EndAction::Stop
                }
            }
            LoopMode::ListLoop => {
                if !allow_queue_navigation {
                    EndAction::Stop
                } else if self.can_next() {
                    EndAction::PlayNext
                } else if self.items.is_empty() {
                    EndAction::Stop
                } else {
                    EndAction::RestartList
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(ids: &[&str]) -> PlayQueue {
        let mut queue = PlayQueue::new();
        for id in ids {
            assert!(queue.enqueue((*id).to_string()));
        }
        queue
    }

    fn queue_with_mode(ids: &[&str], mode: LoopMode) -> PlayQueue {
        let mut queue = queue(ids);
        while queue.loop_mode() != mode {
            queue.cycle_loop_mode();
        }
        queue
    }

    fn ids(queue: &PlayQueue) -> Vec<&str> {
        queue.items().iter().map(String::as_str).collect()
    }

    fn select(queue: &mut PlayQueue, index: usize) {
        assert!(queue.select(index).is_some());
    }

    #[test]
    fn enqueue_rejects_duplicates() {
        let mut queue = PlayQueue::new();
        assert!(queue.enqueue("a".to_string()));
        assert!(!queue.enqueue("a".to_string()));
        assert_eq!(ids(&queue), vec!["a"]);
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn remove_adjusts_cursor_for_before_current_and_after() {
        let mut queue = queue(&["a", "b", "c"]);
        select(&mut queue, 1);

        // Removing an item before the current one shifts the cursor down.
        assert!(queue.remove(0));
        assert_eq!(ids(&queue), vec!["b", "c"]);
        assert_eq!(queue.index(), Some(0));
        assert_eq!(queue.current(), Some("b"));

        // Removing an item after the current one leaves the cursor alone.
        assert!(queue.remove(1));
        assert_eq!(ids(&queue), vec!["b"]);
        assert_eq!(queue.index(), Some(0));

        // Removing the current item clears the cursor.
        assert!(queue.remove(0));
        assert!(queue.is_empty());
        assert_eq!(queue.index(), None);
        assert_eq!(queue.current(), None);

        assert!(!queue.remove(0));
    }

    #[test]
    fn move_current_preserves_cursor_song() {
        let mut queue = queue(&["a", "b", "c"]);
        select(&mut queue, 1);

        assert!(queue.move_to(1, 0));
        assert_eq!(ids(&queue), vec!["b", "a", "c"]);
        assert_eq!(queue.index(), Some(0));
        assert_eq!(queue.current(), Some("b"));

        assert!(queue.move_to(0, 2));
        assert_eq!(ids(&queue), vec!["a", "c", "b"]);
        assert_eq!(queue.index(), Some(2));
        assert_eq!(queue.current(), Some("b"));

        assert!(!queue.move_to(0, 0));
        assert!(!queue.move_to(0, 9));
    }

    #[test]
    fn clear_empties_items_and_cursor() {
        let mut queue = queue(&["a", "b"]);
        select(&mut queue, 1);
        queue.clear();
        assert!(queue.is_empty());
        assert_eq!(queue.index(), None);
        assert_eq!(queue.current(), None);
    }

    #[test]
    fn clear_items_keeps_cursor_for_close_player_quirk() {
        let mut queue = queue(&["a", "b"]);
        select(&mut queue, 1);
        queue.clear_items();
        assert!(queue.is_empty());
        assert_eq!(queue.index(), Some(1));
        assert_eq!(queue.current(), None);
    }

    #[test]
    fn load_starts_at_first_item() {
        let mut queue = PlayQueue::new();
        queue.load(vec!["x".to_string(), "y".to_string()]);
        assert_eq!(queue.index(), Some(0));
        assert_eq!(queue.current(), Some("x"));

        queue.load(Vec::new());
        assert_eq!(queue.index(), None);
    }

    #[test]
    fn set_current_to_id_tracks_queue_membership() {
        let mut queue = queue(&["a", "b"]);
        queue.set_current_to_id("b");
        assert_eq!(queue.index(), Some(1));
        queue.set_current_to_id("missing");
        assert_eq!(queue.index(), None);
    }

    #[test]
    fn navigation_on_empty_queue() {
        let mut queue = PlayQueue::new();
        assert!(!queue.can_previous());
        assert!(!queue.can_next());
        assert_eq!(queue.next(), None);
        assert_eq!(queue.previous(), None);
        assert_eq!(queue.current(), None);
    }

    #[test]
    fn navigation_from_unset_cursor_starts_at_first() {
        let mut queue = queue(&["a", "b", "c"]);
        assert_eq!(queue.index(), None);
        assert!(!queue.can_previous());
        assert!(queue.can_next());
        assert_eq!(queue.next(), Some((0, "a".to_string())));
    }

    #[test]
    fn navigation_in_the_middle_and_at_the_end() {
        let mut queue = queue(&["a", "b", "c"]);
        select(&mut queue, 1);
        assert!(queue.can_previous());
        assert!(queue.can_next());
        assert_eq!(queue.next(), Some((2, "c".to_string())));
        assert_eq!(queue.index(), Some(2));

        assert!(queue.can_previous());
        assert!(!queue.can_next());
        assert_eq!(queue.next(), None);
        assert_eq!(queue.index(), Some(2));

        assert_eq!(queue.previous(), Some((1, "b".to_string())));
        assert_eq!(queue.index(), Some(1));
    }

    #[test]
    fn shuffle_single_item_replays_itself() {
        let mut queue = queue(&["a"]);
        select(&mut queue, 0);
        assert_eq!(queue.shuffle_next(42), Some((0, "a".to_string())));
        assert_eq!(queue.index(), Some(0));
    }

    #[test]
    fn shuffle_excludes_current_item_and_is_seed_deterministic() {
        let mut queue = queue(&["a", "b", "c"]);
        select(&mut queue, 1);

        // Candidates are [0, 2]; seed % 2 picks the position in that list.
        assert_eq!(queue.shuffle_next(0), Some((0, "a".to_string())));
        select(&mut queue, 1);
        assert_eq!(queue.shuffle_next(1), Some((2, "c".to_string())));

        for seed in 0..32 {
            select(&mut queue, 1);
            let (index, id) = queue.shuffle_next(seed).expect("candidate exists");
            assert_ne!(index, 1);
            assert_ne!(id, "b");
        }
    }

    #[test]
    fn shuffle_on_empty_queue_returns_none() {
        let mut queue = PlayQueue::new();
        assert_eq!(queue.shuffle_next(0), None);
    }

    #[test]
    fn end_action_play_once_and_single() {
        let queue = queue_with_mode(&["a", "b"], LoopMode::PlayOnce);
        assert_eq!(queue.end_action(true), EndAction::Stop);
        assert_eq!(queue.end_action(false), EndAction::Stop);

        let queue = queue_with_mode(&["a", "b"], LoopMode::Single);
        assert_eq!(queue.end_action(true), EndAction::Replay);
        assert_eq!(queue.end_action(false), EndAction::Replay);
    }

    #[test]
    fn end_action_sequential_respects_queue_navigation() {
        let queue = queue_with_mode(&["a", "b"], LoopMode::Sequential);
        assert_eq!(queue.end_action(true), EndAction::PlayNext);
        assert_eq!(queue.end_action(false), EndAction::Stop);
    }

    #[test]
    fn end_action_shuffle_ignores_queue_navigation() {
        let queue = queue_with_mode(&["a", "b"], LoopMode::Shuffle);
        assert_eq!(queue.end_action(true), EndAction::Shuffle);
        assert_eq!(queue.end_action(false), EndAction::Shuffle);
    }

    #[test]
    fn end_action_list_loop_wraps_or_stops() {
        let mut queue = queue_with_mode(&["a", "b"], LoopMode::ListLoop);
        select(&mut queue, 0);
        assert_eq!(queue.end_action(true), EndAction::PlayNext);
        assert_eq!(queue.end_action(false), EndAction::Stop);

        select(&mut queue, 1);
        assert_eq!(queue.end_action(true), EndAction::RestartList);
        assert_eq!(queue.end_action(false), EndAction::Stop);

        let empty = queue_with_mode(&[], LoopMode::ListLoop);
        assert_eq!(empty.end_action(true), EndAction::Stop);
    }

    #[test]
    fn list_loop_restart_wraps_to_first_item() {
        let mut queue = queue_with_mode(&["a", "b"], LoopMode::ListLoop);
        select(&mut queue, 1);
        assert_eq!(queue.end_action(true), EndAction::RestartList);
        assert_eq!(queue.restart(), Some((0, "a".to_string())));
        assert_eq!(queue.index(), Some(0));
        assert_eq!(queue.current(), Some("a"));
    }

    #[test]
    fn list_loop_restart_on_empty_queue_returns_none() {
        let mut queue = PlayQueue::new();
        assert_eq!(queue.restart(), None);
        assert_eq!(queue.index(), None);
    }

    #[test]
    fn cycle_loop_mode_visits_every_mode() {
        let mut queue = PlayQueue::new();
        assert_eq!(queue.loop_mode(), LoopMode::Sequential);

        let mut seen = Vec::new();
        for _ in 0..5 {
            seen.push(queue.cycle_loop_mode());
        }
        assert_eq!(
            seen,
            vec![
                LoopMode::ListLoop,
                LoopMode::Shuffle,
                LoopMode::PlayOnce,
                LoopMode::Single,
                LoopMode::Sequential,
            ]
        );
    }
}
