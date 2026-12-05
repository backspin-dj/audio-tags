// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! FLAC: optional leading ID3v2 tag, `STREAMINFO`, `VORBIS_COMMENT`, and `PICTURE` metadata blocks.
#![deny(unsafe_code)]

use crate::{
    Pacer, ParsedTags, TagField, TagText, Window, be_u32, duration_of, id3, kilobits_per_second,
    le_u32, sniff_picture, text_source,
};

const BLOCK_HEADER_LEN: u32 = 4;
const STREAMINFO_READ_LEN: usize = 18;
const MAX_KEY_LEN: usize = 12;

pub(crate) async fn read<W: Window>(
    window: &mut W,
    pace: &mut impl Pacer,
    tags: &mut ParsedTags,
) -> Result<(), W::Error> {
    let file_len = window.file_len();
    let start = id3::read_v2(window, pace, 0, file_len, tags)
        .await?
        .unwrap_or(0);

    if file_len - start < 4 || window.bytes(start, 4).await? != b"fLaC" {
        return Ok(());
    }

    let mut position = start + 4;
    let mut stream = None;
    let audio_start = loop {
        pace.step().await;

        if file_len - position < BLOCK_HEADER_LEN {
            break None;
        }

        let header = window.bytes(position, BLOCK_HEADER_LEN as usize).await?;
        let last = header[0] & 0x80 != 0;
        let kind = header[0] & 0x7f;
        let len = u32::from_be_bytes([0, header[1], header[2], header[3]]);
        let body = position + BLOCK_HEADER_LEN;

        if len > file_len - body {
            break None;
        }

        let end = body + len;

        match kind {
            0 => stream = stream.or(read_streaminfo(window, body, end).await?),
            4 => read_comments(window, pace, body, end, tags).await?,
            6 => read_picture(window, body, end, tags).await?,
            _ => {}
        }

        if last {
            break Some(end);
        }

        position = end;
    };

    if let Some((sample_rate, total_samples)) = stream {
        tags.duration_us = duration_of(total_samples, sample_rate);
        tags.bitrate_kbps =
            audio_start
                .zip(tags.duration_us)
                .and_then(|(audio_start, duration)| {
                    kilobits_per_second(file_len - audio_start, duration)
                });
    }

    Ok(())
}

async fn read_streaminfo<W: Window>(
    window: &mut W,
    body: u32,
    end: u32,
) -> Result<Option<(u32, u64)>, W::Error> {
    if (end - body) < STREAMINFO_READ_LEN as u32 {
        return Ok(None);
    }

    let info = window.bytes(body, STREAMINFO_READ_LEN).await?;
    // Bytes 10..18: 20-bit sample rate, 3-bit channels, 5-bit bps, 36-bit total samples.
    let sample_rate =
        (u32::from(info[10]) << 12) | (u32::from(info[11]) << 4) | (u32::from(info[12]) >> 4);
    let total_samples = (u64::from(info[13] & 0x0f) << 32) | u64::from(be_u32(&info[14..18]));

    Ok((sample_rate > 0).then_some((sample_rate, total_samples)))
}

async fn read_comments<W: Window>(
    window: &mut W,
    pace: &mut impl Pacer,
    body: u32,
    end: u32,
    tags: &mut ParsedTags,
) -> Result<(), W::Error> {
    let Some(vendor_end) = le_prefixed_end(window, body, end).await? else {
        return Ok(());
    };

    if end - vendor_end < 4 {
        return Ok(());
    }

    let count = le_u32(window.bytes(vendor_end, 4).await?);
    let mut position = vendor_end + 4;
    let mut text = TagText::new();

    for _ in 0..count {
        pace.step().await;

        let Some(comment_end) = le_prefixed_end(window, position, end).await? else {
            return Ok(());
        };
        let comment_start = position + 4;
        let comment = text_source(window, comment_start, comment_end - comment_start).await?;

        if let Some(equals) = comment
            .iter()
            .take(MAX_KEY_LEN)
            .position(|byte| *byte == b'=')
            && let Some(field) = comment_field(&comment[..equals])
        {
            text.set_utf8(&comment[equals + 1..]);
            tags.offer(field, &text);
        }

        position = comment_end;
    }

    Ok(())
}

async fn le_prefixed_end<W: Window>(
    window: &mut W,
    position: u32,
    end: u32,
) -> Result<Option<u32>, W::Error> {
    debug_assert!(position <= end);

    if end - position < 4 {
        return Ok(None);
    }

    let len = le_u32(window.bytes(position, 4).await?);
    let body = position + 4;

    Ok((len <= end - body).then(|| body + len))
}

fn comment_field(key: &[u8]) -> Option<TagField> {
    const FIELDS: [(&[u8], TagField); 13] = [
        (b"TITLE", TagField::Title),
        (b"ARTIST", TagField::Artist),
        (b"ALBUM", TagField::Album),
        (b"GENRE", TagField::Genre),
        (b"BPM", TagField::Bpm),
        (b"TEMPO", TagField::Bpm),
        (b"INITIALKEY", TagField::Key),
        (b"KEY", TagField::Key),
        (b"DATE", TagField::Year),
        (b"YEAR", TagField::Year),
        (b"TRACKNUMBER", TagField::TrackNumber),
        (b"COMMENT", TagField::Comment),
        (b"DESCRIPTION", TagField::Comment),
    ];

    FIELDS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, field)| *field)
}

async fn read_picture<W: Window>(
    window: &mut W,
    body: u32,
    end: u32,
    tags: &mut ParsedTags,
) -> Result<(), W::Error> {
    debug_assert!(body <= end);

    if end - body < 8 {
        return Ok(());
    }

    let head = window.bytes(body, 8).await?;
    let picture_type = be_u32(&head[..4]);
    let mime_len = be_u32(&head[4..8]);
    let mime_start = body + 8;

    if mime_len > end - mime_start {
        return Ok(());
    }

    let Some(description_end) = be_prefixed_end(window, mime_start + mime_len, end).await? else {
        return Ok(());
    };

    // Skip width, height, colour depth, colours used (16 bytes).
    if end - description_end < 16 {
        return Ok(());
    }

    let length_at = description_end + 16;
    let Some(image_end) = be_prefixed_end(window, length_at, end).await? else {
        return Ok(());
    };
    let image_start = length_at + 4;

    if let Some(picture) = sniff_picture(
        window,
        image_start,
        image_end - image_start,
        picture_type == 3,
    )
    .await?
    {
        tags.offer_picture(picture);
    }

    Ok(())
}

async fn be_prefixed_end<W: Window>(
    window: &mut W,
    position: u32,
    end: u32,
) -> Result<Option<u32>, W::Error> {
    debug_assert!(position <= end);

    if end - position < 4 {
        return Ok(None);
    }

    let len = be_u32(window.bytes(position, 4).await?);
    let body = position + 4;

    Ok((len <= end - body).then(|| body + len))
}
