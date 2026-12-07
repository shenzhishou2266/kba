//! Request layer for backend resources.
//!
//! Each resource owns one [`TaskSlot`]: a request carries a generation, and a
//! result is only routed when its ticket is still the current one. The view
//! declares which resource and key it wants; it never compares tickets itself.
//!
//! The types here are pure Rust. Worker threads produce a [`RequestPayload`]
//! and [`spawn`] wraps it in whichever envelope the caller uses.

use std::sync::mpsc::Sender;

use kba_core::{AudioPathsView, LyricSegment, PlaylistView, ProfileView, RecordingView};

use crate::task_slot::{self, TaskSlot, Ticket};

/// Key carried by a ticket. The resource is part of the key so a ticket from
/// one slot can never look current in another, even when both are keyed by the
/// same song id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestKey {
    resource: Resource,
    song_id: Option<String>,
}

impl RequestKey {
    fn singleton(resource: Resource) -> Self {
        Self {
            resource,
            song_id: None,
        }
    }

    fn song(resource: Resource, song_id: &str) -> Self {
        Self {
            resource,
            song_id: Some(song_id.to_owned()),
        }
    }
}

/// A backend resource the view can request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    AudioPaths,
    SingLyrics,
    LibraryLyrics,
    WorksLyrics,
    Recordings,
    Profiles,
    Playlists,
    AudioSettings,
    InputDevices,
    CacheStats,
}

/// The three places lyrics are requested from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LyricsScope {
    Sing,
    Library,
    Works,
}

impl LyricsScope {
    fn resource(self) -> Resource {
        match self {
            Self::Sing => Resource::SingLyrics,
            Self::Library => Resource::LibraryLyrics,
            Self::Works => Resource::WorksLyrics,
        }
    }
}

/// A finished request, still tagged with the resource that produced it.
pub enum RequestPayload {
    AudioPaths {
        song_id: String,
        result: Result<AudioPathsView, String>,
    },
    Lyrics {
        scope: LyricsScope,
        song_id: String,
        result: Result<Vec<LyricSegment>, String>,
    },
    Recordings(Result<Vec<RecordingView>, String>),
    Profiles(Result<ProfileView, String>),
    Playlists(Result<Vec<PlaylistView>, String>),
    AudioSettings(kba_bridge::AudioSettings),
    InputDevices(Vec<String>),
    CacheStats(kba_bridge::CacheStatsView),
}

impl RequestPayload {
    /// The resource this payload belongs to. A result is never routed to a
    /// slot other than the one named here.
    pub fn resource(&self) -> Resource {
        match self {
            Self::AudioPaths { .. } => Resource::AudioPaths,
            Self::Lyrics { scope, .. } => scope.resource(),
            Self::Recordings(_) => Resource::Recordings,
            Self::Profiles(_) => Resource::Profiles,
            Self::Playlists(_) => Resource::Playlists,
            Self::AudioSettings(_) => Resource::AudioSettings,
            Self::InputDevices(_) => Resource::InputDevices,
            Self::CacheStats(_) => Resource::CacheStats,
        }
    }
}

/// One result travelling from a worker back to the view.
pub struct RequestEvent {
    pub ticket: Ticket<RequestKey>,
    pub payload: RequestPayload,
}

/// All in-flight requests the view owns.
pub struct Requests {
    audio_paths: TaskSlot<RequestKey>,
    sing_lyrics: TaskSlot<RequestKey>,
    library_lyrics: TaskSlot<RequestKey>,
    works_lyrics: TaskSlot<RequestKey>,
    recordings: TaskSlot<RequestKey>,
    profiles: TaskSlot<RequestKey>,
    playlists: TaskSlot<RequestKey>,
    audio_settings: TaskSlot<RequestKey>,
    input_devices: TaskSlot<RequestKey>,
    cache_stats: TaskSlot<RequestKey>,
    audio_settings_loaded: bool,
}

impl Default for Requests {
    fn default() -> Self {
        Self::new()
    }
}

impl Requests {
    pub fn new() -> Self {
        Self {
            audio_paths: TaskSlot::new(),
            sing_lyrics: TaskSlot::new(),
            library_lyrics: TaskSlot::new(),
            works_lyrics: TaskSlot::new(),
            recordings: TaskSlot::new(),
            profiles: TaskSlot::new(),
            playlists: TaskSlot::new(),
            audio_settings: TaskSlot::new(),
            input_devices: TaskSlot::new(),
            cache_stats: TaskSlot::new(),
            audio_settings_loaded: false,
        }
    }

    /// Starts an audio-path request unless the same song is already in flight.
    pub fn audio_paths(&mut self, song_id: &str) -> Option<Ticket<RequestKey>> {
        let key = RequestKey::song(Resource::AudioPaths, song_id);
        if self.audio_paths.key() == Some(&key) {
            return None;
        }
        Some(self.audio_paths.begin(key))
    }

    /// Starts a lyrics request for one of the three scopes. Empty song ids are
    /// ignored, and the same song in the same scope is deduplicated.
    pub fn lyrics(&mut self, scope: LyricsScope, song_id: &str) -> Option<Ticket<RequestKey>> {
        if song_id.is_empty() {
            return None;
        }
        let resource = scope.resource();
        let key = RequestKey::song(resource, song_id);
        let slot = self.slot_mut(resource);
        if slot.key() == Some(&key) {
            return None;
        }
        Some(slot.begin(key))
    }

    pub fn recordings(&mut self) -> Option<Ticket<RequestKey>> {
        self.recordings
            .try_begin(RequestKey::singleton(Resource::Recordings))
    }

    pub fn profiles(&mut self) -> Option<Ticket<RequestKey>> {
        self.profiles
            .try_begin(RequestKey::singleton(Resource::Profiles))
    }

    pub fn playlists(&mut self) -> Option<Ticket<RequestKey>> {
        self.playlists
            .try_begin(RequestKey::singleton(Resource::Playlists))
    }

    /// Fetches audio settings once, until the view records that they are
    /// loaded (or changed locally).
    pub fn audio_settings(&mut self) -> Option<Ticket<RequestKey>> {
        if self.audio_settings_loaded {
            return None;
        }
        self.audio_settings
            .try_begin(RequestKey::singleton(Resource::AudioSettings))
    }

    pub fn input_devices(&mut self) -> Option<Ticket<RequestKey>> {
        self.input_devices
            .try_begin(RequestKey::singleton(Resource::InputDevices))
    }

    pub fn cache_stats(&mut self) -> Option<Ticket<RequestKey>> {
        self.cache_stats
            .try_begin(RequestKey::singleton(Resource::CacheStats))
    }

    /// Invalidates any in-flight playlist read and starts a refresh after a
    /// mutation, so a stale read cannot land on top of the mutation result.
    pub fn playlists_mutation(&mut self) -> Ticket<RequestKey> {
        self.playlists
            .begin(RequestKey::singleton(Resource::Playlists))
    }

    pub fn audio_settings_loaded(&self) -> bool {
        self.audio_settings_loaded
    }

    pub fn mark_audio_settings_loaded(&mut self) {
        self.audio_settings_loaded = true;
    }

    pub fn is_loading(&self, resource: Resource) -> bool {
        self.slot(resource).is_loading()
    }

    pub fn clear(&mut self, resource: Resource) {
        self.slot_mut(resource).clear();
    }

    /// Accepts a result only when its ticket is still the current request for
    /// the payload's own resource. A stale result neither applies nor clears
    /// a newer request.
    pub fn accept(&mut self, event: RequestEvent) -> Option<RequestPayload> {
        let resource = event.payload.resource();
        let slot = self.slot_mut(resource);
        let current = slot.is_current(&event.ticket);
        slot.finish(&event.ticket);
        current.then_some(event.payload)
    }

    fn slot(&self, resource: Resource) -> &TaskSlot<RequestKey> {
        match resource {
            Resource::AudioPaths => &self.audio_paths,
            Resource::SingLyrics => &self.sing_lyrics,
            Resource::LibraryLyrics => &self.library_lyrics,
            Resource::WorksLyrics => &self.works_lyrics,
            Resource::Recordings => &self.recordings,
            Resource::Profiles => &self.profiles,
            Resource::Playlists => &self.playlists,
            Resource::AudioSettings => &self.audio_settings,
            Resource::InputDevices => &self.input_devices,
            Resource::CacheStats => &self.cache_stats,
        }
    }

    fn slot_mut(&mut self, resource: Resource) -> &mut TaskSlot<RequestKey> {
        match resource {
            Resource::AudioPaths => &mut self.audio_paths,
            Resource::SingLyrics => &mut self.sing_lyrics,
            Resource::LibraryLyrics => &mut self.library_lyrics,
            Resource::WorksLyrics => &mut self.works_lyrics,
            Resource::Recordings => &mut self.recordings,
            Resource::Profiles => &mut self.profiles,
            Resource::Playlists => &mut self.playlists,
            Resource::AudioSettings => &mut self.audio_settings,
            Resource::InputDevices => &mut self.input_devices,
            Resource::CacheStats => &mut self.cache_stats,
        }
    }
}

/// Runs `work` on a worker thread and delivers its payload wrapped in `E`.
pub fn spawn<E, F>(events: Sender<E>, ticket: Ticket<RequestKey>, work: F)
where
    E: From<RequestEvent> + Send + 'static,
    F: FnOnce() -> RequestPayload + Send + 'static,
{
    task_slot::spawn(events, move || {
        E::from(RequestEvent {
            ticket,
            payload: work(),
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lyrics_event(ticket: Ticket<RequestKey>, scope: LyricsScope, song_id: &str) -> RequestEvent {
        RequestEvent {
            ticket,
            payload: RequestPayload::Lyrics {
                scope,
                song_id: song_id.to_string(),
                result: Ok(Vec::new()),
            },
        }
    }

    fn playlist_event(ticket: Ticket<RequestKey>) -> RequestEvent {
        RequestEvent {
            ticket,
            payload: RequestPayload::Playlists(Ok(Vec::new())),
        }
    }

    #[test]
    fn same_key_deduplicates_while_in_flight() {
        let mut requests = Requests::new();
        let first = requests
            .lyrics(LyricsScope::Sing, "song-a")
            .expect("first request starts");

        assert!(requests.lyrics(LyricsScope::Sing, "song-a").is_none());
        assert!(requests.is_loading(Resource::SingLyrics));

        assert!(
            requests
                .accept(lyrics_event(first, LyricsScope::Sing, "song-a"))
                .is_some()
        );
        assert!(!requests.is_loading(Resource::SingLyrics));

        // Once the previous request finished, the same key can start again.
        assert!(requests.lyrics(LyricsScope::Sing, "song-a").is_some());
    }

    #[test]
    fn newer_request_invalidates_the_older_result() {
        let mut requests = Requests::new();
        let old = requests
            .lyrics(LyricsScope::Sing, "song-a")
            .expect("old request starts");
        let new = requests
            .lyrics(LyricsScope::Sing, "song-b")
            .expect("new request starts");

        assert!(
            requests
                .accept(lyrics_event(old, LyricsScope::Sing, "song-a"))
                .is_none()
        );
        assert!(requests.is_loading(Resource::SingLyrics));

        let accepted = requests
            .accept(lyrics_event(new, LyricsScope::Sing, "song-b"))
            .expect("current result is accepted");
        match accepted {
            RequestPayload::Lyrics { song_id, .. } => assert_eq!(song_id, "song-b"),
            _ => panic!("wrong payload routed"),
        }
        assert!(!requests.is_loading(Resource::SingLyrics));
    }

    #[test]
    fn results_route_to_their_own_resource() {
        let mut requests = Requests::new();
        let audio = requests
            .audio_paths("song-a")
            .expect("audio request starts");
        let lyrics = requests
            .lyrics(LyricsScope::Sing, "song-a")
            .expect("lyrics request starts");
        let recordings = requests.recordings().expect("recordings request starts");

        let audio_event = RequestEvent {
            ticket: audio,
            payload: RequestPayload::AudioPaths {
                song_id: "song-a".to_string(),
                result: Err("missing".to_string()),
            },
        };
        assert!(matches!(
            requests.accept(audio_event),
            Some(RequestPayload::AudioPaths { .. })
        ));

        // Routing a lyrics ticket to a different resource must do nothing.
        assert!(
            requests
                .accept(RequestEvent {
                    ticket: lyrics.clone(),
                    payload: RequestPayload::Recordings(Ok(Vec::new())),
                })
                .is_none()
        );

        assert!(requests.is_loading(Resource::SingLyrics));
        assert!(requests.is_loading(Resource::Recordings));
        assert!(!requests.is_loading(Resource::AudioPaths));

        assert!(matches!(
            requests.accept(lyrics_event(lyrics, LyricsScope::Sing, "song-a")),
            Some(RequestPayload::Lyrics { .. })
        ));
        assert!(matches!(
            requests.accept(RequestEvent {
                ticket: recordings,
                payload: RequestPayload::Recordings(Ok(Vec::new())),
            }),
            Some(RequestPayload::Recordings(Ok(_)))
        ));
    }

    #[test]
    fn a_ticket_only_matches_its_own_lyrics_scope() {
        let mut requests = Requests::new();
        let sing = requests
            .lyrics(LyricsScope::Sing, "song-a")
            .expect("sing request starts");
        let library = requests
            .lyrics(LyricsScope::Library, "song-a")
            .expect("library request starts");

        let wrong_scope = RequestEvent {
            ticket: sing.clone(),
            payload: RequestPayload::Lyrics {
                scope: LyricsScope::Library,
                song_id: "song-a".to_string(),
                result: Ok(Vec::new()),
            },
        };
        assert!(requests.accept(wrong_scope).is_none());
        assert!(requests.is_loading(Resource::SingLyrics));
        assert!(requests.is_loading(Resource::LibraryLyrics));

        assert!(matches!(
            requests.accept(lyrics_event(library, LyricsScope::Library, "song-a")),
            Some(RequestPayload::Lyrics {
                scope: LyricsScope::Library,
                ..
            })
        ));
    }

    #[test]
    fn forced_mutation_invalidates_an_in_flight_read() {
        let mut requests = Requests::new();
        let old = requests.playlists().expect("read starts");
        let new = requests.playlists_mutation();

        assert!(requests.accept(playlist_event(old)).is_none());
        assert!(requests.is_loading(Resource::Playlists));

        assert!(matches!(
            requests.accept(playlist_event(new)),
            Some(RequestPayload::Playlists(Ok(_)))
        ));
        assert!(!requests.is_loading(Resource::Playlists));
    }

    #[test]
    fn audio_settings_load_is_one_shot() {
        let mut requests = Requests::new();
        let ticket = requests.audio_settings().expect("first load starts");
        assert!(requests.audio_settings().is_none());

        requests.mark_audio_settings_loaded();
        assert!(requests.audio_settings().is_none());

        let event = RequestEvent {
            ticket,
            payload: RequestPayload::AudioSettings(kba_bridge::AudioSettings::default()),
        };
        assert!(matches!(
            requests.accept(event),
            Some(RequestPayload::AudioSettings(_))
        ));
        assert!(!requests.is_loading(Resource::AudioSettings));
    }

    #[test]
    fn empty_song_id_is_ignored() {
        let mut requests = Requests::new();
        assert!(requests.lyrics(LyricsScope::Library, "").is_none());
        assert!(!requests.is_loading(Resource::LibraryLyrics));
    }
}
