//! Sound effects (FR-26): short tones for game events, made in code (no audio files).
//!
//! [`Cue`] and [`notes`] are always built and tested; the [`Speaker`] plays them through
//! `rodio` only with the `sound` cargo feature (on Linux it links ALSA). Without the feature,
//! or without an output device, the speaker is silent and the app says so on the mute key.

use std::time::Duration;

/// A game event with a sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    /// The cards were dealt.
    Deal,
    /// Someone played cards onto the pile.
    Play,
    /// It became your turn.
    Turn,
    /// Someone called bluff.
    Challenge,
    /// Someone cleared the floor (Seep).
    Sweep,
    /// A thulla stopped the trick and someone picked it up (Bhabhi).
    Thulla,
    /// You won.
    Win,
    /// Someone else won.
    Lose,
}

/// One tone of a cue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Note {
    /// Pitch in hertz.
    pub hz: u16,
    /// When it starts, from the cue's start.
    pub at_ms: u16,
    /// How long it sounds.
    pub len_ms: u16,
}

const fn note(hz: u16, at_ms: u16, len_ms: u16) -> Note {
    Note { hz, at_ms, len_ms }
}

const DEAL: [Note; 3] = [note(523, 0, 60), note(659, 70, 60), note(784, 140, 60)];
const PLAY: [Note; 1] = [note(330, 0, 50)];
const TURN: [Note; 2] = [note(880, 0, 90), note(1175, 110, 120)];
const CHALLENGE: [Note; 2] = [note(440, 0, 120), note(311, 140, 220)];
const SWEEP: [Note; 3] = [note(988, 0, 70), note(1319, 80, 70), note(1760, 160, 160)];
const THULLA: [Note; 3] = [note(698, 0, 60), note(523, 70, 60), note(349, 140, 200)];
const WIN: [Note; 4] = [
    note(523, 0, 120),
    note(659, 130, 120),
    note(784, 260, 120),
    note(1047, 390, 300),
];
const LOSE: [Note; 3] = [note(392, 0, 180), note(330, 200, 180), note(262, 400, 320)];

/// The tones of `cue`.
pub fn notes(cue: Cue) -> &'static [Note] {
    match cue {
        Cue::Deal => &DEAL,
        Cue::Play => &PLAY,
        Cue::Turn => &TURN,
        Cue::Challenge => &CHALLENGE,
        Cue::Sweep => &SWEEP,
        Cue::Thulla => &THULLA,
        Cue::Win => &WIN,
        Cue::Lose => &LOSE,
    }
}

/// How long `cue` lasts.
pub fn length(cue: Cue) -> Duration {
    let end = notes(cue)
        .iter()
        .map(|n| u64::from(n.at_ms) + u64::from(n.len_ms))
        .max()
        .unwrap_or(0);
    Duration::from_millis(end)
}

/// The audio output, if this build has sound and the device opened.
pub struct Speaker {
    #[cfg(feature = "sound")]
    sink: Option<rodio::MixerDeviceSink>,
}

impl std::fmt::Debug for Speaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Speaker")
            .field("available", &self.available())
            .finish()
    }
}

impl Speaker {
    /// Opens the default output device; silent if this build has no sound or there is no
    /// device. Open it before the terminal UI starts: the audio library may print to stderr
    /// while it looks for a device.
    pub fn open() -> Speaker {
        #[cfg(feature = "sound")]
        {
            let sink = rodio::DeviceSinkBuilder::open_default_sink()
                .ok()
                .map(|mut sink| {
                    sink.log_on_drop(false);
                    sink
                });
            Speaker { sink }
        }
        #[cfg(not(feature = "sound"))]
        Speaker::silent()
    }

    /// A speaker that plays nothing.
    pub fn silent() -> Speaker {
        Speaker {
            #[cfg(feature = "sound")]
            sink: None,
        }
    }

    /// Cues are heard.
    pub fn available(&self) -> bool {
        #[cfg(feature = "sound")]
        return self.sink.is_some();
        #[cfg(not(feature = "sound"))]
        false
    }

    /// Plays `cue` without waiting for it; cues may overlap.
    pub fn play(&self, cue: Cue) {
        #[cfg(feature = "sound")]
        if let Some(sink) = &self.sink {
            use rodio::source::{SineWave, Source};
            for n in notes(cue) {
                let len = Duration::from_millis(u64::from(n.len_ms));
                let tone = SineWave::new(f32::from(n.hz))
                    .take_duration(len)
                    .fade_out(len)
                    .amplify(0.15)
                    .delay(Duration::from_millis(u64::from(n.at_ms)));
                sink.mixer().add(tone);
            }
        }
        #[cfg(not(feature = "sound"))]
        let _ = cue;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Cue; 8] = [
        Cue::Deal,
        Cue::Play,
        Cue::Turn,
        Cue::Challenge,
        Cue::Sweep,
        Cue::Thulla,
        Cue::Win,
        Cue::Lose,
    ];

    #[test]
    fn cues_are_short_audible_and_distinct() {
        for cue in ALL {
            let tones = notes(cue);
            assert!(!tones.is_empty(), "{cue:?}");
            assert!(length(cue) <= Duration::from_secs(1), "{cue:?}");
            assert!(tones
                .iter()
                .all(|n| (200..=2000).contains(&n.hz) && n.len_ms > 0));
            for other in ALL {
                assert!(
                    cue == other || notes(cue) != notes(other),
                    "{cue:?} {other:?}"
                );
            }
        }
        assert_eq!(length(Cue::Win), Duration::from_millis(690));
    }

    #[test]
    fn a_silent_speaker_plays_nothing() {
        let speaker = Speaker::silent();
        assert!(!speaker.available());
        speaker.play(Cue::Win);
    }
}
