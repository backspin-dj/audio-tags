// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! AIFF and AIFC: `FORM` chunks (`COMM` with 80-bit extended sample rate, `SSND`, `NAME`/`AUTH`/`ANNO`, `ID3 `).

use crate::{
    Pacer, ParsedTags, TagField, TagText, Window, be_u16, be_u32, be_u64, duration_of, fourcc, id3,
    kilobits_per_second, text_source,
};

const CHUNK_HEADER_LEN: u32 = 8;
const COMM_MIN_LEN: u32 = 18;
const AIFC_COMM_MIN_LEN: u32 = 22;
const UNCOMPRESSED: [&[u8; 4]; 7] = [
    b"NONE", b"sowt", b"twos", b"raw ", b"in24", b"in32", b"fl32",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Common {
    channels: u16,
    sample_frames: u32,
    sample_size: u16,
    sample_rate: u32,
    uncompressed: bool,
}

pub(crate) async fn read<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    tags: &mut ParsedTags,
) -> Result<(), Source::Error> {
    let file_len = window.file_len();

    if file_len < 12 {
        return Ok(());
    }

    let header = window.bytes(0, 12).await?;
    let compressed_form = match &header[8..12] {
        b"AIFF" => false,
        b"AIFC" => true,
        _ => return Ok(()),
    };

    if &header[..4] != b"FORM" {
        return Ok(());
    }

    let form_end = 8 + be_u32(&header[4..8]).min(file_len - 8);

    if form_end < 12 {
        return Ok(());
    }

    let mut position = 12;
    let mut common = None;
    let mut sound_bytes = None;
    let mut text = TagText::new();

    loop {
        pace.step().await;

        if form_end - position < CHUNK_HEADER_LEN {
            break;
        }

        let chunk = window.bytes(position, CHUNK_HEADER_LEN as usize).await?;
        let id = fourcc(&chunk[..4]);
        let stated = be_u32(&chunk[4..8]);
        let body = position + CHUNK_HEADER_LEN;
        let end = body + stated.min(form_end - body);

        match &id {
            b"COMM" if common.is_none() => {
                common = read_common(window, body, end, compressed_form).await?;
            }
            b"SSND" if sound_bytes.is_none() && end - body >= 8 => {
                let offset = be_u32(window.bytes(body, 4).await?);

                sound_bytes = Some((end - body - 8).saturating_sub(offset));
            }
            b"NAME" | b"AUTH" | b"ANNO" => {
                let stored = text_source(window, body, end - body).await?;
                let field = match &id {
                    b"NAME" => TagField::Title,
                    b"AUTH" => TagField::Artist,
                    _ => TagField::Comment,
                };

                text.set_mac_roman(stored);
                tags.offer(field, &text);
            }
            b"ID3 " | b"id3 " => {
                id3::read_v2(window, pace, body, end, tags).await?;
            }
            _ => {}
        }

        let pad = stated & 1;

        if form_end - end < pad {
            break;
        }

        position = end + pad;
    }

    if let Some(common) = common {
        apply_stream(common, sound_bytes, tags);
    }

    Ok(())
}

fn apply_stream(common: Common, sound_bytes: Option<u32>, tags: &mut ParsedTags) {
    let (duration_us, bitrate_kbps) = if common.uncompressed {
        let frame_bytes = u32::from(common.channels) * u32::from(common.sample_size).div_ceil(8);
        let frames = match sound_bytes {
            Some(bytes) => common.sample_frames.min(bytes / frame_bytes),
            None => common.sample_frames,
        };
        let duration_us = duration_of(u64::from(frames), common.sample_rate);
        let bitrate_kbps =
            u16::try_from(u64::from(common.sample_rate) * u64::from(frame_bytes) * 8 / 1000)
                .ok()
                .filter(|kbps| *kbps > 0);

        (duration_us, bitrate_kbps)
    } else {
        let duration_us = duration_of(u64::from(common.sample_frames), common.sample_rate);
        let bitrate_kbps = sound_bytes
            .zip(duration_us)
            .and_then(|(bytes, duration)| kilobits_per_second(bytes, duration));

        (duration_us, bitrate_kbps)
    };

    tags.offer_stream(duration_us, bitrate_kbps);
}

async fn read_common<Source: Window>(
    window: &mut Source,
    body: u32,
    end: u32,
    compressed_form: bool,
) -> Result<Option<Common>, Source::Error> {
    let min_len = if compressed_form {
        AIFC_COMM_MIN_LEN
    } else {
        COMM_MIN_LEN
    };

    if end - body < min_len {
        return Ok(None);
    }

    let fields = window.bytes(body, min_len as usize).await?;
    let channels = be_u16(&fields[0..2]);
    let sample_frames = be_u32(&fields[2..6]);
    let sample_size = be_u16(&fields[6..8]);
    let Some(sample_rate) = extended_rate(&fields[8..18]) else {
        return Ok(None);
    };

    let uncompressed = !compressed_form
        || UNCOMPRESSED
            .iter()
            .any(|kind| kind.as_slice() == &fields[18..22]);

    if channels == 0 || (uncompressed && sample_size == 0) {
        return Ok(None);
    }

    Ok(Some(Common {
        channels,
        sample_frames,
        sample_size,
        sample_rate,
        uncompressed,
    }))
}

/// Decodes a positive integer sample rate from an 80-bit IEEE extended float (10 bytes).
fn extended_rate(bytes: &[u8]) -> Option<u32> {
    let sign_and_exponent = be_u16(&bytes[0..2]);
    let mantissa = be_u64(&bytes[2..10]);
    let exponent = sign_and_exponent & 0x7fff;

    if sign_and_exponent & 0x8000 != 0 || exponent == 0x7fff || mantissa == 0 {
        return None;
    }

    let power = i32::from(exponent) - 16_383;

    if !(0..32).contains(&power) {
        return None;
    }

    let value = (mantissa >> (63 - power)) as u32;

    (value > 0).then_some(value)
}
