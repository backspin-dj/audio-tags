// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! WAV: `RIFF` `WAVE` chunks (`fmt `, `data`, `LIST/INFO`, and `id3 `/`ID3 `).
#![deny(unsafe_code)]

use crate::{
    Pacer, ParsedTags, TagField, TagText, Window, duration_of, fourcc, id3, le_u16, le_u32,
    text_source,
};

const CHUNK_HEADER_LEN: u32 = 8;
const FMT_READ_LEN: u32 = 26;
const FORMAT_PCM: u16 = 1;
const FORMAT_IEEE_FLOAT: u16 = 3;
const FORMAT_EXTENSIBLE: u16 = 0xfffe;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SampleFormat {
    sample_rate: u32,
    byte_rate: u32,
    block_align: u16,
}

pub(crate) async fn read<W: Window>(
    window: &mut W,
    pace: &mut impl Pacer,
    tags: &mut ParsedTags,
) -> Result<(), W::Error> {
    let file_len = window.file_len();

    if file_len < 12 {
        return Ok(());
    }

    let header = window.bytes(0, 12).await?;

    if &header[..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return Ok(());
    }

    let form_end = 8 + le_u32(&header[4..8]).min(file_len - 8);

    if form_end < 12 {
        return Ok(());
    }

    let mut position = 12;
    let mut format = None;
    let mut data_len = None;

    loop {
        pace.step().await;

        if form_end - position < CHUNK_HEADER_LEN {
            break;
        }

        let chunk = window.bytes(position, CHUNK_HEADER_LEN as usize).await?;
        let id = fourcc(&chunk[..4]);
        let stated = le_u32(&chunk[4..8]);
        let body = position + CHUNK_HEADER_LEN;
        let end = body + stated.min(form_end - body);

        match &id {
            b"data" => {
                if stated == 0 || stated == u32::MAX {
                    break;
                }

                data_len = Some(end - body);
            }
            b"fmt " => format = read_format(window, body, end).await?,
            b"LIST" => read_info(window, pace, body, end, tags).await?,
            b"id3 " | b"ID3 " => {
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

    if let (Some(format), Some(data_len)) = (format, data_len) {
        let frames = u64::from(data_len / u32::from(format.block_align));

        tags.duration_us = duration_of(frames, format.sample_rate);
        tags.bitrate_kbps = u16::try_from(u64::from(format.byte_rate) * 8 / 1000)
            .ok()
            .filter(|kbps| *kbps > 0);
    }

    Ok(())
}

async fn read_format<W: Window>(
    window: &mut W,
    body: u32,
    end: u32,
) -> Result<Option<SampleFormat>, W::Error> {
    let len = (end - body).min(FMT_READ_LEN);

    if len < 16 {
        return Ok(None);
    }

    let fields = window.bytes(body, len as usize).await?;
    let tag = le_u16(&fields[0..2]);
    let channels = le_u16(&fields[2..4]);
    let sample_rate = le_u32(&fields[4..8]);
    let byte_rate = le_u32(&fields[8..12]);
    let block_align = le_u16(&fields[12..14]);
    let bits = le_u16(&fields[14..16]);
    let tag = match (tag, fields.get(24..26)) {
        (FORMAT_EXTENSIBLE, Some(sub_format)) => le_u16(sub_format),
        (tag, _) => tag,
    };
    let uncompressed = tag == FORMAT_PCM || tag == FORMAT_IEEE_FLOAT;
    let aligned = channels > 0
        && bits > 0
        && u32::from(block_align) == u32::from(channels) * u32::from(bits).div_ceil(8)
        && u64::from(byte_rate) == u64::from(sample_rate) * u64::from(block_align);

    Ok(
        (uncompressed && aligned && sample_rate > 0).then_some(SampleFormat {
            sample_rate,
            byte_rate,
            block_align,
        }),
    )
}

async fn read_info<W: Window>(
    window: &mut W,
    pace: &mut impl Pacer,
    body: u32,
    end: u32,
    tags: &mut ParsedTags,
) -> Result<(), W::Error> {
    debug_assert!(body <= end);

    if end - body < 4 || window.bytes(body, 4).await? != b"INFO" {
        return Ok(());
    }

    let mut position = body + 4;
    let mut text = TagText::new();

    loop {
        pace.step().await;

        if end - position < CHUNK_HEADER_LEN {
            return Ok(());
        }

        let chunk = window.bytes(position, CHUNK_HEADER_LEN as usize).await?;
        let id = fourcc(&chunk[..4]);
        let stated = le_u32(&chunk[4..8]);
        let text_start = position + CHUNK_HEADER_LEN;

        if stated > end - text_start {
            return Ok(());
        }

        let text_end = text_start + stated;
        let field = match &id {
            b"INAM" => Some(TagField::Title),
            b"IART" => Some(TagField::Artist),
            b"IPRD" => Some(TagField::Album),
            b"IGNR" => Some(TagField::Genre),
            b"ICRD" => Some(TagField::Year),
            b"ICMT" => Some(TagField::Comment),
            b"ITRK" | b"IPRT" => Some(TagField::TrackNumber),
            _ => None,
        };

        if let Some(field) = field {
            let stored = text_source(window, text_start, stated).await?;

            text.set_utf8_or_latin1(stored);
            tags.offer(field, &text);
        }

        let pad = stated & 1;

        if end - text_end < pad {
            return Ok(());
        }

        position = text_end + pad;
    }
}
