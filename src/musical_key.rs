// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! Musical key parsing for DJ tags: classical (`Am`, `C#m`, `Eb`, `F♯`), Camelot (`1A`..`12B`), and Open Key
//! (`1m`..`12d`).

/// One of the twelve chromatic pitch classes (`C` = 0 through `B` = 11).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum PitchClass {
    /// C (0 semitones).
    C = 0,
    /// C♯ / D♭ (1 semitone).
    CSharp = 1,
    /// D (2 semitones).
    D = 2,
    /// D♯ / E♭ (3 semitones).
    DSharp = 3,
    /// E (4 semitones).
    E = 4,
    /// F (5 semitones).
    F = 5,
    /// F♯ / G♭ (6 semitones).
    FSharp = 6,
    /// G (7 semitones).
    G = 7,
    /// G♯ / A♭ (8 semitones).
    GSharp = 8,
    /// A (9 semitones).
    A = 9,
    /// A♯ / B♭ (10 semitones).
    ASharp = 10,
    /// B (11 semitones).
    B = 11,
}

impl PitchClass {
    const ALL: [Self; 12] = [
        Self::C,
        Self::CSharp,
        Self::D,
        Self::DSharp,
        Self::E,
        Self::F,
        Self::FSharp,
        Self::G,
        Self::GSharp,
        Self::A,
        Self::ASharp,
        Self::B,
    ];

    /// Converts a semitone index (`0..12`, where `0` is `C`) to a [`PitchClass`].
    pub const fn from_u8(index: u8) -> Option<Self> {
        if index < 12 {
            Some(Self::ALL[index as usize])
        } else {
            None
        }
    }
}

/// Major or minor mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum MusicalMode {
    /// Major scale / Camelot `B` / Open Key `d`.
    Major,
    /// Minor scale / Camelot `A` / Open Key `m`.
    Minor,
}

/// A parsed musical key consisting of a [`PitchClass`] and [`MusicalMode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MusicalKey {
    /// Tonic pitch class.
    pub pitch: PitchClass,
    /// Major or minor mode.
    pub mode: MusicalMode,
}

impl MusicalKey {
    /// Constructs a musical key from `pitch` and `mode`.
    pub const fn new(pitch: PitchClass, mode: MusicalMode) -> Self {
        Self { pitch, mode }
    }

    /// Returns a `0..24` circle-of-fifths wheel index (Camelot `1A` = 0, `1B` = 1, ..., `12B` = 23).
    pub const fn harmonic_index(self) -> u8 {
        const MAJOR_WHEEL: [u8; 12] = [7, 2, 9, 4, 11, 6, 1, 8, 3, 10, 5, 0];
        const MINOR_WHEEL: [u8; 12] = [4, 11, 6, 1, 8, 3, 10, 5, 0, 7, 2, 9];

        let pitch = self.pitch as usize;

        match self.mode {
            MusicalMode::Minor => MINOR_WHEEL[pitch] * 2,
            MusicalMode::Major => MAJOR_WHEEL[pitch] * 2 + 1,
        }
    }

    /// Reconstructs a [`MusicalKey`] from its `0..24` [`harmonic_index`](Self::harmonic_index).
    pub const fn from_harmonic_index(index: u8) -> Option<Self> {
        const MINOR_PITCHES: [PitchClass; 12] = [
            PitchClass::GSharp,
            PitchClass::DSharp,
            PitchClass::ASharp,
            PitchClass::F,
            PitchClass::C,
            PitchClass::G,
            PitchClass::D,
            PitchClass::A,
            PitchClass::E,
            PitchClass::B,
            PitchClass::FSharp,
            PitchClass::CSharp,
        ];
        const MAJOR_PITCHES: [PitchClass; 12] = [
            PitchClass::B,
            PitchClass::FSharp,
            PitchClass::CSharp,
            PitchClass::GSharp,
            PitchClass::DSharp,
            PitchClass::ASharp,
            PitchClass::F,
            PitchClass::C,
            PitchClass::G,
            PitchClass::D,
            PitchClass::A,
            PitchClass::E,
        ];

        if index >= 24 {
            return None;
        }

        let wheel = (index / 2) as usize;

        if index.is_multiple_of(2) {
            Some(Self::new(MINOR_PITCHES[wheel], MusicalMode::Minor))
        } else {
            Some(Self::new(MAJOR_PITCHES[wheel], MusicalMode::Major))
        }
    }
}

/// Parses classical (`Am`, `C#m`, `Bb`, `F♯`), Camelot (`8A`, `8B`), or Open Key (`1m`, `1d`) text.
/// Returns `None` for any other text, including ID3's off-key `"o"`.
pub fn parse_musical_key(text: &str) -> Option<MusicalKey> {
    let text = text.trim();

    wheel_key(text).or_else(|| classical_key(text))
}

fn classical_key(name: &str) -> Option<MusicalKey> {
    let mut characters = name.chars();
    let natural = match characters.next()?.to_ascii_uppercase() {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };

    let rest = characters.as_str();
    let (shift, rest) = match rest.chars().next() {
        Some(accidental @ ('#' | '\u{266f}')) => (1, &rest[accidental.len_utf8()..]),
        Some(accidental @ ('b' | '\u{266d}')) => (11, &rest[accidental.len_utf8()..]),
        _ => (0, rest),
    };

    let mode = match rest {
        "" | "maj" | "major" => MusicalMode::Major,
        "m" | "min" | "minor" => MusicalMode::Minor,
        _ => return None,
    };

    let pitch = PitchClass::ALL[((natural + shift) % 12) as usize];

    Some(MusicalKey::new(pitch, mode))
}

fn wheel_key(name: &str) -> Option<MusicalKey> {
    let (number, letter) = name.split_at_checked(name.len().checked_sub(1)?)?;

    if !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }

    let number: u8 = number
        .parse()
        .ok()
        .filter(|number| (1..=12).contains(number))?;

    // Each step around the wheel is a fifth (+7 semitones). (first_number, tonic_semitone, mode).
    let (first, tonic, mode) = match letter {
        "A" | "a" => (8, 9, MusicalMode::Minor),
        "B" | "b" => (8, 0, MusicalMode::Major),
        "m" => (1, 9, MusicalMode::Minor),
        "d" => (1, 0, MusicalMode::Major),
        _ => return None,
    };

    let fifths = (number + 12 - first) % 12;
    let pitch = PitchClass::ALL[((tonic + 7 * fifths) % 12) as usize];

    Some(MusicalKey::new(pitch, mode))
}
