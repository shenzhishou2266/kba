//! Request lifecycle for backend jobs.
//!
//! A [`TaskSlot`] tracks at most one in-flight request and hands out a
//! [`Ticket`] when it starts. The ticket carries the request's generation, so
//! a result that arrives after a newer request replaced it is discarded.

use std::sync::mpsc::Sender;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket<K> {
    key: K,
    generation: u64,
}

#[derive(Debug)]
struct Current<K> {
    key: K,
    generation: u64,
}

#[derive(Debug)]
pub struct TaskSlot<K> {
    generation: u64,
    current: Option<Current<K>>,
}

impl<K> Default for TaskSlot<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K> TaskSlot<K> {
    pub fn new() -> Self {
        Self {
            generation: 0,
            current: None,
        }
    }

    /// Starts a new request, replacing any current one. The previous ticket
    /// is invalidated because the generation moves on.
    pub fn begin(&mut self, key: K) -> Ticket<K>
    where
        K: Clone,
    {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.current = Some(Current {
            key: key.clone(),
            generation,
        });
        Ticket { key, generation }
    }

    /// Starts a request only when nothing is in flight.
    pub fn try_begin(&mut self, key: K) -> Option<Ticket<K>>
    where
        K: Clone,
    {
        if self.current.is_some() {
            None
        } else {
            Some(self.begin(key))
        }
    }

    /// Clears the slot for `ticket`, but only when it is still the current
    /// request. A stale result must not clear a newer request.
    pub fn finish(&mut self, ticket: &Ticket<K>)
    where
        K: PartialEq,
    {
        if self.is_current(ticket) {
            self.current = None;
        }
    }

    pub fn clear(&mut self) {
        self.current = None;
    }

    pub fn key(&self) -> Option<&K> {
        self.current.as_ref().map(|current| &current.key)
    }

    pub fn is_loading(&self) -> bool {
        self.current.is_some()
    }

    /// Whether `ticket` still belongs to the generation in the slot.
    pub fn is_current(&self, ticket: &Ticket<K>) -> bool
    where
        K: PartialEq,
    {
        self.current.as_ref().is_some_and(|current| {
            current.generation == ticket.generation && current.key == ticket.key
        })
    }
}

/// Runs `work` on a worker thread and sends its single result.
///
/// A closed channel simply ends the worker, matching the old one-shot spawns.
pub fn spawn<E: Send + 'static>(events: Sender<E>, work: impl FnOnce() -> E + Send + 'static) {
    std::thread::spawn(move || {
        let _ = events.send(work());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_tracks_the_current_request() {
        let mut slot = TaskSlot::new();
        let ticket = slot.begin("song-a".to_string());

        assert!(slot.is_current(&ticket));
        assert!(slot.is_loading());
        assert_eq!(slot.key().map(String::as_str), Some("song-a"));
    }

    #[test]
    fn newer_begin_invalidates_the_old_ticket() {
        let mut slot = TaskSlot::new();
        let old = slot.begin("song-a".to_string());
        let new = slot.begin("song-b".to_string());

        assert!(!slot.is_current(&old));
        assert!(slot.is_current(&new));
        assert_eq!(slot.key().map(String::as_str), Some("song-b"));
    }

    #[test]
    fn finish_clears_only_the_current_ticket() {
        let mut slot = TaskSlot::new();
        let old = slot.begin("song-a".to_string());
        let new = slot.begin("song-b".to_string());

        slot.finish(&old);
        assert!(slot.is_loading());
        assert_eq!(slot.key().map(String::as_str), Some("song-b"));

        slot.finish(&new);
        assert!(!slot.is_loading());
        assert_eq!(slot.key().map(String::as_str), None);
    }

    #[test]
    fn try_begin_refuses_while_a_request_is_in_flight() {
        let mut slot = TaskSlot::new();
        assert!(slot.try_begin("song-a".to_string()).is_some());
        assert!(slot.try_begin("song-b".to_string()).is_none());

        let ticket = slot.begin("song-c".to_string());
        slot.finish(&ticket);
        assert!(slot.try_begin("song-d".to_string()).is_some());
    }

    #[test]
    fn same_key_with_a_new_generation_invalidates_the_old_ticket() {
        let mut slot = TaskSlot::new();
        let old = slot.begin("song-a".to_string());
        let new = slot.begin("song-a".to_string());

        assert_eq!(old.key, new.key);
        assert_ne!(old.generation, new.generation);
        assert!(!slot.is_current(&old));
        assert!(slot.is_current(&new));
    }

    #[test]
    fn clear_removes_the_current_request() {
        let mut slot = TaskSlot::new();
        let ticket = slot.begin("song-a".to_string());

        slot.clear();
        assert!(!slot.is_loading());
        assert_eq!(slot.key().map(String::as_str), None);
        assert!(!slot.is_current(&ticket));
    }
}
