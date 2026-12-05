// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! Deterministic mutational fuzzing across all five container parsers.

mod common;

use core::pin::pin;
use core::task::{Context, Poll, Waker};

use backspin_audio_tags::{
    Container, MAX_TAG_TEXT_BYTES, Pacer, ParsedTags, SliceOutOfBounds, SliceWindow, read_slice,
    read_tags,
};
use common::{bright_flac, deep_mp3, id3, lead_m4a, loop_wav, mp4, mpeg, pad_aiff};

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

fn assert_tag_invariants(tags: &ParsedTags, file_len: usize) {
    for text in [
        &tags.title,
        &tags.artist,
        &tags.album,
        &tags.genre,
        &tags.comment,
    ] {
        assert!(text.as_str().len() <= MAX_TAG_TEXT_BYTES);
    }

    if let Some(duration_us) = tags.duration_us {
        assert!(duration_us > 0);
    }

    if let Some(bitrate_kbps) = tags.bitrate_kbps {
        assert!(bitrate_kbps > 0);
    }

    if let Some(found) = tags.picture {
        assert!(found.artwork.len >= 8);
        assert!(
            u64::from(found.artwork.offset) + u64::from(found.artwork.len) <= file_len as u64,
            "picture {:?} out of bounds for file_len {file_len}",
            found.artwork
        );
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

struct CountingPacer {
    steps: u32,
}

impl Pacer for CountingPacer {
    async fn step(&mut self) {
        self.steps += 1;
        assert!(self.steps < 50_000, "parser exceeded step limit");
    }
}

fn read_counted(bytes: &[u8], container: Container) -> ParsedTags {
    let mut tags = ParsedTags::new();
    let mut window = SliceWindow::new(bytes);
    let mut pace = CountingPacer { steps: 0 };
    let mut context = Context::from_waker(Waker::noop());

    {
        let mut future = pin!(read_tags(&mut window, &mut pace, container, &mut tags));

        match future.as_mut().poll(&mut context) {
            Poll::Ready(Ok(()) | Err(SliceOutOfBounds)) => {}
            Poll::Pending => unreachable!("SliceWindow and CountingPacer never suspend"),
        }
    }

    tags
}

#[test]
fn should_never_panic_or_loop_on_mutated_and_random_inputs() {
    let unsync_mp3 = {
        let frames = [
            id3::text_frame(3, b"TIT2", id3::Encoding::Utf16, "Ÿÿ"),
            id3::text_frame(3, b"TPE1", id3::Encoding::Latin1, "Artist"),
        ]
        .concat();
        let unsync = id3::unsynchronise(&frames);
        let tag = id3::tag(3, 0x80, &[unsync], 0);
        [tag, mpeg::frames(4, mpeg::KBPS_128)].concat()
    };
    let large_mp4 = [
        mp4::file_type(),
        mp4::container(
            b"moov",
            &[
                mp4::media_header(b"mvhd", 1, 600, 1_200),
                mp4::large_atom(b"udta", &[0; 16]),
            ],
        ),
    ]
    .concat();

    let corpora: [(Container, Vec<Vec<u8>>); 5] = [
        (Container::Mp3, vec![deep_mp3(), unsync_mp3]),
        (Container::Flac, vec![bright_flac()]),
        (Container::Wav, vec![loop_wav()]),
        (Container::Aiff, vec![pad_aiff()]),
        (Container::Mp4, vec![lead_m4a(), large_mp4]),
    ];

    let mut rng = Rng(0xbad5_eed1_2026_0001);

    for (container, seeds) in &corpora {
        // 1,500 mutated fixtures per container with bounded step counting.
        for _ in 0..1_500 {
            let seed = &seeds[rng.usize(seeds.len())];
            let mutated = mutate(seed, &mut rng);
            let tags = read_counted(&mutated, *container);
            assert_tag_invariants(&tags, mutated.len());
        }

        // 500 purely random buffers per container (0..=512 bytes).
        for _ in 0..500 {
            let len = rng.usize(513);
            let mut buf = vec![0u8; len];
            for byte in &mut buf {
                *byte = rng.u8();
            }
            let tags = read_slice(&buf, *container);
            assert_tag_invariants(&tags, buf.len());
        }
    }
}
