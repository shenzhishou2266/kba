//! Pitch math shared by the audio engine and the UI.
//!
//! Everything here is pure: frequencies in hertz, semitone offsets out. The
//! scoring model lives in [`crate::scoring`]; this module keeps the note
//! helpers used by the pitch graph and by the scoring windows.

/// Equal-tempered semitone offset with A4 (440 Hz) at 69.
pub fn frequency_to_semitone(hz: f32) -> f32 {
    12.0 * (hz / 440.0).log2() + 69.0
}

/// Display the singer's pitch in the reference octave so a male voice singing
/// an octave down still overlaps the guide line on the graph.
pub fn snap_to_reference_octave(reference_hz: f32, mic_hz: f32) -> f32 {
    let reference = frequency_to_semitone(reference_hz);
    let mic = frequency_to_semitone(mic_hz);
    let offset = ((mic - reference) / 12.0).round() * 12.0;
    440.0 * 2.0_f32.powf((mic - offset - 69.0) / 12.0)
}

/// Note name for a frequency, such as `A4` or `C#5`.
pub fn note_name(hz: f32) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let midi = (12.0 * (hz / 440.0).log2() + 69.0).round() as i32;
    format!("{}{}", NAMES[midi.rem_euclid(12) as usize], midi / 12 - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a4_is_semitone_69() {
        assert!((frequency_to_semitone(440.0) - 69.0).abs() < 1e-5);
    }

    #[test]
    fn a5_is_semitone_81() {
        assert!((frequency_to_semitone(880.0) - 81.0).abs() < 1e-5);
    }

    #[test]
    fn snap_keeps_a_male_octave_down_voice_on_the_reference_octave() {
        let snapped = snap_to_reference_octave(440.0, 220.0);
        assert!((snapped - 440.0).abs() < 1e-3, "snapped = {snapped}");
        // A voice already on the reference octave is left alone.
        let same = snap_to_reference_octave(440.0, 440.0);
        assert!((same - 440.0).abs() < 1e-3, "same = {same}");
    }

    #[test]
    fn note_names_include_octave_and_sharps() {
        assert_eq!(note_name(440.0), "A4");
        assert_eq!(note_name(261.63), "C4");
        assert!(note_name(277.18).starts_with("C#"));
    }
}
