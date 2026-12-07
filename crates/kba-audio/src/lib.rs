//! Audio engine: decode -> resample -> per-stem gain -> mix -> device.
//!
//! One dedicated thread owns the CPAL streams. The UI sends commands and reads
//! an atomic snapshot; audio callbacks never allocate and never touch disk.
//!
//! Stems are decoded with Symphonia and linearly resampled to the output
//! device's sample rate. Linear interpolation is intentional for this first
//! pass; a band-limited resampler can replace it later without changing the
//! public API.
//!
//! Module split:
//! - `engine`: `Player` facade, commands, and the control thread.
//! - `state`: `Shared` atomics and `PlayerSnapshot` reading.
//! - `stem`: Symphonia decoding and sample-rate conversion.
//! - `mixer`: pitch ratios, granular shifting, frame mixing, output callback.
//! - `latency`: calibration state machine and test tone.
//! - `device`: CPAL stream construction and device selection.
//! - `recording`: device-free take export (WAV/FLAC/sidecar).
//! - `save`: the Engine-owned save worker and its generation/cancel state.
//! - `pitch`: pitch detection, reference track, and live scoring.

mod device;
mod engine;
mod latency;
mod mixer;
mod pitch;
mod recording;
mod rhythm;
mod save;
mod state;
mod stem;
mod take_score;

pub use engine::Player;
pub use state::{
    EngineError, MicrophoneSnapshot, MixSnapshot, PitchSnapshot, PlayerSnapshot, PlayerStatus,
    RecordingResult, ReferencePitchPoint, ReviewLoad, SaveStage, TakeSnapshot, TakeSummary,
    TransportSnapshot,
};
