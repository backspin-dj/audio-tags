// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

mod common;

use backspin_audio_tags::{
    Container, EmbeddedArtwork, FoundPicture, ImageFormat, MAX_TAG_TEXT_BYTES, MusicalKey,
    MusicalMode, PitchClass, image_format, parse_musical_key, read_slice,
};
use common::id3::{self, Encoding, V1};
use common::{
    BRIGHT_COVER_BYTES, BudgetError, DEEP_COVER_BYTES, LEAD_COVER_BYTES, aiff, bright_flac,
    deep_mp3, flac, jpeg, lead_m4a, loop_wav, mp4, mpeg, offset_of, pad_aiff, png,
    read_with_budget, wav,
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
