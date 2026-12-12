// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

mod common;

use std::hash::{DefaultHasher, Hash, Hasher};

use backspin_audio_tags::{
    Container, EmbeddedArtwork, FoundPicture, ImageFormat, MAX_TAG_TEXT_BYTES, MusicalKey,
    MusicalMode, ParsedTags, PitchClass, SliceWindow, TagText, Unpaced, image_format,
    parse_musical_key, read_slice, read_tags,
};
use common::id3::{self, Encoding, V1};
use common::{
    BRIGHT_COVER_BYTES, BudgetError, CountingPacer, DEEP_COVER_BYTES, LEAD_COVER_BYTES, aiff,
    bright_flac, deep_mp3, flac, jpeg, lead_m4a, loop_wav, mp4, mpeg, offset_of, pad_aiff, png,
    poll_now, read_with_budget, wav,
};

fn tagged_mp3(audio: Vec<u8>) -> Vec<u8> {
    let tag = id3::tag(
        3,
        0,
        &[
            id3::text_frame(3, b"TIT2", Encoding::Latin1, "T"),
            id3::text_frame(3, b"TPE1", Encoding::Latin1, "A"),
        ],
        0,
    );
    [tag, audio].concat()
}

fn mp3_with(tag: Vec<u8>) -> Vec<u8> {
    [tag, mpeg::frames(4, mpeg::KBPS_128)].concat()
}

// --- Container & utility public API ---

#[test]
fn should_recognise_extensions_and_image_magic() {
    assert_eq!(Container::from_extension("MP3"), Some(Container::Mp3));
    assert_eq!(Container::from_extension("flac"), Some(Container::Flac));
    assert_eq!(Container::from_extension("wav"), Some(Container::Wav));
    assert_eq!(Container::from_extension("aif"), Some(Container::Aiff));
    assert_eq!(Container::from_extension("AIFF"), Some(Container::Aiff));
    assert_eq!(Container::from_extension("m4a"), Some(Container::Mp4));
    assert_eq!(Container::from_extension("mp4"), Some(Container::Mp4));
    assert_eq!(Container::from_extension("ogg"), None);

    assert_eq!(
        image_format(&[0xff, 0xd8, 0xff, 0xe0]),
        Some(ImageFormat::Jpeg)
    );
    assert_eq!(
        image_format(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        Some(ImageFormat::Png)
    );
    assert_eq!(image_format(b"GIF89a"), None);
}

// --- Musical key parsing ---

#[test]
fn should_parse_all_camelot_and_open_key_wheel_names() {
    const CAMELOT_MINOR: [PitchClass; 12] = [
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
    const CAMELOT_MAJOR: [PitchClass; 12] = [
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
    const OPEN_KEY_MINOR: [PitchClass; 12] = [
        PitchClass::A,
        PitchClass::E,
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
    ];
    const OPEN_KEY_MAJOR: [PitchClass; 12] = [
        PitchClass::C,
        PitchClass::G,
        PitchClass::D,
        PitchClass::A,
        PitchClass::E,
        PitchClass::B,
        PitchClass::FSharp,
        PitchClass::CSharp,
        PitchClass::GSharp,
        PitchClass::DSharp,
        PitchClass::ASharp,
        PitchClass::F,
    ];

    for (letter, mode, pitches) in [
        ("A", MusicalMode::Minor, CAMELOT_MINOR),
        ("B", MusicalMode::Major, CAMELOT_MAJOR),
        ("a", MusicalMode::Minor, CAMELOT_MINOR),
        ("b", MusicalMode::Major, CAMELOT_MAJOR),
        ("m", MusicalMode::Minor, OPEN_KEY_MINOR),
        ("d", MusicalMode::Major, OPEN_KEY_MAJOR),
    ] {
        for (number, pitch) in (1..=12).zip(pitches) {
            let name = format!("{number}{letter}");
            assert_eq!(
                parse_musical_key(&name),
                Some(MusicalKey::new(pitch, mode)),
                "{name}"
            );
        }
    }

    assert_eq!(parse_musical_key("1d"), parse_musical_key("8B"));

    for index in 0..24_u8 {
        let key = MusicalKey::from_harmonic_index(index).expect("valid 0..24 harmonic index");
        assert_eq!(key.harmonic_index(), index);
        let camelot = format!(
            "{}{}",
            index / 2 + 1,
            if index % 2 == 0 { 'A' } else { 'B' }
        );
        assert_eq!(parse_musical_key(&camelot), Some(key), "{camelot}");
    }
    assert_eq!(MusicalKey::from_harmonic_index(24), None);
}

#[test]
fn should_parse_classical_key_names_and_reject_invalid_text() {
    for (name, expected) in [
        ("Am", Some((PitchClass::A, MusicalMode::Minor))),
        ("C#m", Some((PitchClass::CSharp, MusicalMode::Minor))),
        ("Eb", Some((PitchClass::DSharp, MusicalMode::Major))),
        ("Bb", Some((PitchClass::ASharp, MusicalMode::Major))),
        ("bbm", Some((PitchClass::ASharp, MusicalMode::Minor))),
        ("Ebm", Some((PitchClass::DSharp, MusicalMode::Minor))),
        ("F\u{266f}", Some((PitchClass::FSharp, MusicalMode::Major))),
        (
            "G\u{266d}min",
            Some((PitchClass::FSharp, MusicalMode::Minor)),
        ),
        ("D major", None),
        (" Dmaj ", Some((PitchClass::D, MusicalMode::Major))),
        ("o", None),
        ("13A", None),
        ("0d", None),
        ("8C", None),
        ("H-moll", None),
        ("", None),
    ] {
        assert_eq!(
            parse_musical_key(name),
            expected.map(|(pitch, mode)| MusicalKey::new(pitch, mode)),
            "{name:?}"
        );
    }
}

// --- ID3 & MP3 ---

#[test]
fn should_read_all_id3v2_3_fields_and_front_cover() {
    let bytes = deep_mp3();
    let cover = offset_of(&bytes, &jpeg(DEEP_COVER_BYTES));

    let tags = read_slice(&bytes, Container::Mp3);

    assert_eq!(
        (
            tags.title.as_str(),
            tags.artist.as_str(),
            tags.album.as_str(),
            tags.genre.as_str(),
            tags.comment.as_str(),
        ),
        ("Deep Groove", "Ana", "Night", "House", "Warm-up")
    );
    assert_eq!(
        (tags.bpm_hundredths, tags.key, tags.year, tags.track_number),
        (Some(12_400), parse_musical_key("Am"), Some(2019), Some(3))
    );
    assert_eq!(
        tags.picture,
        Some(FoundPicture {
            artwork: EmbeddedArtwork {
                offset: cover,
                len: DEEP_COVER_BYTES as u32,
                format: ImageFormat::Jpeg,
            },
            front_cover: true,
        })
    );
}

#[test]
fn should_undo_tag_wide_unsynchronisation_and_mend_split_utf16_bom() {
    let frames = [
        id3::text_frame(3, b"TIT2", Encoding::Utf16, "Ÿÿ Café"),
        id3::text_frame(3, b"TPE1", Encoding::Latin1, "Artist"),
    ]
    .concat();
    let unsync = id3::unsynchronise(&frames);
    let tag = [
        vec![b'I', b'D', b'3', 3, 0, 0x80, 0, 0, 0, unsync.len() as u8],
        unsync,
    ]
    .concat();

    let tags = read_slice(&mp3_with(tag), Container::Mp3);

    assert_eq!(
        (tags.title.as_str(), tags.artist.as_str()),
        ("Ÿÿ Café", "Artist")
    );
}

#[test]
fn should_undo_v2_4_frame_unsynchronisation_and_skip_compressed_frames() {
    let body = [vec![1], Encoding::Utf16.encode("ÿes")].concat();
    let unsync = id3::unsynchronise(&body);
    let tag = id3::tag(
        4,
        0,
        &[
            id3::frame(4, b"TIT2", 0x08, b"\x00compressed"),
            id3::frame(4, b"TIT2", 0x02, &unsync),
            id3::text_frame(4, b"TPE1", Encoding::Utf8, "Artist"),
        ],
        0,
    );

    let tags = read_slice(&mp3_with(tag), Container::Mp3);

    assert_eq!(tags.title.as_str(), "ÿes");
}

#[test]
fn should_skip_extended_headers_by_version_rules() {
    for version in [3_u8, 4] {
        let extended: Vec<u8> = match version {
            3 => vec![0, 0, 0, 6, 0, 0, 0, 0, 0, 0],
            _ => vec![0, 0, 0, 6, 1, 0],
        };
        let frames = id3::text_frame(version, b"TIT2", Encoding::Latin1, "Extended");
        let body = [extended, frames].concat();
        let tag = [
            vec![
                b'I',
                b'D',
                b'3',
                version,
                0,
                0x40,
                0,
                0,
                0,
                body.len() as u8,
            ],
            body,
        ]
        .concat();

        let tags = read_slice(&mp3_with(tag), Container::Mp3);

        assert_eq!(tags.title.as_str(), "Extended", "v2.{version}");
    }
}

#[test]
fn should_read_itunes_plain_v2_4_frame_size_and_truncate_long_text_cleanly() {
    let text = "x".repeat(299);
    let mut title = b"TIT2".to_vec();
    title.extend_from_slice(&300_u32.to_be_bytes());
    title.extend_from_slice(&[0, 0, 0]);
    title.extend_from_slice(text.as_bytes());

    let tag = id3::tag(
        4,
        0,
        &[
            title,
            id3::text_frame(4, b"TPE1", Encoding::Latin1, "After"),
        ],
        0,
    );

    let tags = read_slice(&mp3_with(tag), Container::Mp3);

    assert_eq!(tags.title.as_str(), &text[..MAX_TAG_TEXT_BYTES]);
    assert_eq!(tags.artist.as_str(), "After");
}

#[test]
fn should_truncate_multibyte_utf8_at_char_boundary() {
    let long: String = core::iter::repeat_n('é', MAX_TAG_TEXT_BYTES).collect();
    let tag = id3::tag(
        4,
        0,
        &[id3::text_frame(4, b"TIT2", Encoding::Utf8, &long)],
        0,
    );

    let tags = read_slice(&mp3_with(tag), Container::Mp3);

    assert_eq!(tags.title.as_str().len(), MAX_TAG_TEXT_BYTES);
    assert!(tags.title.as_str().chars().all(|ch| ch == 'é'));
}

#[test]
fn should_read_frame_crossing_window_boundary() {
    let tag = id3::tag(
        3,
        0,
        &[
            id3::frame(3, b"PRIV", 0, &vec![0x41; 4_060]),
            id3::comment_frame(3, Encoding::Utf16, "", "Across"),
            id3::text_frame(3, b"TIT2", Encoding::Utf16, "Across the edge"),
        ],
        0,
    );

    let (tags, result) = read_with_budget(Container::Mp3, mp3_with(tag), u16::MAX);

    assert_eq!(result, Ok(()));
    assert_eq!(
        (tags.title.as_str(), tags.comment.as_str()),
        ("Across the edge", "Across")
    );
}

#[test]
fn should_resolve_id3_genre_numbers_and_refinements() {
    for (genre, expected) in [
        ("(17)", "Rock"),
        ("17", "Rock"),
        ("(17)Indie Rock", "Indie Rock"),
        ("Electro", "Electro"),
        ("(999)", "(999)"),
    ] {
        let tag = id3::tag(
            3,
            0,
            &[id3::text_frame(3, b"TCON", Encoding::Latin1, genre)],
            0,
        );

        let tags = read_slice(&mp3_with(tag), Container::Mp3);

        assert_eq!(tags.genre.as_str(), expected, "{genre:?}");
    }
}

#[test]
fn should_parse_bpm_year_and_track_formats() {
    for (bpm, expected) in [
        ("128", Some(12_800)),
        ("128.5", Some(12_850)),
        ("126,25", Some(12_625)),
        ("99.999", Some(9_999)),
        ("0", None),
        ("1000", None),
        ("fast", None),
        ("12.x", None),
    ] {
        let tag = id3::tag(
            3,
            0,
            &[id3::text_frame(3, b"TBPM", Encoding::Latin1, bpm)],
            0,
        );
        let tags = read_slice(&mp3_with(tag), Container::Mp3);
        assert_eq!(tags.bpm_hundredths, expected, "{bpm:?}");
    }

    for (year, expected) in [
        ("2019", Some(2019)),
        ("2019-05-01T12:00", Some(2019)),
        ("19", None),
        ("0000", None),
        ("May 2019", None),
    ] {
        let tag = id3::tag(
            4,
            0,
            &[id3::text_frame(4, b"TDRC", Encoding::Utf8, year)],
            0,
        );
        let tags = read_slice(&mp3_with(tag), Container::Mp3);
        assert_eq!(tags.year, expected, "{year:?}");
    }

    for (track, expected) in [
        ("3", Some(3)),
        ("3/12", Some(3)),
        (" 07 / 9", Some(7)),
        ("0", None),
        ("A1", None),
    ] {
        let tag = id3::tag(
            3,
            0,
            &[id3::text_frame(3, b"TRCK", Encoding::Latin1, track)],
            0,
        );
        let tags = read_slice(&mp3_with(tag), Container::Mp3);
        assert_eq!(tags.track_number, expected, "{track:?}");
    }
}

#[test]
fn should_read_v2_2_frames_and_three_letter_picture() {
    let image = jpeg(300);
    let tag = id3::tag(
        2,
        0,
        &[
            id3::text_frame(2, b"TT2", Encoding::Latin1, "Old"),
            id3::text_frame(2, b"TP1", Encoding::Latin1, "Tag"),
            id3::picture_frame(2, 0, Encoding::Utf16, "desc", &image),
        ],
        0,
    );
    let bytes = mp3_with(tag);
    let cover = offset_of(&bytes, &image);

    let tags = read_slice(&bytes, Container::Mp3);

    assert_eq!((tags.title.as_str(), tags.artist.as_str()), ("Old", "Tag"));
    assert_eq!(
        tags.picture.map(|picture| picture.artwork),
        Some(EmbeddedArtwork {
            offset: cover,
            len: 300,
            format: ImageFormat::Jpeg,
        })
    );
}

#[test]
fn should_prefer_front_cover_and_skip_linked_picture() {
    let back = jpeg(200);
    let mut front = jpeg(250);
    front[10] = 0x11;

    let mut link = vec![0];
    link.extend_from_slice(b"-->\0\x03\0http://cover");

    let tag = id3::tag(
        3,
        0,
        &[
            id3::text_frame(3, b"TIT2", Encoding::Latin1, "T"),
            id3::frame(3, b"APIC", 0, &link),
            id3::picture_frame(3, 4, Encoding::Latin1, "back", &back),
            id3::picture_frame(3, 3, Encoding::Utf16, "front", &front),
        ],
        0,
    );
    let bytes = mp3_with(tag);
    let cover = offset_of(&bytes, &front);

    let tags = read_slice(&bytes, Container::Mp3);

    assert_eq!(
        tags.picture,
        Some(FoundPicture {
            artwork: EmbeddedArtwork {
                offset: cover,
                len: 250,
                format: ImageFormat::Jpeg,
            },
            front_cover: true,
        })
    );
}

#[test]
fn should_fall_back_to_id3v1_1_trailer_when_front_tag_missing() {
    let trailer = id3::v1(&V1 {
        title: "Trailer Title",
        artist: "Trailer Artist",
        album: "Old Album",
        year: "1999",
        comment: "short",
        track: Some(5),
        genre: 35,
    });
    let bytes = [mpeg::frames(4, mpeg::KBPS_128), trailer].concat();

    let tags = read_slice(&bytes, Container::Mp3);

    assert_eq!(
        (
            tags.title.as_str(),
            tags.artist.as_str(),
            tags.album.as_str(),
            tags.comment.as_str(),
            tags.genre.as_str(),
            tags.year,
            tags.track_number,
        ),
        (
            "Trailer Title",
            "Trailer Artist",
            "Old Album",
            "short",
            "House",
            Some(1999),
            Some(5),
        )
    );
}

#[test]
fn should_read_frame_size_through_tag_wide_unsynchronisation_containing_ff() {
    let frames = [
        id3::frame(3, b"PRIV", 0, &vec![0x41; 0xffe0]),
        id3::text_frame(3, b"TIT2", Encoding::Latin1, "After"),
        id3::text_frame(3, b"TPE1", Encoding::Latin1, "Artist"),
    ]
    .concat();
    let unsync = id3::unsynchronise(&frames);
    assert_eq!(&unsync[4..9], &[0, 0, 0xff, 0, 0xe0]);

    let tag = id3::tag(3, 0x80, &[unsync], 0);
    let tags = read_slice(&mp3_with(tag), Container::Mp3);

    assert_eq!(
        (tags.title.as_str(), tags.artist.as_str()),
        ("After", "Artist")
    );
}

#[test]
fn should_time_cbr_xing_and_reject_impossible_or_mixed_vbr_mp3_streams() {
    // CBR: 20 frames of 417 bytes at 128 kbit/s.
    let cbr = read_slice(
        &tagged_mp3(mpeg::frames(20, mpeg::KBPS_128)),
        Container::Mp3,
    );
    assert_eq!(
        (cbr.duration_us, cbr.bitrate_kbps),
        (Some(521_250), Some(128))
    );

    // Xing: 1,000 frames of 1,152 samples at 44.1 kHz.
    let xing_audio = [
        mpeg::xing_frame(mpeg::KBPS_128, 1_000),
        mpeg::frames(999, mpeg::KBPS_128),
    ]
    .concat();
    let xing = read_slice(&tagged_mp3(xing_audio), Container::Mp3);
    assert_eq!(xing.duration_us, Some(26_122_448));

    // Bogus Xing count (1,000 frames in 6-frame file) falls back to CBR.
    let bogus_xing = [
        mpeg::xing_frame(mpeg::KBPS_128, 1_000),
        mpeg::frames(5, mpeg::KBPS_128),
    ]
    .concat();
    let fallback = read_slice(&tagged_mp3(bogus_xing), Container::Mp3);
    assert_eq!(
        (fallback.duration_us, fallback.bitrate_kbps),
        (Some(156_375), Some(128))
    );

    // Truncated third frame -> unknown.
    let mut short = mpeg::frames(3, mpeg::KBPS_128);
    short.truncate(417 * 2 + 200);
    let short_tags = read_slice(&tagged_mp3(short), Container::Mp3);
    assert_eq!(
        (short_tags.duration_us, short_tags.bitrate_kbps),
        (None, None)
    );

    // Mixed bitrates with no VBR header -> unknown.
    let mixed = [
        mpeg::frame(mpeg::KBPS_128),
        mpeg::frame(mpeg::KBPS_192),
        mpeg::frame(mpeg::KBPS_128),
        mpeg::frame(mpeg::KBPS_192),
    ]
    .concat();
    let mixed_tags = read_slice(&tagged_mp3(mixed), Container::Mp3);
    assert_eq!(
        (mixed_tags.duration_us, mixed_tags.bitrate_kbps),
        (None, None)
    );

    // False sync skipped to find real run.
    let mut junk = vec![0x11_u8; 300];
    junk[50..54].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
    let synced = read_slice(
        &tagged_mp3([junk, mpeg::frames(10, mpeg::KBPS_128)].concat()),
        Container::Mp3,
    );
    assert_eq!(synced.duration_us, Some(260_625));
}

#[test]
fn should_stop_with_partial_tags_when_window_fill_budget_expires() {
    let bytes = tagged_mp3(vec![0x11; 64 * 1024]);

    let (tags, result) = read_with_budget(Container::Mp3, bytes, 3);

    assert_eq!(result, Err(BudgetError::BudgetSpent));
    assert_eq!((tags.title.as_str(), tags.duration_us), ("T", None));
}

// --- FLAC ---

#[test]
fn should_read_flac_vorbis_comments_streaminfo_and_cover() {
    let bytes = bright_flac();
    let cover = offset_of(&bytes, &png(BRIGHT_COVER_BYTES));

    let tags = read_slice(&bytes, Container::Flac);

    assert_eq!(
        (
            tags.title.as_str(),
            tags.artist.as_str(),
            tags.album.as_str(),
            tags.genre.as_str(),
        ),
        ("Bright Lights", "Ben", "Night", "House")
    );
    assert_eq!(
        (tags.bpm_hundredths, tags.key, tags.year, tags.track_number),
        (Some(12_650), parse_musical_key("C"), Some(2020), Some(4))
    );
    assert_eq!(
        (tags.duration_us, tags.bitrate_kbps),
        (Some(10_000_000), Some(44))
    );
    assert_eq!(
        tags.picture.map(|picture| picture.artwork),
        Some(EmbeddedArtwork {
            offset: cover,
            len: BRIGHT_COVER_BYTES as u32,
            format: ImageFormat::Png,
        })
    );
}

#[test]
fn should_read_flac_after_leading_id3v2_4_with_footer_and_handle_corrupt_or_zero_streaminfo() {
    let leading = id3::tag(
        4,
        0x10,
        &[id3::text_frame(4, b"TIT2", Encoding::Utf8, "From ID3")],
        4,
    );
    let with_id3 = flac::stream(
        &leading,
        &[
            (0, flac::streaminfo(48_000, 96_000)),
            (4, flac::comments("v", &["ARTIST=Vorbis"])),
        ],
        100,
    );
    let tags = read_slice(&with_id3, Container::Flac);
    assert_eq!(
        (tags.title.as_str(), tags.artist.as_str(), tags.duration_us),
        ("From ID3", "Vorbis", Some(2_000_000))
    );

    for (rate, samples) in [(44_100, 0), (0, 44_100)] {
        let bytes = flac::stream(&[], &[(0, flac::streaminfo(rate, samples))], 10);
        let tags = read_slice(&bytes, Container::Flac);
        assert_eq!((tags.duration_us, tags.bitrate_kbps), (None, None));
    }

    let mut broken = flac::stream(
        &[],
        &[
            (4, flac::comments("v", &["TITLE=Kept"])),
            (0, flac::streaminfo(44_100, 44_100)),
        ],
        0,
    );
    let last_header = broken.len() - 34 - 4;
    broken[last_header + 1] = 0xff;
    let kept = read_slice(&broken, Container::Flac);
    assert_eq!((kept.title.as_str(), kept.duration_us), ("Kept", None));
}

// --- WAV ---

#[test]
fn should_read_wav_info_id3_and_pcm_duration_and_reject_streamed_or_compressed() {
    let tags = read_slice(&loop_wav(), Container::Wav);
    assert_eq!(
        (
            tags.title.as_str(),
            tags.artist.as_str(),
            tags.genre.as_str(),
            tags.duration_us,
            tags.bitrate_kbps,
        ),
        ("Loop Track", "Cleo", "Techno", Some(1_000_000), Some(1_411))
    );

    let odd_latin1 = wav::file(&[
        wav::chunk(b"junk", b"odd"),
        wav::list(b"adtl", &[(b"labl", b"\x01\0\0\0Not a title\0")]),
        wav::list(b"INFO", &[(b"INAM", b"Caf\xe9"), (b"ITRK", b"2")]),
        wav::format(1, 8_000, 8),
        wav::chunk(b"data", &[0; 4_000]),
    ]);
    let odd_tags = read_slice(&odd_latin1, Container::Wav);
    assert_eq!(
        (
            odd_tags.title.as_str(),
            odd_tags.track_number,
            odd_tags.duration_us
        ),
        ("Café", Some(2), Some(500_000))
    );

    let with_id3 = wav::file(&[
        wav::format(2, 44_100, 16),
        wav::chunk(
            b"id3 ",
            &id3::tag(
                3,
                0,
                &[id3::text_frame(3, b"TPE1", Encoding::Latin1, "From ID3")],
                0,
            ),
        ),
        wav::chunk(b"data", &[0; 4]),
    ]);
    assert_eq!(
        read_slice(&with_id3, Container::Wav).artist.as_str(),
        "From ID3"
    );

    let mut streamed = wav::file(&[wav::format(2, 44_100, 16), wav::chunk(b"data", &[0; 400])]);
    let data_size = streamed.len() - 400 - 4;
    streamed[data_size..data_size + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(read_slice(&streamed, Container::Wav).duration_us, None);

    let mut compressed_fmt = wav::format(2, 44_100, 16);
    compressed_fmt[8] = 0x55;
    let compressed = wav::file(&[compressed_fmt, wav::chunk(b"data", &[0; 400])]);
    assert_eq!(read_slice(&compressed, Container::Wav).duration_us, None);
}

// --- AIFF / AIFC ---

#[test]
fn should_read_aiff_and_aifc_tags_id3_and_reconcile_ssnd_length() {
    let tags = read_slice(&pad_aiff(), Container::Aiff);
    assert_eq!(
        (
            tags.title.as_str(),
            tags.artist.as_str(),
            tags.album.as_str(),
            tags.duration_us,
            tags.bitrate_kbps,
        ),
        ("Pad", "Dee", "Ambient Works", Some(500_000), Some(1_411))
    );

    let short_aifc = aiff::file(
        b"AIFC",
        &[
            aiff::chunk(b"FVER", &[0xa2, 0x80, 0x51, 0x40]),
            aiff::common(1, 8_000, 16, 8_000, Some(b"sowt")),
            aiff::chunk(b"NAME", b"Caf\x8e"),
            aiff::sound(4_000),
        ],
    );
    let aifc_tags = read_slice(&short_aifc, Container::Aiff);
    assert_eq!(
        (aifc_tags.title.as_str(), aifc_tags.duration_us),
        ("Café", Some(250_000))
    );
}

#[test]
fn should_decode_aiff_80_bit_extended_sample_rates_and_reject_invalid_values() {
    for rate in [8_000, 11_025, 44_100, 48_000, 96_000, 192_000] {
        let bytes = aiff::file(b"AIFF", &[aiff::common(1, rate, 16, rate, None)]);
        let tags = read_slice(&bytes, Container::Aiff);
        assert_eq!(tags.duration_us, Some(1_000_000), "{rate}");
    }

    let mut negative = aiff::extended(44_100);
    negative[0] |= 0x80;
    let infinite = [0x7f, 0xff, 0x80, 0, 0, 0, 0, 0, 0, 0];
    let huge = [0x40, 0x3f, 0x80, 0, 0, 0, 0, 0, 0, 0];
    let tiny = [0x3f, 0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0];

    for bad_rate in [negative, infinite, huge, tiny, [0; 10]] {
        let mut comm = aiff::common(1, 44_100, 16, 44_100, None);
        // COMM chunk: 8-byte chunk header + 2 channels + 4 frames + 2 bits = offset 16.
        comm[16..26].copy_from_slice(&bad_rate);
        let bytes = aiff::file(b"AIFF", &[comm]);
        let tags = read_slice(&bytes, Container::Aiff);
        assert_eq!(
            (tags.duration_us, tags.bitrate_kbps),
            (None, None),
            "{bad_rate:?}"
        );
    }
}

// --- MP4 / M4A ---

#[test]
fn should_read_mp4_items_cover_and_sound_track_duration_after_mdat() {
    let bytes = lead_m4a();
    let cover = offset_of(&bytes, &jpeg(LEAD_COVER_BYTES));

    let tags = read_slice(&bytes, Container::Mp4);

    assert_eq!(
        (
            tags.title.as_str(),
            tags.artist.as_str(),
            tags.album.as_str(),
            tags.genre.as_str(),
        ),
        ("Lead", "Eve", "Synths", "Techno")
    );
    assert_eq!(
        (
            tags.bpm_hundredths,
            tags.track_number,
            tags.duration_us,
            tags.bitrate_kbps
        ),
        (Some(13_000), Some(7), Some(5_000_000), None)
    );
    assert_eq!(
        tags.picture.map(|picture| picture.artwork),
        Some(EmbeddedArtwork {
            offset: cover,
            len: LEAD_COVER_BYTES as u32,
            format: ImageFormat::Jpeg,
        })
    );
}

#[test]
fn should_handle_64_bit_atoms_quicktime_meta_freeform_keys_and_malformed_sizes() {
    // 64-bit covr + data atom.
    let image = jpeg(500);
    let covr = mp4::large_atom(
        b"covr",
        &mp4::large_atom(b"data", &mp4::data_body(0, &image)),
    );
    let with_large_covr = [
        mp4::file_type(),
        mp4::container(b"moov", &[mp4::container(b"udta", &[mp4::meta(&[covr])])]),
    ]
    .concat();
    let cover = offset_of(&with_large_covr, &image);
    assert_eq!(
        read_slice(&with_large_covr, Container::Mp4)
            .picture
            .map(|picture| picture.artwork),
        Some(EmbeddedArtwork {
            offset: cover,
            len: 500,
            format: ImageFormat::Jpeg,
        })
    );

    // QuickTime meta directly under moov + v1 mvhd + freeform initialkey.
    let qt_meta = mp4::container(
        b"meta",
        &[
            mp4::handler(b"mdir"),
            mp4::container(
                b"ilst",
                &[
                    mp4::text_item(b"\xa9nam", "Quick"),
                    mp4::freeform_item("initialkey", "11B"),
                ],
            ),
        ],
    );
    let qt_bytes = [
        mp4::file_type(),
        mp4::container(
            b"moov",
            &[mp4::media_header(b"mvhd", 1, 600, 1_200), qt_meta],
        ),
    ]
    .concat();
    let qt_tags = read_slice(&qt_bytes, Container::Mp4);
    assert_eq!(
        (qt_tags.title.as_str(), qt_tags.key, qt_tags.duration_us),
        ("Quick", parse_musical_key("A"), Some(2_000_000))
    );

    // Malformed child atom stops parent walk, keeping prior items.
    let mut broken = mp4::atom(b"free", &[0; 8]);
    broken[..4].copy_from_slice(&4_u32.to_be_bytes());
    let partial = [
        mp4::file_type(),
        mp4::container(
            b"moov",
            &[
                mp4::container(b"udta", &[mp4::meta(&[mp4::text_item(b"\xa9nam", "Kept")])]),
                broken,
                mp4::container(b"udta", &[mp4::meta(&[mp4::text_item(b"\xa9ART", "Lost")])]),
            ],
        ),
    ]
    .concat();
    let partial_tags = read_slice(&partial, Container::Mp4);
    assert_eq!(
        (partial_tags.title.as_str(), partial_tags.artist.as_str()),
        ("Kept", "")
    );

    // All-ones mvhd duration -> unknown.
    let unknown_len = [
        mp4::file_type(),
        mp4::container(
            b"moov",
            &[mp4::media_header(b"mvhd", 0, 1_000, u64::from(u32::MAX))],
        ),
    ]
    .concat();
    assert_eq!(read_slice(&unknown_len, Container::Mp4).duration_us, None);

    // Overflowing / wrapping 64-bit atom sizes stop cleanly.
    for large in [u64::MAX, u64::MAX - 7, u64::MAX - 23, 8] {
        let mut free = mp4::large_atom(b"free", &[0; 8]);
        free[8..16].copy_from_slice(&large.to_be_bytes());
        let bytes = [
            mp4::file_type(),
            free,
            mp4::container(
                b"moov",
                &[mp4::container(
                    b"udta",
                    &[mp4::meta(&[mp4::text_item(b"\xa9nam", "Unreached")])],
                )],
            ),
        ]
        .concat();
        assert_eq!(
            read_slice(&bytes, Container::Mp4).title.as_str(),
            "",
            "{large:#x}"
        );
    }

    // Short meta atom skipped cleanly.
    let short_meta = [
        mp4::file_type(),
        mp4::container(
            b"moov",
            &[
                mp4::atom(b"meta", &[0, 0]),
                mp4::container(
                    b"udta",
                    &[mp4::meta(&[mp4::text_item(b"\xa9nam", "Reached")])],
                ),
            ],
        ),
    ]
    .concat();
    assert_eq!(
        read_slice(&short_meta, Container::Mp4).title.as_str(),
        "Reached"
    );
}

// --- Phase 5 regressions ---

fn hash_of<Value: Hash>(value: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);

    hasher.finish()
}

#[test]
fn should_compare_hash_and_debug_tag_text_by_trimmed_contents_ignoring_stale_tail_bytes() {
    let mut tags = read_slice(&deep_mp3(), Container::Mp3);
    assert!(!tags.title.is_empty());

    tags.title.clear();

    assert_eq!(tags.title, TagText::new());
    assert_eq!(hash_of(&tags.title), hash_of(&TagText::new()));
    assert_eq!(format!("{:?}", tags.title), "\"\"");

    let first_order = flac::stream(
        &[],
        &[
            (0, flac::streaminfo(44_100, 44_100)),
            (
                4,
                flac::comments("v", &["TITLE=Much Longer Track Title", "ARTIST=Short"]),
            ),
        ],
        64,
    );
    let second_order = flac::stream(
        &[],
        &[
            (0, flac::streaminfo(44_100, 44_100)),
            (
                4,
                flac::comments("v", &["ARTIST=  Short  ", "TITLE=Much Longer Track Title"]),
            ),
        ],
        64,
    );

    let tags_a = read_slice(&first_order, Container::Flac);
    let tags_b = read_slice(&second_order, Container::Flac);

    assert_eq!(tags_a, tags_b);
    assert_eq!(hash_of(&tags_a.artist), hash_of(&tags_b.artist));
    assert_eq!(format!("{:?}", tags_a.artist), "\"Short\"");

    let window = SliceWindow::new(b"abc");
    let copied = window;
    let cloned = copied;

    assert!(format!("{cloned:?}").contains("SliceWindow"));
}

#[test]
fn should_probe_xing_info_crc_offsets_vbri_mpeg2_25_and_skip_vbr_on_layer_1_and_2() {
    fn with_xing(mut frame: Vec<u8>, offset: usize, marker: &[u8; 4], frames: u32) -> Vec<u8> {
        frame[offset..offset + 4].copy_from_slice(marker);
        frame[offset + 4..offset + 8].copy_from_slice(&1_u32.to_be_bytes());
        frame[offset + 8..offset + 12].copy_from_slice(&frames.to_be_bytes());

        frame
    }

    // CRC-protected MPEG-1 Layer III stereo: Xing shifted by 2 bytes to 0x26.
    let crc_stereo = [0xff, 0xfa, 0x90, 0x00];
    let crc_shifted = [
        with_xing(
            mpeg::frame_with_header(crc_stereo, 417),
            0x26,
            b"Xing",
            1_000,
        ),
        (0..999)
            .flat_map(|_| mpeg::frame_with_header(crc_stereo, 417))
            .collect(),
    ]
    .concat();
    let shifted_tags = read_slice(&tagged_mp3(crc_shifted), Container::Mp3);

    assert_eq!(shifted_tags.duration_us, Some(26_122_448));

    // CRC-protected MPEG-1 Layer III stereo: unshifted LAME Info fallback at 0x24.
    let crc_unshifted = [
        with_xing(mpeg::frame_with_header(crc_stereo, 417), 0x24, b"Info", 500),
        (0..499)
            .flat_map(|_| mpeg::frame_with_header(crc_stereo, 417))
            .collect(),
    ]
    .concat();
    let unshifted_tags = read_slice(&tagged_mp3(crc_unshifted), Container::Mp3);

    assert_eq!(unshifted_tags.duration_us, Some(13_061_224));

    // CRC-protected MPEG-1 Layer III mono: Xing shifted to 0x17 (0x15 + 2).
    let crc_mono = [0xff, 0xfa, 0x90, 0xc0];
    let crc_mono_audio = [
        with_xing(mpeg::frame_with_header(crc_mono, 417), 0x17, b"Xing", 400),
        (0..399)
            .flat_map(|_| mpeg::frame_with_header(crc_mono, 417))
            .collect(),
    ]
    .concat();
    let crc_mono_tags = read_slice(&tagged_mp3(crc_mono_audio), Container::Mp3);

    assert_eq!(crc_mono_tags.duration_us, Some(10_448_979));

    // Unprotected MPEG-1 stereo must NOT read bogus Xing markers at 0x15 or 0x26.
    let mut decoy = mpeg::frame(mpeg::KBPS_128);
    decoy[0x15..0x19].copy_from_slice(b"Xing");
    decoy[0x19..0x1d].copy_from_slice(&1_u32.to_be_bytes());
    decoy[0x1d..0x21].copy_from_slice(&10_u32.to_be_bytes());
    decoy[0x26..0x2a].copy_from_slice(b"Xing");
    decoy[0x2a..0x2e].copy_from_slice(&1_u32.to_be_bytes());
    decoy[0x2e..0x32].copy_from_slice(&10_u32.to_be_bytes());
    let no_crc_audio = [decoy, mpeg::frames(19, mpeg::KBPS_128)].concat();
    let no_crc_tags = read_slice(&tagged_mp3(no_crc_audio), Container::Mp3);

    assert_eq!(
        (no_crc_tags.duration_us, no_crc_tags.bitrate_kbps),
        (Some(521_250), Some(128))
    );

    // Fraunhofer VBRI always sits at 0x24.
    let mut vbri = mpeg::frame(mpeg::KBPS_128);
    vbri[0x24..0x28].copy_from_slice(b"VBRI");
    vbri[0x32..0x36].copy_from_slice(&500_u32.to_be_bytes());
    let vbri_audio = [vbri, mpeg::frames(499, mpeg::KBPS_128)].concat();
    let vbri_tags = read_slice(&tagged_mp3(vbri_audio), Container::Mp3);

    assert_eq!(vbri_tags.duration_us, Some(13_061_224));

    // MPEG-2 Layer III mono (0x0d), MPEG-2 Layer III stereo (0x15), MPEG-2.5 Layer III mono (0x0d).
    for (header, offset, frame_len, total_frames, expected_us) in [
        ([0xff, 0xf3, 0x80, 0xc0], 0x0d, 208, 200_u32, 5_224_489_u64),
        ([0xff, 0xf3, 0x80, 0x00], 0x15, 208, 200_u32, 5_224_489_u64),
        ([0xff, 0xe3, 0x40, 0xc0], 0x0d, 208, 100_u32, 5_224_489_u64),
    ] {
        let audio = [
            with_xing(
                mpeg::frame_with_header(header, frame_len),
                offset,
                b"Xing",
                total_frames,
            ),
            (1..total_frames)
                .flat_map(|_| mpeg::frame_with_header(header, frame_len))
                .collect(),
        ]
        .concat();
        let tags = read_slice(&tagged_mp3(audio), Container::Mp3);

        assert_eq!(tags.duration_us, Some(expected_us), "{header:02x?}");
    }

    // Layer I (128 kbps, 44.1 kHz, 136 bytes/frame) ignores Xing and times via CBR.
    let layer1 = [0xff, 0xff, 0x40, 0x00];
    let layer1_audio = [
        with_xing(mpeg::frame_with_header(layer1, 136), 0x24, b"Xing", 5),
        (0..9)
            .flat_map(|_| mpeg::frame_with_header(layer1, 136))
            .collect(),
    ]
    .concat();
    let layer1_tags = read_slice(&tagged_mp3(layer1_audio), Container::Mp3);

    assert_eq!(
        (layer1_tags.duration_us, layer1_tags.bitrate_kbps),
        (Some(85_000), Some(128))
    );

    // Layer II (128 kbps, 44.1 kHz, 417 bytes/frame) ignores VBRI and times via CBR.
    let layer2 = [0xff, 0xfd, 0x80, 0x00];
    let mut layer2_first = mpeg::frame_with_header(layer2, 417);
    layer2_first[0x24..0x28].copy_from_slice(b"VBRI");
    layer2_first[0x32..0x36].copy_from_slice(&5_u32.to_be_bytes());
    let layer2_audio = [
        layer2_first,
        (0..9)
            .flat_map(|_| mpeg::frame_with_header(layer2, 417))
            .collect(),
    ]
    .concat();
    let layer2_tags = read_slice(&tagged_mp3(layer2_audio), Container::Mp3);

    assert_eq!(
        (layer2_tags.duration_us, layer2_tags.bitrate_kbps),
        (Some(260_625), Some(128))
    );
}

#[test]
fn should_read_non_overlapping_id3v1_trailer_even_when_id3v2_sets_title_and_artist() {
    let v2 = id3::tag(
        3,
        0,
        &[
            id3::text_frame(3, b"TIT2", Encoding::Latin1, "V2 Title"),
            id3::text_frame(3, b"TPE1", Encoding::Latin1, "V2 Artist"),
        ],
        0,
    );
    let v1 = id3::v1(&V1 {
        title: "V1 Title",
        artist: "V1 Artist",
        album: "V1 Album",
        year: "2001",
        comment: "Trailer note",
        track: Some(9),
        genre: 18,
    });
    let bytes = [v2, mpeg::frames(20, mpeg::KBPS_128), v1].concat();

    let tags = read_slice(&bytes, Container::Mp3);

    assert_eq!(
        (
            tags.title.as_str(),
            tags.artist.as_str(),
            tags.album.as_str(),
            tags.comment.as_str(),
            tags.genre.as_str(),
            tags.year,
            tags.track_number,
        ),
        (
            "V2 Title",
            "V2 Artist",
            "V1 Album",
            "Trailer note",
            "Techno",
            Some(2001),
            Some(9),
        )
    );
    // Exact 20-frame 128 kbps CBR duration excluding the 128-byte ID3v1 trailer.
    assert_eq!(
        (tags.duration_us, tags.bitrate_kbps),
        (Some(521_250), Some(128))
    );

    // An ID3v2 tag whose last 128 bytes contain `TAG` must not be misread as an overlapping ID3v1 trailer.
    let fake_v1_inside_v2 = id3::v1(&V1 {
        title: "Phantom",
        artist: "Phantom",
        album: "Phantom Album",
        year: "1999",
        comment: "",
        track: None,
        genre: 35,
    });
    let overlapping = id3::tag(3, 0, &[id3::frame(3, b"PRIV", 0, &fake_v1_inside_v2)], 0);
    let overlap_tags = read_slice(&overlapping, Container::Mp3);

    assert!(overlap_tags.title.is_empty());
    assert!(overlap_tags.album.is_empty());
}

#[test]
fn should_stop_on_invalid_id3_frame_id_and_pace_large_unsynchronised_frames() {
    // Stop immediately on invalid frame ID instead of scanning byte by byte.
    let invalid_body = [
        id3::text_frame(3, b"TIT2", Encoding::Latin1, "Kept"),
        vec![0xff; 65_536],
        id3::text_frame(3, b"TPE1", Encoding::Latin1, "Unreached"),
    ]
    .concat();
    let invalid_tag = id3::tag(3, 0, &[invalid_body], 0);
    let mut tags = ParsedTags::new();
    let mut window = SliceWindow::new(&invalid_tag);
    let mut pace = CountingPacer::new(100);

    let result = poll_now(read_tags(&mut window, &mut pace, Container::Mp3, &mut tags));

    assert_eq!(result, Ok(()));
    assert_eq!((tags.title.as_str(), tags.artist.as_str()), ("Kept", ""));
    assert!(
        pace.steps <= 5,
        "expected immediate stop on invalid ID, got {} steps",
        pace.steps
    );

    // Large tag-wide unsynchronised APIC with FF 00 straddling exact 1,024-byte chunk boundaries.
    // APIC body prefix before payload is 14 bytes (encoding + "image/jpeg\0" + type + "\0").
    let mut payload = vec![0x42_u8; 32 * 1024];
    payload[1_023 - 14] = 0xff;
    payload[1_024 - 14] = 0xe0;
    // After the single inserted 0x00 above, original body index 2046 sits at raw index 2047.
    payload[2_046 - 14] = 0xff;
    payload[2_047 - 14] = 0x00;

    let frames = [
        id3::picture_frame(3, 3, Encoding::Latin1, "", &payload),
        id3::text_frame(3, b"TIT2", Encoding::Latin1, "After Large Unsync"),
    ]
    .concat();
    let unsync = id3::unsynchronise(&frames);
    // APIC frame header is 10 bytes (no 0xff bytes), so APIC body starts at unsync[10..].
    assert_eq!(&unsync[10 + 1_023..10 + 1_025], &[0xff, 0x00]);
    assert_eq!(&unsync[10 + 2_047..10 + 2_049], &[0xff, 0x00]);

    let unsync_tag = id3::tag(3, 0x80, &[unsync], 0);
    let bytes = mp3_with(unsync_tag);

    let mut slice_tags = ParsedTags::new();
    let mut slice_window = SliceWindow::new(&bytes);
    let mut unsync_pace = CountingPacer::new(10_000);

    let result = poll_now(read_tags(
        &mut slice_window,
        &mut unsync_pace,
        Container::Mp3,
        &mut slice_tags,
    ));

    assert_eq!(result, Ok(()));
    assert_eq!(slice_tags.title.as_str(), "After Large Unsync");
    assert!(
        unsync_pace.steps >= 30,
        "expected cooperative pacing across large unsync frame, got {} steps",
        unsync_pace.steps
    );

    let (budget_tags, budget_result) = read_with_budget(Container::Mp3, bytes, u16::MAX);

    assert_eq!(budget_result, Ok(()));
    assert_eq!(budget_tags, slice_tags);
}

#[test]
fn should_distinguish_truncated_utf8_from_latin1_and_validate_wav_data_and_extensible_fmt() {
    // Truncated multi-byte UTF-8 (> 516 bytes, split mid-'é' at byte 516) stays UTF-8.
    let long_utf8 = format!("a{}", "é".repeat(260));
    assert_eq!(long_utf8.len(), 521);
    let expected_utf8 = format!("a{}", "é".repeat(127));
    let wav_utf8 = wav::file(&[wav::list(b"INFO", &[(b"INAM", long_utf8.as_bytes())])]);

    assert_eq!(
        read_slice(&wav_utf8, Container::Wav).title.as_str(),
        expected_utf8
    );

    // Exact 516-byte Latin-1 ending with 0xC3 (error_len == None) must fall back to Latin-1,
    // whereas a 517-byte UTF-8 field ending with 'é' ([0xC3, 0xA9]) drops the cut trailing char.
    let mut exact_latin1 = vec![0x01_u8; 261];
    exact_latin1.extend(core::iter::repeat_n(b'x', 254));
    exact_latin1.push(0xc3);
    assert_eq!(exact_latin1.len(), 516);

    let mut cut_utf8 = exact_latin1.clone();
    cut_utf8.push(0xa9);
    assert_eq!(cut_utf8.len(), 517);

    let expected_latin1 = format!("{}Ã", "x".repeat(254));
    let expected_cut_utf8 = "x".repeat(254);

    let wav_exact_latin1 = wav::file(&[wav::list(b"INFO", &[(b"INAM", &exact_latin1)])]);
    let wav_cut_utf8 = wav::file(&[wav::list(b"INFO", &[(b"INAM", &cut_utf8)])]);

    assert_eq!(
        read_slice(&wav_exact_latin1, Container::Wav).title.as_str(),
        expected_latin1
    );
    assert_eq!(
        read_slice(&wav_cut_utf8, Container::Wav).title.as_str(),
        expected_cut_utf8
    );

    // > 516-byte field with an early NUL-terminated Latin-1 string ending in 0xC3 stays Latin-1.
    let mut nul_latin1 = b"Caf\xc3\0".to_vec();
    nul_latin1.resize(600, b'z');
    let wav_nul_latin1 = wav::file(&[wav::list(b"INFO", &[(b"INAM", &nul_latin1)])]);

    assert_eq!(
        read_slice(&wav_nul_latin1, Container::Wav).title.as_str(),
        "CafÃ"
    );

    // Zero-length `data` before `LIST/INFO` is skipped without stopping tag scanning.
    let zero_data = wav::file(&[
        wav::format(2, 44_100, 16),
        wav::chunk(b"data", &[]),
        wav::list(b"INFO", &[(b"INAM", b"After Empty Data\0")]),
    ]);
    let zero_tags = read_slice(&zero_data, Container::Wav);

    assert_eq!(
        (
            zero_tags.title.as_str(),
            zero_tags.duration_us,
            zero_tags.bitrate_kbps,
        ),
        ("After Empty Data", None, None)
    );

    // Valid WAVE_FORMAT_EXTENSIBLE (PCM and IEEE_FLOAT) succeeds.
    for subformat in [wav::SUBFORMAT_PCM, wav::SUBFORMAT_IEEE_FLOAT] {
        let valid_ext = wav::file(&[
            wav::extensible_format(2, 44_100, 32, 22, &subformat),
            wav::chunk(b"data", &vec![0; 352_800]),
        ]);
        let ext_tags = read_slice(&valid_ext, Container::Wav);

        assert_eq!(
            (ext_tags.duration_us, ext_tags.bitrate_kbps),
            (Some(1_000_000), Some(2_822))
        );
    }

    // Truncated 26-byte extensible fmt, cbSize < 22, and unknown GUID are all rejected.
    let mut truncated_body = vec![0_u8; 26];
    truncated_body[0..2].copy_from_slice(&0xfffe_u16.to_le_bytes());
    truncated_body[2..4].copy_from_slice(&2_u16.to_le_bytes());
    truncated_body[4..8].copy_from_slice(&44_100_u32.to_le_bytes());
    truncated_body[8..12].copy_from_slice(&176_400_u32.to_le_bytes());
    truncated_body[12..14].copy_from_slice(&4_u16.to_le_bytes());
    truncated_body[14..16].copy_from_slice(&16_u16.to_le_bytes());
    truncated_body[16..18].copy_from_slice(&22_u16.to_le_bytes());
    truncated_body[24..26].copy_from_slice(&1_u16.to_le_bytes());

    let mut bad_guid = wav::SUBFORMAT_PCM;
    bad_guid[15] ^= 0xff;

    for bad_fmt in [
        wav::chunk(b"fmt ", &truncated_body),
        wav::extensible_format(2, 44_100, 16, 20, &wav::SUBFORMAT_PCM),
        wav::extensible_format(2, 44_100, 16, 22, &bad_guid),
    ] {
        let file = wav::file(&[bad_fmt, wav::chunk(b"data", &[0; 4_000])]);
        let tags = read_slice(&file, Container::Wav);

        assert_eq!((tags.duration_us, tags.bitrate_kbps), (None, None));
    }
}

#[test]
fn should_validate_aifc_comm_length_channels_sample_size_and_flac_streaminfo_length() {
    // AIFC requires the 4 compression-type bytes (chunk_len >= 22).
    let short_aifc = aiff::file(
        b"AIFC",
        &[
            aiff::common(2, 44_100, 16, 44_100, None),
            aiff::sound(44_100 * 4),
        ],
    );

    assert_eq!(
        (
            read_slice(&short_aifc, Container::Aiff).duration_us,
            read_slice(&short_aifc, Container::Aiff).bitrate_kbps,
        ),
        (None, None)
    );

    // Zero channels or zero uncompressed sample_size rejected.
    for (form, channels, bits, compression) in [
        (b"AIFF", 0, 16, None),
        (b"AIFF", 2, 0, None),
        (b"AIFC", 0, 16, Some(b"ima4")),
    ] {
        let file = aiff::file(
            form,
            &[
                aiff::common(channels, 44_100, bits, 44_100, compression),
                aiff::sound(16_000),
            ],
        );
        let tags = read_slice(&file, Container::Aiff);

        assert_eq!((tags.duration_us, tags.bitrate_kbps), (None, None));
    }

    // Compressed AIFC with valid channels and sample_size == 0 still computes duration and bitrate.
    let compressed_aifc = aiff::file(
        b"AIFC",
        &[
            aiff::common(2, 44_100, 0, 44_100, Some(b"ima4")),
            aiff::sound(44_100),
        ],
    );
    let comp_tags = read_slice(&compressed_aifc, Container::Aiff);

    assert_eq!(
        (comp_tags.duration_us, comp_tags.bitrate_kbps),
        (Some(1_000_000), Some(352))
    );

    // FLAC STREAMINFO must be exactly 34 bytes (neither 18 nor 40).
    let short_info = flac::streaminfo(44_100, 44_100)[..18].to_vec();
    let mut long_info = flac::streaminfo(44_100, 44_100);
    long_info.resize(40, 0);

    for bad_info in [short_info, long_info] {
        let file = flac::stream(
            &[],
            &[
                (0, bad_info),
                (4, flac::comments("v", &["TITLE=Still Read"])),
            ],
            1_000,
        );
        let tags = read_slice(&file, Container::Flac);

        assert_eq!(
            (tags.title.as_str(), tags.duration_us, tags.bitrate_kbps),
            ("Still Read", None, None)
        );
    }
}

#[test]
fn should_validate_itunes_v2_4_uppercase_payload_extended_headers_and_bomless_utf16() {
    // iTunes plain v2.4 size (300) with uppercase `AAAA...` payload that looks like a frame ID at +172.
    let text = "A".repeat(299);
    let mut title = b"TIT2".to_vec();
    title.extend_from_slice(&300_u32.to_be_bytes());
    title.extend_from_slice(&[0, 0, 0]);
    title.extend_from_slice(text.as_bytes());

    let tag = id3::tag(
        4,
        0,
        &[
            title,
            id3::text_frame(4, b"TPE1", Encoding::Latin1, "After Uppercase"),
        ],
        0,
    );
    let tags = read_slice(&mp3_with(tag), Container::Mp3);

    assert_eq!(tags.title.as_str(), &text[..MAX_TAG_TEXT_BYTES]);
    assert_eq!(tags.artist.as_str(), "After Uppercase");

    // Reject v2.3 extended header < 6 bytes, v2.4 extended header < 6 bytes, and non-syncsafe v2.4 size.
    for (version, ext_header) in [
        (3_u8, vec![0, 0, 0, 4, 0, 0, 0, 0]),
        (4_u8, vec![0, 0, 0, 4]),
        (4_u8, vec![0, 0, 0, 0x86, 1, 0]),
    ] {
        let body = [
            ext_header,
            id3::text_frame(version, b"TIT2", Encoding::Latin1, "Bad Ext"),
        ]
        .concat();
        let bad_tag = id3::tag(version, 0x40, &[body], 0);
        let bad_tags = read_slice(&mp3_with(bad_tag), Container::Mp3);

        assert!(bad_tags.title.is_empty(), "v2.{version}");
    }

    // BOM-less UTF-16LE starting with U+00FF / U+00FE must not be stripped as a split BOM.
    let bomless_ff = id3::frame(3, b"TIT2", 0, &[1, 0xff, 0x00, 0xfe, 0x00]);
    let bomless_fe = id3::frame(3, b"TPE1", 0, &[1, 0xfe, 0x00, 0xff, 0x00]);
    let bomless_tag = id3::tag(3, 0, &[bomless_ff, bomless_fe], 0);
    let bomless_tags = read_slice(&mp3_with(bomless_tag), Container::Mp3);

    assert_eq!(
        (bomless_tags.title.as_str(), bomless_tags.artist.as_str()),
        ("ÿþ", "þÿ")
    );
}

#[test]
fn should_handle_mp4_zero_us_mdhd_sibling_mdia_isolation_and_unknown_header_versions() {
    // Unusable 0-us mdhd (1 tick at 1 GHz) falls back to mvhd.
    let zero_us_mdhd = [
        mp4::file_type(),
        mp4::container(
            b"moov",
            &[
                mp4::media_header(b"mvhd", 0, 1_000, 5_000),
                mp4::sound_track(1_000_000_000, 1),
            ],
        ),
    ]
    .concat();

    assert_eq!(
        read_slice(&zero_us_mdhd, Container::Mp4).duration_us,
        Some(5_000_000)
    );

    // Overflowing v1 mdhd also falls back to mvhd.
    let overflow_mdhd = [
        mp4::file_type(),
        mp4::container(
            b"moov",
            &[
                mp4::media_header(b"mvhd", 0, 1_000, 5_000),
                mp4::container(
                    b"trak",
                    &[mp4::container(
                        b"mdia",
                        &[
                            mp4::media_header(b"mdhd", 1, 1, u64::MAX - 1),
                            mp4::handler(b"soun"),
                        ],
                    )],
                ),
            ],
        ),
    ]
    .concat();

    assert_eq!(
        read_slice(&overflow_mdhd, Container::Mp4).duration_us,
        Some(5_000_000)
    );

    // Sibling mdia isolation: video mdia timing must not leak into a sibling audio mdia without mdhd.
    let sibling_mdia = [
        mp4::file_type(),
        mp4::container(
            b"moov",
            &[
                mp4::media_header(b"mvhd", 0, 1_000, 5_000),
                mp4::container(
                    b"trak",
                    &[
                        mp4::container(
                            b"mdia",
                            &[
                                mp4::media_header(b"mdhd", 0, 1_000, 10_000),
                                mp4::handler(b"vide"),
                            ],
                        ),
                        mp4::container(b"mdia", &[mp4::handler(b"soun")]),
                    ],
                ),
            ],
        ),
    ]
    .concat();

    assert_eq!(
        read_slice(&sibling_mdia, Container::Mp4).duration_us,
        Some(5_000_000)
    );

    // Unknown mvhd / mdhd version >= 2 is rejected.
    let bad_mvhd_version = [
        mp4::file_type(),
        mp4::container(b"moov", &[mp4::media_header(b"mvhd", 2, 1_000, 5_000)]),
    ]
    .concat();

    assert_eq!(
        read_slice(&bad_mvhd_version, Container::Mp4).duration_us,
        None
    );

    let bad_mdhd_version = [
        mp4::file_type(),
        mp4::container(
            b"moov",
            &[
                mp4::media_header(b"mvhd", 0, 1_000, 5_000),
                mp4::container(
                    b"trak",
                    &[mp4::container(
                        b"mdia",
                        &[
                            mp4::media_header(b"mdhd", 2, 1_000, 10_000),
                            mp4::handler(b"soun"),
                        ],
                    )],
                ),
            ],
        ),
    ]
    .concat();

    assert_eq!(
        read_slice(&bad_mdhd_version, Container::Mp4).duration_us,
        Some(5_000_000)
    );
}

#[test]
fn should_preserve_prepopulated_fields_and_stream_properties_in_read_tags() {
    let secondary_pic = FoundPicture {
        artwork: EmbeddedArtwork {
            offset: 12,
            len: 34,
            format: ImageFormat::Png,
        },
        front_cover: false,
    };
    let front_pic = FoundPicture {
        artwork: EmbeddedArtwork {
            offset: 56,
            len: 78,
            format: ImageFormat::Jpeg,
        },
        front_cover: true,
    };

    for (container, valid_file) in [
        (Container::Mp3, deep_mp3()),
        (Container::Flac, bright_flac()),
        (Container::Wav, loop_wav()),
        (Container::Aiff, pad_aiff()),
        (Container::Mp4, lead_m4a()),
    ] {
        // Pre-populated stream properties and front cover survive valid AND empty reads.
        let mut tags = read_slice(&deep_mp3(), Container::Mp3);
        tags.artist.clear();
        tags.duration_us = Some(9_999_999);
        tags.bitrate_kbps = Some(320);
        tags.picture = Some(front_pic);

        let mut window = SliceWindow::new(&valid_file);
        let mut pace = Unpaced;
        assert_eq!(
            poll_now(read_tags(&mut window, &mut pace, container, &mut tags)),
            Ok(())
        );

        assert_eq!(tags.title.as_str(), "Deep Groove");
        assert!(!tags.artist.is_empty(), "{container:?} filled empty artist");
        assert_eq!(tags.duration_us, Some(9_999_999), "{container:?}");
        assert_eq!(tags.bitrate_kbps, Some(320), "{container:?}");
        assert_eq!(tags.picture, Some(front_pic), "{container:?}");

        let mut empty_window = SliceWindow::new(b"");
        assert_eq!(
            poll_now(read_tags(
                &mut empty_window,
                &mut pace,
                container,
                &mut tags
            )),
            Ok(())
        );
        assert_eq!(tags.duration_us, Some(9_999_999), "{container:?} empty");
        assert_eq!(tags.bitrate_kbps, Some(320), "{container:?} empty");

        // A non-front picture is still upgraded when a container supplies a front cover.
        if matches!(container, Container::Mp3 | Container::Flac | Container::Mp4) {
            let mut upgrade_tags = ParsedTags::new();
            upgrade_tags.picture = Some(secondary_pic);

            let mut upgrade_window = SliceWindow::new(&valid_file);
            assert_eq!(
                poll_now(read_tags(
                    &mut upgrade_window,
                    &mut pace,
                    container,
                    &mut upgrade_tags,
                )),
                Ok(())
            );
            assert_eq!(
                upgrade_tags.picture.map(|picture| picture.front_cover),
                Some(true),
                "{container:?}"
            );
        }
    }
}

#[test]
fn should_keep_first_valid_header_when_duplicate_headers_appear_in_either_order() {
    // WAV duplicate `fmt `: [valid, invalid], [invalid, valid], [valid1, valid2].
    let wav_valid = wav::format(2, 44_100, 16);
    let wav_valid_2 = wav::format(1, 8_000, 8);
    let wav_invalid = wav::chunk(b"fmt ", &[0; 8]);
    let wav_data = wav::chunk(b"data", &vec![0; 176_400]);

    for chunks in [
        vec![wav_valid.clone(), wav_invalid.clone(), wav_data.clone()],
        vec![wav_invalid, wav_valid.clone(), wav_data.clone()],
        vec![wav_valid, wav_valid_2, wav_data],
    ] {
        let tags = read_slice(&wav::file(&chunks), Container::Wav);

        assert_eq!(
            (tags.duration_us, tags.bitrate_kbps),
            (Some(1_000_000), Some(1_411))
        );
    }

    // AIFF duplicate `COMM`: [valid, invalid], [invalid, valid], [valid1, valid2].
    let aiff_valid = aiff::common(2, 44_100, 16, 44_100, None);
    let aiff_valid_2 = aiff::common(1, 8_000, 8, 8_000, None);
    let aiff_invalid = aiff::common(0, 44_100, 16, 44_100, None);
    let aiff_ssnd = aiff::sound(44_100 * 4);

    for chunks in [
        vec![aiff_valid.clone(), aiff_invalid.clone(), aiff_ssnd.clone()],
        vec![aiff_invalid, aiff_valid.clone(), aiff_ssnd.clone()],
        vec![aiff_valid, aiff_valid_2, aiff_ssnd],
    ] {
        let tags = read_slice(&aiff::file(b"AIFF", &chunks), Container::Aiff);

        assert_eq!(
            (tags.duration_us, tags.bitrate_kbps),
            (Some(1_000_000), Some(1_411))
        );
    }

    // FLAC duplicate `STREAMINFO`: [valid, invalid], [invalid, valid], [valid1, valid2].
    let flac_valid = flac::streaminfo(44_100, 44_100);
    let flac_valid_2 = flac::streaminfo(48_000, 96_000);
    let flac_invalid = flac::streaminfo(44_100, 44_100)[..18].to_vec();

    for blocks in [
        vec![(0, flac_valid.clone()), (0, flac_invalid.clone())],
        vec![(0, flac_invalid), (0, flac_valid.clone())],
        vec![(0, flac_valid), (0, flac_valid_2)],
    ] {
        let tags = read_slice(&flac::stream(&[], &blocks, 1_000), Container::Flac);

        assert_eq!(tags.duration_us, Some(1_000_000));
    }

    // MP4 duplicate `mvhd` and `mdhd` in both orders.
    let mvhd_valid = mp4::media_header(b"mvhd", 0, 1_000, 5_000);
    let mvhd_valid_2 = mp4::media_header(b"mvhd", 0, 1_000, 9_000);
    let mvhd_invalid = mp4::media_header(b"mvhd", 2, 1_000, 9_000);

    for children in [
        vec![mvhd_valid.clone(), mvhd_invalid.clone()],
        vec![mvhd_invalid, mvhd_valid.clone()],
        vec![mvhd_valid, mvhd_valid_2],
    ] {
        let file = [mp4::file_type(), mp4::container(b"moov", &children)].concat();

        assert_eq!(
            read_slice(&file, Container::Mp4).duration_us,
            Some(5_000_000)
        );
    }

    let mdhd_valid = mp4::media_header(b"mdhd", 0, 1_000, 3_000);
    let mdhd_valid_2 = mp4::media_header(b"mdhd", 0, 1_000, 7_000);
    let mdhd_invalid = mp4::media_header(b"mdhd", 0, 1_000_000_000, 1);

    for children in [
        vec![
            mdhd_valid.clone(),
            mdhd_invalid.clone(),
            mp4::handler(b"soun"),
        ],
        vec![mdhd_invalid, mdhd_valid.clone(), mp4::handler(b"soun")],
        vec![mdhd_valid, mdhd_valid_2, mp4::handler(b"soun")],
    ] {
        let file = [
            mp4::file_type(),
            mp4::container(
                b"moov",
                &[mp4::container(
                    b"trak",
                    &[mp4::container(b"mdia", &children)],
                )],
            ),
        ]
        .concat();

        assert_eq!(
            read_slice(&file, Container::Mp4).duration_us,
            Some(3_000_000)
        );
    }
}
