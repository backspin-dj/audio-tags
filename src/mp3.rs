// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! MP3: ID3v2 front tag, ID3v1 trailer fallback, and MPEG frame sync / Xing / Info / VBRI / CBR duration & bitrate.

use crate::{Pacer, ParsedTags, Window, be_u32, duration_of, fourcc, id3, kilobits_per_second};

const MAX_SYNC_SEARCH: u32 = 16 * 1024;
const POSITIONS_PER_STEP: u32 = 256;
const RUN_FRAMES: u8 = 3;
const MISSES_ALLOWED: u8 = 10;
const VBR_PROBE_LEN: usize = 0x40;
const VBRI_OFFSET: usize = 0x24;

pub(crate) async fn read<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    tags: &mut ParsedTags,
) -> Result<(), Source::Error> {
    let file_len = window.file_len();
    let audio_start = id3::read_v2(window, pace, 0, file_len, tags)
        .await?
        .unwrap_or(0);
    let mut audio_end = file_len;

    if id3::read_v1(window, audio_start, tags).await? {
        audio_end -= id3::V1_LEN;
    }

    if audio_start >= audio_end {
        return Ok(());
    }

    let Some(run) = find_run(window, pace, audio_start, audio_end).await? else {
        return Ok(());
    };

    let audio_bytes = audio_end - run.offset;
    let frames = vbr_frame_count(window, &run, audio_bytes).await?;
    let header = run.header;

    let (duration_us, bitrate_kbps) = match frames {
        Some(frames) => {
            let duration_us = duration_of(
                u64::from(frames) * header.samples_per_frame(),
                header.sample_rate,
            );
            let bitrate_kbps =
                duration_us.and_then(|duration| kilobits_per_second(audio_bytes, duration));

            (duration_us, bitrate_kbps)
        }
        None if run.constant_bitrate => {
            let bits_per_second = u32::from(header.bitrate_kbps) * 1000;
            let duration_us = duration_of(u64::from(audio_bytes) * 8, bits_per_second);

            (duration_us, Some(header.bitrate_kbps))
        }
        None => (None, None),
    };

    tags.offer_stream(duration_us, bitrate_kbps);

    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameHeader {
    bytes: [u8; 4],
    version: MpegVersion,
    layer: MpegLayer,
    bitrate_kbps: u16,
    lowest_kbps: u16,
    sample_rate: u32,
    padded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MpegVersion {
    Mpeg1,
    Mpeg2,
    Mpeg25,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MpegLayer {
    Layer1,
    Layer2,
    Layer3,
}

const MPEG1_LAYER1_KBPS: [u16; 14] = [
    32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
];
const MPEG1_LAYER2_KBPS: [u16; 14] = [
    32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
];
const MPEG1_LAYER3_KBPS: [u16; 14] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const MPEG2_LAYER1_KBPS: [u16; 14] = [
    32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
];
const MPEG2_LAYER23_KBPS: [u16; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
const MPEG1_RATES: [u32; 3] = [44_100, 48_000, 32_000];
const MPEG2_RATES: [u32; 3] = [22_050, 24_000, 16_000];
const MPEG25_RATES: [u32; 3] = [11_025, 12_000, 8_000];

impl FrameHeader {
    fn parse(bytes: [u8; 4]) -> Option<Self> {
        let [byte0, byte1, byte2, _] = bytes;

        if byte0 != 0xff || byte1 & 0xe0 != 0xe0 {
            return None;
        }

        let version = match (byte1 >> 3) & 3 {
            3 => MpegVersion::Mpeg1,
            2 => MpegVersion::Mpeg2,
            0 => MpegVersion::Mpeg25,
            _ => return None,
        };
        let layer = match (byte1 >> 1) & 3 {
            3 => MpegLayer::Layer1,
            2 => MpegLayer::Layer2,
            1 => MpegLayer::Layer3,
            _ => return None,
        };
        let bitrates = match (version, layer) {
            (MpegVersion::Mpeg1, MpegLayer::Layer1) => &MPEG1_LAYER1_KBPS,
            (MpegVersion::Mpeg1, MpegLayer::Layer2) => &MPEG1_LAYER2_KBPS,
            (MpegVersion::Mpeg1, MpegLayer::Layer3) => &MPEG1_LAYER3_KBPS,
            (MpegVersion::Mpeg2 | MpegVersion::Mpeg25, MpegLayer::Layer1) => &MPEG2_LAYER1_KBPS,
            (MpegVersion::Mpeg2 | MpegVersion::Mpeg25, MpegLayer::Layer2 | MpegLayer::Layer3) => {
                &MPEG2_LAYER23_KBPS
            }
        };
        let rates = match version {
            MpegVersion::Mpeg1 => &MPEG1_RATES,
            MpegVersion::Mpeg2 => &MPEG2_RATES,
            MpegVersion::Mpeg25 => &MPEG25_RATES,
        };
        let bitrate_index = byte2 >> 4;
        let sample_rate_index = (byte2 >> 2) & 3;

        if !(1..=14).contains(&bitrate_index) || sample_rate_index == 3 {
            return None;
        }

        let bitrate_kbps = bitrates[usize::from(bitrate_index - 1)];
        let sample_rate = rates[usize::from(sample_rate_index)];

        Some(Self {
            bytes,
            version,
            layer,
            bitrate_kbps,
            lowest_kbps: bitrates[0],
            sample_rate,
            padded: byte2 & 2 != 0,
        })
    }

    fn frame_len(&self) -> u32 {
        self.frame_len_at(self.bitrate_kbps, self.padded)
    }

    fn shortest_frame_len(&self) -> u32 {
        self.frame_len_at(self.lowest_kbps, false)
    }

    fn frame_len_at(&self, kbps: u16, padded: bool) -> u32 {
        let bits_per_second = u32::from(kbps) * 1000;
        let padding = u32::from(padded);

        match (self.layer, self.version) {
            (MpegLayer::Layer1, _) => (12 * bits_per_second / self.sample_rate + padding) * 4,
            (MpegLayer::Layer2, _) | (MpegLayer::Layer3, MpegVersion::Mpeg1) => {
                144 * bits_per_second / self.sample_rate + padding
            }
            (MpegLayer::Layer3, MpegVersion::Mpeg2 | MpegVersion::Mpeg25) => {
                72 * bits_per_second / self.sample_rate + padding
            }
        }
    }

    fn samples_per_frame(&self) -> u64 {
        match (self.layer, self.version) {
            (MpegLayer::Layer1, _) => 384,
            (MpegLayer::Layer2, _) | (MpegLayer::Layer3, MpegVersion::Mpeg1) => 1152,
            (MpegLayer::Layer3, MpegVersion::Mpeg2 | MpegVersion::Mpeg25) => 576,
        }
    }

    fn follows(&self, reference: &Self) -> bool {
        self.bytes[0] == reference.bytes[0]
            && (self.bytes[1] ^ reference.bytes[1]) & 0xfe == 0
            && (self.bytes[2] ^ reference.bytes[2]) & 0x0c == 0
            && (self.bytes[3] ^ reference.bytes[3]) & 0x0f == 0
            && self.mono() == reference.mono()
    }

    fn mono(&self) -> bool {
        self.bytes[3] >> 6 == 3
    }

    fn has_crc(&self) -> bool {
        self.bytes[1] & 1 == 0
    }

    fn xing_offset(&self) -> usize {
        match (self.version, self.mono()) {
            (MpegVersion::Mpeg1, false) => 0x24,
            (MpegVersion::Mpeg1, true) | (MpegVersion::Mpeg2 | MpegVersion::Mpeg25, false) => 0x15,
            (MpegVersion::Mpeg2 | MpegVersion::Mpeg25, true) => 0x0d,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    offset: u32,
    header: FrameHeader,
    constant_bitrate: bool,
}

async fn find_run<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    start: u32,
    end: u32,
) -> Result<Option<Run>, Source::Error> {
    debug_assert!(start < end);

    let search_end = start + MAX_SYNC_SEARCH.min(end - start);
    let mut candidate = start;

    while candidate < search_end {
        if (candidate - start).is_multiple_of(POSITIONS_PER_STEP) {
            pace.step().await;
        }

        if let Some(run) = run_at(window, candidate, end).await? {
            return Ok(Some(run));
        }

        candidate += 1;
    }

    Ok(None)
}

async fn run_at<Source: Window>(
    window: &mut Source,
    candidate: u32,
    end: u32,
) -> Result<Option<Run>, Source::Error> {
    debug_assert!(candidate < end);

    let Some(first) = header_at(window, candidate, end).await? else {
        return Ok(None);
    };
    let fits = |position: u32, header: &FrameHeader| header.frame_len() <= end - position;

    if !fits(candidate, &first) {
        return Ok(None);
    }

    let mut position = candidate + first.frame_len();
    let mut matches = 1;
    let mut misses = 0;
    let mut constant_bitrate = true;

    while matches < RUN_FRAMES {
        match header_at(window, position, end).await? {
            Some(header) if header.follows(&first) && fits(position, &header) => {
                constant_bitrate &= header.bitrate_kbps == first.bitrate_kbps;
                matches += 1;
                position += header.frame_len();
            }
            Some(_) | None if misses < MISSES_ALLOWED && position < end => {
                misses += 1;
                position += 1;
            }
            Some(_) | None => return Ok(None),
        }
    }

    Ok(Some(Run {
        offset: candidate,
        header: first,
        constant_bitrate,
    }))
}

async fn header_at<Source: Window>(
    window: &mut Source,
    position: u32,
    end: u32,
) -> Result<Option<FrameHeader>, Source::Error> {
    debug_assert!(position <= end);

    if end - position < 4 {
        return Ok(None);
    }

    let bytes = window.bytes(position, 4).await?;

    Ok(FrameHeader::parse(fourcc(bytes)))
}

async fn vbr_frame_count<Source: Window>(
    window: &mut Source,
    run: &Run,
    audio_bytes: u32,
) -> Result<Option<u32>, Source::Error> {
    if run.header.layer != MpegLayer::Layer3 {
        return Ok(None);
    }

    let probe_len = VBR_PROBE_LEN.min(run.header.frame_len() as usize);
    let frame = window.bytes(run.offset, probe_len).await?;
    let marker_at = |offset: usize, marker: &[u8; 4]| frame.get(offset..offset + 4) == Some(marker);
    let field_at = |offset: usize| frame.get(offset..offset + 4).map(be_u32);

    let base = run.header.xing_offset();
    let offsets: &[usize] = if run.header.has_crc() {
        &[base + 2, base]
    } else {
        &[base]
    };
    let xing = offsets
        .iter()
        .copied()
        .find(|&offset| marker_at(offset, b"Xing") || marker_at(offset, b"Info"));

    let frames = match xing {
        Some(offset) => field_at(offset + 4)
            .filter(|flags| flags & 1 != 0)
            .and_then(|_| field_at(offset + 8)),
        None if marker_at(VBRI_OFFSET, b"VBRI") => field_at(VBRI_OFFSET + 14),
        None => None,
    };
    let shortest = u64::from(run.header.shortest_frame_len());

    Ok(frames
        .filter(|frames| *frames > 0 && u64::from(*frames) * shortest <= u64::from(audio_bytes)))
}
