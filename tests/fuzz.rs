// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! Deterministic mutational fuzzing across all five container parsers and musical-key parsing.

mod common;

use backspin_audio_tags::{
    Container, MAX_TAG_TEXT_BYTES, MusicalKey, ParsedTags, SliceOutOfBounds, SliceWindow, Window,
    image_format, parse_musical_key, read_slice, read_tags,
};
use common::id3::{self, Encoding, V1};
use common::{
    BudgetError, CountingPacer, aiff, bright_flac, deep_mp3, flac, jpeg, lead_m4a, loop_wav, mp4,
    mpeg, pad_aiff, poll_now, read_with_budget, wav,
};

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;

        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }

    fn u8(&mut self) -> u8 {
        (self.next_u64() >> 56) as u8
    }
}

struct SmallChunkWindow<'bytes> {
    bytes: &'bytes [u8],
    chunk_size: usize,
}

impl Window for SmallChunkWindow<'_> {
    type Error = SliceOutOfBounds;

    fn file_len(&self) -> u32 {
        u32::try_from(self.bytes.len()).unwrap_or(u32::MAX)
    }

    async fn bytes(&mut self, offset: u32, len: usize) -> Result<&[u8], SliceOutOfBounds> {
        assert!(
            len <= 1_024,
            "Window::bytes requested {len} bytes (exceeds 1,024-byte contract)"
        );

        self.bytes
            .get(offset as usize..)
            .and_then(|rest| rest.get(..len))
            .ok_or(SliceOutOfBounds)
    }

    async fn bytes_from(
        &mut self,
        offset: u32,
        min: usize,
        max: usize,
    ) -> Result<&[u8], SliceOutOfBounds> {
        let rest = self.bytes.get(offset as usize..).unwrap_or(&[]);
        let len = max.min(min.max(self.chunk_size)).min(rest.len());

        Ok(&rest[..len])
    }
}

fn assert_tag_invariants(tags: &ParsedTags, bytes: &[u8]) {
    for field in [
        &tags.title,
        &tags.artist,
        &tags.album,
        &tags.genre,
        &tags.comment,
    ] {
        let text = field.as_str();

        assert!(text.len() <= MAX_TAG_TEXT_BYTES);
        assert_eq!(text, text.trim());
        assert!(!text.chars().any(char::is_control));
        assert_eq!(field.is_empty(), text.is_empty());
    }

    if let Some(bpm) = tags.bpm_hundredths {
        assert!(bpm > 0);
    }

    if let Some(key) = tags.key {
        assert_eq!(
            MusicalKey::from_harmonic_index(key.harmonic_index()),
            Some(key)
        );
    }

    if let Some(year) = tags.year {
        assert!(year > 0);
    }

    if let Some(track) = tags.track_number {
        assert!(track > 0);
    }

    if let Some(duration_us) = tags.duration_us {
        assert!(duration_us > 0);
    }

    if let Some(bitrate_kbps) = tags.bitrate_kbps {
        assert!(bitrate_kbps > 0);
    }

    if let Some(found) = tags.picture {
        let start = found.artwork.offset as usize;
        let end = start
            .checked_add(found.artwork.len as usize)
            .expect("picture end overflow");

        assert!(found.artwork.len >= 8);
        assert!(
            end <= bytes.len(),
            "picture {:?} out of bounds for file_len {}",
            found.artwork,
            bytes.len()
        );
        assert_eq!(image_format(&bytes[start..end]), Some(found.artwork.format));
    }
}

fn mutate(seed: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut data = seed.to_vec();
    let ops = 1 + rng.usize(4);

    for _ in 0..ops {
        if data.is_empty() {
            break;
        }

        match rng.usize(6) {
            // Flip 1..=8 random bytes.
            0 => {
                for _ in 0..=rng.usize(8) {
                    let at = rng.usize(data.len());
                    data[at] ^= 1 << rng.usize(8);
                }
            }
            // Overwrite a 4-byte span with extreme boundary lengths.
            1 if data.len() >= 4 => {
                const EXTREMES: [u32; 8] = [0, 1, 4, 7, 8, 0x7fff_ffff, 0x8000_0000, u32::MAX];
                let at = rng.usize(data.len() - 3);
                let value = EXTREMES[rng.usize(EXTREMES.len())];
                let bytes = if rng.usize(2) == 0 {
                    value.to_be_bytes()
                } else {
                    value.to_le_bytes()
                };

                data[at..at + 4].copy_from_slice(&bytes);
            }
            // Overwrite an 8-byte span with extreme 64-bit values (MP4 largesize / v1 mdhd).
            2 if data.len() >= 8 => {
                const EXTREMES: [u64; 6] = [0, 1, 8, 16, u64::MAX - 1, u64::MAX];
                let at = rng.usize(data.len() - 7);
                let value = EXTREMES[rng.usize(EXTREMES.len())];

                data[at..at + 8].copy_from_slice(&value.to_be_bytes());
            }
            // Truncate to a random length.
            3 => {
                let len = if rng.usize(2) == 0 {
                    rng.usize(data.len().min(64) + 1)
                } else {
                    rng.usize(data.len())
                };

                data.truncate(len);
            }
            // Inject 0xff / 0x00 runs (unsynchronisation and MPEG sync patterns).
            4 => {
                let at = rng.usize(data.len());
                let count = (1 + rng.usize(16)).min(data.len() - at);

                for offset in 0..count {
                    data[at + offset] = if offset % 2 == 0 { 0xff } else { 0x00 };
                }
            }
            // Splice a chunk elsewhere.
            _ => {
                let src = rng.usize(data.len());
                let len = (1 + rng.usize(32)).min(data.len() - src);
                let dst = rng.usize(data.len());
                let slice = data[src..src + len].to_vec();
                let copy = slice.len().min(data.len() - dst);

                data[dst..dst + copy].copy_from_slice(&slice[..copy]);
            }
        }
    }

    data
}

fn read_counted(bytes: &[u8], container: Container) -> ParsedTags {
    let mut tags = ParsedTags::new();
    let mut window = SliceWindow::new(bytes);
    let mut pace = CountingPacer::new(50_000);

    let result = poll_now(read_tags(&mut window, &mut pace, container, &mut tags));

    assert_eq!(
        result,
        Ok(()),
        "unexpected out-of-bounds read on {container:?} ({} bytes)",
        bytes.len()
    );

    tags
}

fn read_small_chunk(bytes: &[u8], container: Container, chunk_size: usize) -> ParsedTags {
    let mut tags = ParsedTags::new();
    let mut window = SmallChunkWindow { bytes, chunk_size };
    let mut pace = CountingPacer::new(100_000);

    let result = poll_now(read_tags(&mut window, &mut pace, container, &mut tags));

    assert_eq!(
        result,
        Ok(()),
        "unexpected out-of-bounds read in small-chunk window ({chunk_size}B) on {container:?}"
    );

    tags
}

fn seed_corpora() -> [(Container, Vec<Vec<u8>>); 5] {
    let unsync_mp3 = {
        let frames = [
            id3::text_frame(3, b"TIT2", Encoding::Utf16, "Ÿÿ Café"),
            id3::text_frame(3, b"TPE1", Encoding::Latin1, "Artist"),
        ]
        .concat();
        let unsync = id3::unsynchronise(&frames);
        let tag = id3::tag(3, 0x80, &[unsync], 0);

        [tag, mpeg::frames(4, mpeg::KBPS_128)].concat()
    };

    let v24_itunes_and_v1_mp3 = {
        let ext = vec![0, 0, 0, 6, 1, 0];
        let mut plain_title = b"TIT2".to_vec();
        plain_title.extend_from_slice(&200_u32.to_be_bytes());
        plain_title.extend_from_slice(&[0, 0, 0]);
        plain_title.extend_from_slice(&[b'A'; 199]);

        let tag = id3::tag(
            4,
            0x50,
            &[
                ext,
                plain_title,
                id3::text_frame(4, b"TPE1", Encoding::Utf8, "V24"),
            ],
            4,
        );
        let v1 = id3::v1(&V1 {
            title: "Fallback",
            artist: "V1",
            album: "Trailer",
            year: "2024",
            comment: "note",
            track: Some(3),
            genre: 35,
        });

        [
            tag,
            mpeg::xing_frame(mpeg::KBPS_128, 10),
            mpeg::frames(9, mpeg::KBPS_128),
            v1,
        ]
        .concat()
    };

    let v22_mp3 = {
        let tag = id3::tag(
            2,
            0,
            &[
                id3::text_frame(2, b"TT2", Encoding::Latin1, "V22"),
                id3::picture_frame(2, 3, Encoding::Utf16, "front", &jpeg(120)),
            ],
            0,
        );

        [tag, mpeg::frames(4, mpeg::KBPS_128)].concat()
    };

    let leading_id3_flac = flac::stream(
        &id3::tag(
            4,
            0x10,
            &[id3::text_frame(4, b"TIT2", Encoding::Utf8, "Leading")],
            0,
        ),
        &[
            (0, flac::streaminfo(48_000, 96_000)),
            (4, flac::comments("v", &["ARTIST=Vorbis", "BPM=128.5"])),
        ],
        256,
    );

    let extensible_wav = wav::file(&[
        wav::extensible_format(2, 44_100, 32, 22, &wav::SUBFORMAT_IEEE_FLOAT),
        wav::chunk(
            b"id3 ",
            &id3::tag(
                3,
                0,
                &[id3::text_frame(3, b"TIT2", Encoding::Latin1, "Ext WAV")],
                0,
            ),
        ),
        wav::list(b"INFO", &[(b"IART", b"Caf\xe9\0")]),
        wav::chunk(b"data", &vec![0; 4_096]),
    ]);

    let compressed_aifc = aiff::file(
        b"AIFC",
        &[
            aiff::chunk(b"FVER", &[0xa2, 0x80, 0x51, 0x40]),
            aiff::common(2, 8_000, 16, 44_100, Some(b"ima4")),
            aiff::chunk(b"NAME", b"Caf\x8e"),
            aiff::chunk(b"ANNO", b"Compressed note"),
            aiff::sound(2_048),
        ],
    );

    let rich_mp4 = [
        mp4::file_type(),
        mp4::container(
            b"moov",
            &[
                mp4::media_header(b"mvhd", 1, 600, 1_200),
                mp4::container(
                    b"trak",
                    &[
                        mp4::container(
                            b"mdia",
                            &[
                                mp4::media_header(b"mdhd", 0, 1_000, 5_000),
                                mp4::handler(b"vide"),
                            ],
                        ),
                        mp4::container(
                            b"mdia",
                            &[
                                mp4::media_header(b"mdhd", 1, 44_100, 88_200),
                                mp4::handler(b"soun"),
                            ],
                        ),
                    ],
                ),
                mp4::large_atom(b"free", &[0; 16]),
                mp4::container(
                    b"meta",
                    &[
                        mp4::handler(b"mdir"),
                        mp4::container(
                            b"ilst",
                            &[
                                mp4::item(b"\xa9nam", 2, &[0, b'H', 0, b'i']),
                                mp4::freeform_item("initialkey", "8A"),
                                mp4::freeform_item("BPM", "126.5"),
                            ],
                        ),
                    ],
                ),
            ],
        ),
    ]
    .concat();

    [
        (
            Container::Mp3,
            vec![deep_mp3(), unsync_mp3, v24_itunes_and_v1_mp3, v22_mp3],
        ),
        (Container::Flac, vec![bright_flac(), leading_id3_flac]),
        (Container::Wav, vec![loop_wav(), extensible_wav]),
        (Container::Aiff, vec![pad_aiff(), compressed_aifc]),
        (Container::Mp4, vec![lead_m4a(), rich_mp4]),
    ]
}

#[test]
fn should_never_panic_or_loop_on_mutated_and_random_inputs() {
    let corpora = seed_corpora();
    let mut rng = Rng(0xbad5_eed1_2026_0001);
    let chunk_sizes = [1_usize, 3, 7, 13, 64];

    for (container, seeds) in &corpora {
        // 1,500 mutated fixtures per container with bounded step counting and OOB checks.
        for _ in 0..1_500 {
            let seed = &seeds[rng.usize(seeds.len())];
            let mutated = mutate(seed, &mut rng);
            let tags = read_counted(&mutated, *container);

            assert_tag_invariants(&tags, &mutated);
        }

        // 500 purely random buffers per container (0..=512 bytes) through `read_counted`.
        for _ in 0..500 {
            let len = rng.usize(513);
            let mut buf = vec![0_u8; len];

            for byte in &mut buf {
                *byte = rng.u8();
            }

            let tags = read_counted(&buf, *container);

            assert_tag_invariants(&tags, &buf);
        }

        // 250 small-chunk windowed passes verifying equivalence with `read_slice` and <= 1,024B reads.
        for iteration in 0..250 {
            let seed = &seeds[rng.usize(seeds.len())];
            let mutated = mutate(seed, &mut rng);
            let chunk_size = chunk_sizes[iteration % chunk_sizes.len()];
            let windowed = read_small_chunk(&mutated, *container, chunk_size);
            let direct = read_slice(&mutated, *container);

            assert_eq!(windowed, direct);
            assert_tag_invariants(&windowed, &mutated);
        }

        // 150 budgeted-window passes distinguishing deliberate `BudgetSpent` from parser OOB errors.
        for iteration in 0..150 {
            let seed = &seeds[rng.usize(seeds.len())];
            let mutated = mutate(seed, &mut rng);
            let max_fills = 1 + (iteration % 8) as u16;
            let (budget_tags, result) = read_with_budget(*container, mutated.clone(), max_fills);

            assert_tag_invariants(&budget_tags, &mutated);

            match result {
                Ok(()) => assert_eq!(budget_tags, read_slice(&mutated, *container)),
                Err(BudgetError::BudgetSpent) => {}
                Err(BudgetError::OutOfBounds) => {
                    panic!("unexpected OutOfBounds in BudgetedWindow on {container:?}");
                }
            }
        }
    }
}

#[test]
fn should_never_panic_and_roundtrip_on_fuzzed_musical_keys() {
    const SEEDS: [&str; 12] = [
        "Am",
        "C#m",
        "Eb",
        "F\u{266f}",
        "G\u{266d}min",
        "1A",
        "8B",
        "12A",
        "1m",
        "12d",
        "Dmaj",
        "Bbminor",
    ];
    const ALPHABET: [char; 30] = [
        'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'a', 'b', 'd', 'm', 'i', 'n', 'j', 'o', 'r', '0',
        '1', '2', '8', '9', '#', '\u{266f}', '\u{266d}', ' ', '\t', '\0', 'é', '🎵',
    ];

    let mut rng = Rng(0x5eed_cafe_2026_0002);

    let check = |candidate: &str| {
        let parsed = parse_musical_key(candidate);

        if let Some(key) = parsed {
            assert!(key.harmonic_index() < 24);
            assert_eq!(
                MusicalKey::from_harmonic_index(key.harmonic_index()),
                Some(key)
            );
        }

        let padded = format!("  {candidate}\t\n");
        assert_eq!(parse_musical_key(&padded), parsed);
    };

    // Mutate valid key strings.
    for _ in 0..1_500 {
        let mut chars: Vec<char> = SEEDS[rng.usize(SEEDS.len())].chars().collect();
        let ops = 1 + rng.usize(3);

        for _ in 0..ops {
            match rng.usize(3) {
                0 if !chars.is_empty() => {
                    let at = rng.usize(chars.len());
                    chars[at] = ALPHABET[rng.usize(ALPHABET.len())];
                }
                1 => {
                    let at = rng.usize(chars.len() + 1);
                    chars.insert(at, ALPHABET[rng.usize(ALPHABET.len())]);
                }
                _ if !chars.is_empty() => {
                    let at = rng.usize(chars.len());
                    chars.remove(at);
                }
                _ => {}
            }
        }

        let candidate: String = chars.into_iter().collect();
        check(&candidate);
    }

    // Purely random UTF-8 strings (including multi-byte codepoints).
    for _ in 0..1_500 {
        let len = rng.usize(16);
        let mut candidate = String::with_capacity(len);

        for _ in 0..len {
            if rng.usize(2) == 0 {
                candidate.push(ALPHABET[rng.usize(ALPHABET.len())]);
            } else {
                let raw = rng.next_u64() as u32 % 0x11_0000;
                if let Some(ch) = char::from_u32(raw) {
                    candidate.push(ch);
                }
            }
        }

        check(&candidate);
    }
}
