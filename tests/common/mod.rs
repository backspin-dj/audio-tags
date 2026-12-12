// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

#![allow(dead_code, reason = "shared test fixture helpers")]

use core::pin::pin;
use core::task::{Context, Poll, Waker};

use backspin_audio_tags::{Container, Pacer, ParsedTags, Unpaced, Window, read_tags};

pub const DEEP_COVER_BYTES: usize = 6_000;
pub const BRIGHT_COVER_BYTES: usize = 5_000;
pub const LEAD_COVER_BYTES: usize = 3_072;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetError {
    OutOfBounds,
    BudgetSpent,
}

/// A 4 KiB-windowed reader with a fill budget, mirroring embedded block-cache scanning.
pub struct BudgetedWindow {
    bytes: Vec<u8>,
    window_start: u32,
    window_len: usize,
    fills_left: u16,
}

impl BudgetedWindow {
    pub fn new(bytes: Vec<u8>, max_fills: u16) -> Self {
        Self {
            bytes,
            window_start: 0,
            window_len: 0,
            fills_left: max_fills,
        }
    }

    fn cover(&mut self, offset: u32, len: usize) -> Result<&[u8], BudgetError> {
        const WINDOW_BYTES: usize = 4_096;
        let window_end = u64::from(self.window_start) + self.window_len as u64;
        let held = offset >= self.window_start && u64::from(offset) + len as u64 <= window_end;

        if !held {
            self.fills_left = self
                .fills_left
                .checked_sub(1)
                .ok_or(BudgetError::BudgetSpent)?;
            let start = offset as usize;
            let end = start.saturating_add(WINDOW_BYTES).min(self.bytes.len());
            self.window_start = offset;
            self.window_len = end.saturating_sub(start);
        }

        let start = offset as usize;
        let end = start.checked_add(len).ok_or(BudgetError::OutOfBounds)?;

        self.bytes.get(start..end).ok_or(BudgetError::OutOfBounds)
    }
}

impl Window for BudgetedWindow {
    type Error = BudgetError;

    fn file_len(&self) -> u32 {
        self.bytes.len() as u32
    }

    async fn bytes(&mut self, offset: u32, len: usize) -> Result<&[u8], BudgetError> {
        self.cover(offset, len)
    }

    async fn bytes_from(
        &mut self,
        offset: u32,
        min: usize,
        max: usize,
    ) -> Result<&[u8], BudgetError> {
        let remaining = self.file_len().saturating_sub(offset) as usize;
        let want = min.min(remaining);

        if want == 0 && remaining == 0 {
            return Ok(&[]);
        }

        let _ = self.cover(offset, want.max(1))?;
        let window_end = self.window_start as usize + self.window_len;
        let start = offset as usize;
        let end = start
            .saturating_add(max)
            .min(window_end)
            .min(self.bytes.len());

        Ok(&self.bytes[start..end])
    }
}

pub struct CountingPacer {
    pub steps: u32,
    pub limit: u32,
}

impl CountingPacer {
    pub fn new(limit: u32) -> Self {
        Self { steps: 0, limit }
    }
}

impl Pacer for CountingPacer {
    async fn step(&mut self) {
        self.steps += 1;
        assert!(self.steps < self.limit, "parser exceeded step limit");
    }
}

pub fn poll_now<Output>(future: impl core::future::Future<Output = Output>) -> Output {
    let mut context = Context::from_waker(Waker::noop());
    let mut future = pin!(future);

    match future.as_mut().poll(&mut context) {
        Poll::Ready(output) => output,
        Poll::Pending => unreachable!("test window and pacer never suspend"),
    }
}

pub fn read_with_budget(
    container: Container,
    bytes: Vec<u8>,
    max_fills: u16,
) -> (ParsedTags, Result<(), BudgetError>) {
    let mut tags = ParsedTags::new();
    let mut window = BudgetedWindow::new(bytes, max_fills);
    let mut pace = Unpaced;

    let result = poll_now(read_tags(&mut window, &mut pace, container, &mut tags));

    (tags, result)
}

pub fn offset_of(bytes: &[u8], needle: &[u8]) -> u32 {
    bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("fixture contains expected bytes") as u32
}

pub fn jpeg(len: usize) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe0];
    bytes.resize(len.max(6) - 2, 0x5a);
    bytes.extend_from_slice(&[0xff, 0xd9]);
    bytes
}

pub fn png(len: usize) -> Vec<u8> {
    let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.resize(len.max(8), 0xa5);
    bytes
}

pub mod id3 {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Encoding {
        Latin1,
        Utf16,
        Utf16Be,
        Utf8,
    }

    impl Encoding {
        fn byte(self) -> u8 {
            match self {
                Self::Latin1 => 0,
                Self::Utf16 => 1,
                Self::Utf16Be => 2,
                Self::Utf8 => 3,
            }
        }

        pub fn encode(self, text: &str) -> Vec<u8> {
            match self {
                Self::Latin1 => text
                    .chars()
                    .map(|ch| u8::try_from(u32::from(ch)).unwrap_or(b'?'))
                    .collect(),
                Self::Utf16 => [0xff, 0xfe]
                    .into_iter()
                    .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
                    .collect(),
                Self::Utf16Be => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
                Self::Utf8 => text.as_bytes().to_vec(),
            }
        }

        fn terminator(self) -> &'static [u8] {
            match self {
                Self::Utf16 | Self::Utf16Be => &[0, 0],
                Self::Latin1 | Self::Utf8 => &[0],
            }
        }
    }

    pub fn frame(version: u8, id: &[u8], flags: u8, body: &[u8]) -> Vec<u8> {
        let size = body.len() as u32;
        let mut bytes = id.to_vec();

        match version {
            2 => bytes.extend_from_slice(&size.to_be_bytes()[1..]),
            3 => bytes.extend_from_slice(&size.to_be_bytes()),
            _ => bytes.extend_from_slice(&syncsafe(size)),
        }

        if version != 2 {
            bytes.extend_from_slice(&[0, flags]);
        }

        bytes.extend_from_slice(body);
        bytes
    }

    pub fn text_frame(version: u8, id: &[u8], encoding: Encoding, text: &str) -> Vec<u8> {
        let mut body = vec![encoding.byte()];
        body.extend(encoding.encode(text));
        frame(version, id, 0, &body)
    }

    pub fn comment_frame(
        version: u8,
        encoding: Encoding,
        description: &str,
        text: &str,
    ) -> Vec<u8> {
        let mut body = vec![encoding.byte()];
        body.extend_from_slice(b"eng");
        body.extend(encoding.encode(description));
        body.extend_from_slice(encoding.terminator());
        body.extend(encoding.encode(text));
        let id: &[u8] = if version == 2 { b"COM" } else { b"COMM" };
        frame(version, id, 0, &body)
    }

    pub fn picture_frame(
        version: u8,
        picture_type: u8,
        encoding: Encoding,
        description: &str,
        image: &[u8],
    ) -> Vec<u8> {
        let mut body = vec![encoding.byte()];
        let id: &[u8] = if version == 2 {
            body.extend_from_slice(b"JPG");
            b"PIC"
        } else {
            body.extend_from_slice(b"image/jpeg\0");
            b"APIC"
        };
        body.push(picture_type);
        body.extend(encoding.encode(description));
        body.extend_from_slice(encoding.terminator());
        body.extend_from_slice(image);
        frame(version, id, 0, &body)
    }

    pub fn tag(version: u8, flags: u8, frames: &[Vec<u8>], padding: usize) -> Vec<u8> {
        let body: Vec<u8> = frames
            .iter()
            .flatten()
            .copied()
            .chain(core::iter::repeat_n(0, padding))
            .collect();
        let size = syncsafe(body.len() as u32);
        let mut bytes = vec![b'I', b'D', b'3', version, 0, flags];
        bytes.extend_from_slice(&size);
        bytes.extend_from_slice(&body);

        if version == 4 && flags & 0x10 != 0 {
            bytes.extend_from_slice(&[b'3', b'D', b'I', version, 0, flags]);
            bytes.extend_from_slice(&size);
        }

        bytes
    }

    pub fn unsynchronise(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len() * 2);

        for (position, byte) in bytes.iter().enumerate() {
            out.push(*byte);
            let next = bytes.get(position + 1).copied().unwrap_or(0);

            if *byte == 0xff && (next == 0 || next >= 0xe0) {
                out.push(0);
            }
        }

        out
    }

    #[derive(Clone, Copy, Debug)]
    pub struct V1<'text> {
        pub title: &'text str,
        pub artist: &'text str,
        pub album: &'text str,
        pub year: &'text str,
        pub comment: &'text str,
        pub track: Option<u8>,
        pub genre: u8,
    }

    pub fn v1(fields: &V1<'_>) -> Vec<u8> {
        let mut bytes = b"TAG".to_vec();
        let mut field = |text: &str, len: usize| {
            let mut stored = text.as_bytes().to_vec();
            stored.resize(len, 0);
            bytes.extend_from_slice(&stored);
        };

        field(fields.title, 30);
        field(fields.artist, 30);
        field(fields.album, 30);
        field(fields.year, 4);

        match fields.track {
            Some(track) => {
                field(fields.comment, 28);
                bytes.extend_from_slice(&[0, track]);
            }
            None => field(fields.comment, 30),
        }

        bytes.push(fields.genre);
        bytes
    }

    fn syncsafe(value: u32) -> [u8; 4] {
        [
            (value >> 21 & 0x7f) as u8,
            (value >> 14 & 0x7f) as u8,
            (value >> 7 & 0x7f) as u8,
            (value & 0x7f) as u8,
        ]
    }
}

pub mod mpeg {
    const KBPS: [u32; 14] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];

    pub const KBPS_128: u8 = 9;
    pub const KBPS_192: u8 = 11;

    pub fn frame(bitrate_index: u8) -> Vec<u8> {
        let kbps = KBPS[usize::from(bitrate_index) - 1];
        let len = (144 * kbps * 1000 / 44_100) as usize;
        let mut bytes = vec![0xff, 0xfb, bitrate_index << 4, 0x00];
        bytes.resize(len, 0);
        bytes
    }

    pub fn frames(count: usize, bitrate_index: u8) -> Vec<u8> {
        (0..count).flat_map(|_| frame(bitrate_index)).collect()
    }

    pub fn frame_with_header(header: [u8; 4], len: usize) -> Vec<u8> {
        let mut bytes = header.to_vec();
        bytes.resize(len, 0);

        bytes
    }

    pub fn xing_frame(bitrate_index: u8, total_frames: u32) -> Vec<u8> {
        let mut bytes = frame(bitrate_index);
        bytes[0x24..0x28].copy_from_slice(b"Xing");
        bytes[0x28..0x2c].copy_from_slice(&1_u32.to_be_bytes());
        bytes[0x2c..0x30].copy_from_slice(&total_frames.to_be_bytes());
        bytes
    }
}

pub mod flac {
    pub fn streaminfo(sample_rate: u32, total_samples: u64) -> Vec<u8> {
        let mut body = vec![0_u8; 34];
        body[0..2].copy_from_slice(&4096_u16.to_be_bytes());
        body[2..4].copy_from_slice(&4096_u16.to_be_bytes());
        let packed: u64 = (u64::from(sample_rate) << 44) | (1 << 41) | (15 << 36) | total_samples;
        body[10..18].copy_from_slice(&packed.to_be_bytes());
        body
    }

    pub fn comments(vendor: &str, comments: &[&str]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        body.extend_from_slice(vendor.as_bytes());
        body.extend_from_slice(&(comments.len() as u32).to_le_bytes());

        for comment in comments {
            body.extend_from_slice(&(comment.len() as u32).to_le_bytes());
            body.extend_from_slice(comment.as_bytes());
        }

        body
    }

    pub fn picture(picture_type: u32, mime: &str, image: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&picture_type.to_be_bytes());
        body.extend_from_slice(&(mime.len() as u32).to_be_bytes());
        body.extend_from_slice(mime.as_bytes());
        body.extend_from_slice(&5_u32.to_be_bytes());
        body.extend_from_slice(b"cover");
        body.extend_from_slice(&[0; 16]);
        body.extend_from_slice(&(image.len() as u32).to_be_bytes());
        body.extend_from_slice(image);
        body
    }

    pub fn stream(leading: &[u8], blocks: &[(u8, Vec<u8>)], audio_len: usize) -> Vec<u8> {
        let mut bytes = leading.to_vec();
        bytes.extend_from_slice(b"fLaC");

        for (position, (kind, body)) in blocks.iter().enumerate() {
            let last = if position + 1 == blocks.len() {
                0x80
            } else {
                0
            };
            let len = (body.len() as u32).to_be_bytes();
            bytes.extend_from_slice(&[last | kind, len[1], len[2], len[3]]);
            bytes.extend_from_slice(body);
        }

        bytes.resize(bytes.len() + audio_len, 0);
        bytes
    }
}

pub mod wav {
    pub const SUBFORMAT_PCM: [u8; 16] = [
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b,
        0x71,
    ];
    pub const SUBFORMAT_IEEE_FLOAT: [u8; 16] = [
        0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b,
        0x71,
    ];

    pub fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = id.to_vec();
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(body);
        if body.len() % 2 == 1 {
            bytes.push(0);
        }
        bytes
    }

    pub fn format(channels: u16, sample_rate: u32, bits: u16) -> Vec<u8> {
        let block_align = channels * bits.div_ceil(8);
        let mut body = Vec::new();
        body.extend_from_slice(&1_u16.to_le_bytes());
        body.extend_from_slice(&channels.to_le_bytes());
        body.extend_from_slice(&sample_rate.to_le_bytes());
        body.extend_from_slice(&(sample_rate * u32::from(block_align)).to_le_bytes());
        body.extend_from_slice(&block_align.to_le_bytes());
        body.extend_from_slice(&bits.to_le_bytes());
        chunk(b"fmt ", &body)
    }

    pub fn extensible_format(
        channels: u16,
        sample_rate: u32,
        bits: u16,
        cb_size: u16,
        subformat: &[u8; 16],
    ) -> Vec<u8> {
        let block_align = channels * bits.div_ceil(8);
        let mut body = Vec::with_capacity(40);
        body.extend_from_slice(&0xfffe_u16.to_le_bytes());
        body.extend_from_slice(&channels.to_le_bytes());
        body.extend_from_slice(&sample_rate.to_le_bytes());
        body.extend_from_slice(&(sample_rate * u32::from(block_align)).to_le_bytes());
        body.extend_from_slice(&block_align.to_le_bytes());
        body.extend_from_slice(&bits.to_le_bytes());
        body.extend_from_slice(&cb_size.to_le_bytes());
        body.extend_from_slice(&bits.to_le_bytes());
        body.extend_from_slice(&0_u32.to_le_bytes());
        body.extend_from_slice(subformat);
        chunk(b"fmt ", &body)
    }

    pub fn list(list_type: &[u8; 4], entries: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut body = list_type.to_vec();
        for (id, text) in entries {
            body.extend(chunk(id, text));
        }
        chunk(b"LIST", &body)
    }

    pub fn file(chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.iter().flatten().copied().collect();
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&(body.len() as u32 + 4).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(&body);
        bytes
    }
}

pub mod aiff {
    pub fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = id.to_vec();
        bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
        bytes.extend_from_slice(body);
        if body.len() % 2 == 1 {
            bytes.push(0);
        }
        bytes
    }

    pub fn extended(rate: u32) -> [u8; 10] {
        let bits = 32 - rate.leading_zeros();
        let exponent = 16_383 + bits as u16 - 1;
        let mantissa = u64::from(rate) << (64 - bits);
        let mut bytes = [0; 10];
        bytes[..2].copy_from_slice(&exponent.to_be_bytes());
        bytes[2..].copy_from_slice(&mantissa.to_be_bytes());
        bytes
    }

    pub fn common(
        channels: u16,
        sample_frames: u32,
        bits: u16,
        rate: u32,
        compression: Option<&[u8; 4]>,
    ) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&channels.to_be_bytes());
        body.extend_from_slice(&sample_frames.to_be_bytes());
        body.extend_from_slice(&bits.to_be_bytes());
        body.extend_from_slice(&extended(rate));
        if let Some(compression) = compression {
            body.extend_from_slice(compression);
            body.extend_from_slice(&[0, 0]);
        }
        chunk(b"COMM", &body)
    }

    pub fn sound(audio_len: usize) -> Vec<u8> {
        let mut body = vec![0_u8; 8];
        body.resize(8 + audio_len, 0);
        chunk(b"SSND", &body)
    }

    pub fn file(form_type: &[u8; 4], chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.iter().flatten().copied().collect();
        let mut bytes = b"FORM".to_vec();
        bytes.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
        bytes.extend_from_slice(form_type);
        bytes.extend_from_slice(&body);
        bytes
    }
}

pub mod mp4 {
    pub fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = (body.len() as u32 + 8).to_be_bytes().to_vec();
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(body);
        bytes
    }

    pub fn large_atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = 1_u32.to_be_bytes().to_vec();
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(&(body.len() as u64 + 16).to_be_bytes());
        bytes.extend_from_slice(body);
        bytes
    }

    pub fn container(kind: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = children.iter().flatten().copied().collect();
        atom(kind, &body)
    }

    pub fn data_body(data_type: u32, payload: &[u8]) -> Vec<u8> {
        let mut body = data_type.to_be_bytes().to_vec();
        body.extend_from_slice(&[0; 4]);
        body.extend_from_slice(payload);
        body
    }

    pub fn item(kind: &[u8; 4], data_type: u32, payload: &[u8]) -> Vec<u8> {
        atom(kind, &atom(b"data", &data_body(data_type, payload)))
    }

    pub fn text_item(kind: &[u8; 4], text: &str) -> Vec<u8> {
        item(kind, 1, text.as_bytes())
    }

    pub fn freeform_item(name: &str, text: &str) -> Vec<u8> {
        let mut mean = vec![0; 4];
        let mut named = vec![0; 4];
        mean.extend_from_slice(b"com.apple.iTunes");
        named.extend_from_slice(name.as_bytes());
        container(
            b"----",
            &[
                atom(b"mean", &mean),
                atom(b"name", &named),
                atom(b"data", &data_body(1, text.as_bytes())),
            ],
        )
    }

    pub fn media_header(kind: &[u8; 4], version: u8, timescale: u32, duration: u64) -> Vec<u8> {
        let mut body = vec![version, 0, 0, 0];
        if version == 1 {
            body.extend_from_slice(&[0; 16]);
            body.extend_from_slice(&timescale.to_be_bytes());
            body.extend_from_slice(&duration.to_be_bytes());
        } else {
            body.extend_from_slice(&[0; 8]);
            body.extend_from_slice(&timescale.to_be_bytes());
            body.extend_from_slice(&(duration as u32).to_be_bytes());
        }
        body.extend_from_slice(&[0; 8]);
        atom(kind, &body)
    }

    pub fn handler(handler: &[u8; 4]) -> Vec<u8> {
        let mut body = vec![0; 8];
        body.extend_from_slice(handler);
        body.extend_from_slice(&[0; 13]);
        atom(b"hdlr", &body)
    }

    pub fn sound_track(timescale: u32, duration: u64) -> Vec<u8> {
        container(
            b"trak",
            &[container(
                b"mdia",
                &[
                    media_header(b"mdhd", 0, timescale, duration),
                    handler(b"soun"),
                ],
            )],
        )
    }

    pub fn meta(items: &[Vec<u8>]) -> Vec<u8> {
        let mut body = vec![0; 4];
        body.extend(handler(b"mdir"));
        body.extend(container(b"ilst", items));
        atom(b"meta", &body)
    }

    pub fn file_type() -> Vec<u8> {
        atom(b"ftyp", b"M4A \0\0\0\0M4A mp42isom")
    }
}

pub fn deep_mp3() -> Vec<u8> {
    let tag = id3::tag(
        3,
        0,
        &[
            id3::text_frame(3, b"TIT2", id3::Encoding::Utf16, "Deep Groove"),
            id3::text_frame(3, b"TPE1", id3::Encoding::Latin1, "Ana"),
            id3::text_frame(3, b"TALB", id3::Encoding::Latin1, "Night"),
            id3::text_frame(3, b"TCON", id3::Encoding::Latin1, "(35)"),
            id3::text_frame(3, b"TBPM", id3::Encoding::Latin1, "124"),
            id3::text_frame(3, b"TKEY", id3::Encoding::Latin1, "8A"),
            id3::text_frame(3, b"TYER", id3::Encoding::Latin1, "2019"),
            id3::text_frame(3, b"TRCK", id3::Encoding::Latin1, "3/12"),
            id3::comment_frame(3, id3::Encoding::Latin1, "iTunNORM", " 0000 0000"),
            id3::comment_frame(3, id3::Encoding::Utf16, "", "Warm-up"),
            id3::picture_frame(3, 3, id3::Encoding::Latin1, "", &jpeg(DEEP_COVER_BYTES)),
        ],
        64,
    );

    [tag, mpeg::frames(20, mpeg::KBPS_128)].concat()
}

pub fn bright_flac() -> Vec<u8> {
    flac::stream(
        &[],
        &[
            (0, flac::streaminfo(44_100, 441_000)),
            (
                4,
                flac::comments(
                    "reference libFLAC",
                    &[
                        "title=Bright Lights",
                        "ARTIST=Ben",
                        "Album=Night",
                        "GENRE=House",
                        "BPM=126.5",
                        "INITIALKEY=1d",
                        "DATE=2020-01-02",
                        "TRACKNUMBER=4",
                    ],
                ),
            ),
            (6, flac::picture(3, "image/png", &png(BRIGHT_COVER_BYTES))),
        ],
        55_125,
    )
}

pub fn loop_wav() -> Vec<u8> {
    wav::file(&[
        wav::format(2, 44_100, 16),
        wav::list(
            b"INFO",
            &[
                (b"INAM", b"Loop Track\0"),
                (b"IART", b"Cleo\0"),
                (b"IGNR", b"Techno\0"),
            ],
        ),
        wav::chunk(b"data", &vec![0; 176_400]),
    ])
}

pub fn pad_aiff() -> Vec<u8> {
    aiff::file(
        b"AIFF",
        &[
            aiff::common(2, 22_050, 16, 44_100, None),
            aiff::chunk(b"NAME", b"Pad"),
            aiff::chunk(b"AUTH", b"Dee"),
            aiff::chunk(
                b"ID3 ",
                &id3::tag(
                    4,
                    0,
                    &[id3::text_frame(
                        4,
                        b"TALB",
                        id3::Encoding::Utf8,
                        "Ambient Works",
                    )],
                    0,
                ),
            ),
            aiff::sound(22_050 * 4),
        ],
    )
}

pub fn lead_m4a() -> Vec<u8> {
    [
        mp4::file_type(),
        mp4::atom(b"mdat", &vec![0; 40_000]),
        mp4::container(
            b"moov",
            &[
                mp4::media_header(b"mvhd", 0, 1_000, 5_000),
                mp4::sound_track(44_100, 220_500),
                mp4::container(
                    b"udta",
                    &[mp4::meta(&[
                        mp4::text_item(b"\xa9nam", "Lead"),
                        mp4::text_item(b"\xa9ART", "Eve"),
                        mp4::text_item(b"\xa9alb", "Synths"),
                        mp4::item(b"gnre", 0, &19_u16.to_be_bytes()),
                        mp4::item(b"tmpo", 21, &130_u16.to_be_bytes()),
                        mp4::item(b"trkn", 0, &[0, 0, 0, 7, 0, 9, 0, 0]),
                        mp4::item(b"covr", 13, &jpeg(LEAD_COVER_BYTES)),
                    ])],
                ),
            ],
        ),
    ]
    .concat()
}
