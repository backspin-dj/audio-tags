// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! ID3 tags: ID3v2.2/v2.3/v2.4 at a file's front or inside a WAV/AIFF chunk, and MP3 ID3v1/1.1 trailers.

use crate::{
    MAX_TEXT_SOURCE_BYTES, Pacer, ParsedTags, TagField, TagText, Window, be_u32, fourcc,
    id3v1_genre, sniff_picture, text_source,
};

const HEADER_LEN: u32 = 10;
pub(crate) const V1_LEN: u32 = 128;
const MAX_PICTURE_HEADER_BYTES: u32 = 1024;
const UNSYNC_CHUNK_BYTES: usize = 1_024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Version {
    V22,
    V23,
    V24,
}

impl Version {
    fn of(major: u8) -> Option<Self> {
        match major {
            2 => Some(Self::V22),
            3 => Some(Self::V23),
            4 => Some(Self::V24),
            _ => None,
        }
    }

    fn frame_header_len(self) -> usize {
        match self {
            Self::V22 => 6,
            Self::V23 | Self::V24 => 10,
        }
    }

    fn id_len(self) -> usize {
        match self {
            Self::V22 => 3,
            Self::V23 | Self::V24 => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextFrameKind {
    Field(TagField),
    Genre,
    Comment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameKind {
    Text(TextFrameKind),
    Picture,
}

impl FrameKind {
    fn of(id: &[u8]) -> Option<Self> {
        Some(match id {
            b"TIT2" | b"TT2" => Self::Text(TextFrameKind::Field(TagField::Title)),
            b"TPE1" | b"TP1" => Self::Text(TextFrameKind::Field(TagField::Artist)),
            b"TALB" | b"TAL" => Self::Text(TextFrameKind::Field(TagField::Album)),
            b"TCON" | b"TCO" => Self::Text(TextFrameKind::Genre),
            b"TBPM" | b"TBP" => Self::Text(TextFrameKind::Field(TagField::Bpm)),
            b"TKEY" | b"TKE" => Self::Text(TextFrameKind::Field(TagField::Key)),
            b"TDRC" | b"TYER" | b"TYE" => Self::Text(TextFrameKind::Field(TagField::Year)),
            b"TRCK" | b"TRK" => Self::Text(TextFrameKind::Field(TagField::TrackNumber)),
            b"COMM" | b"COM" => Self::Text(TextFrameKind::Comment),
            b"APIC" | b"PIC" => Self::Picture,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameFlags {
    skipped: bool,
    extra_len: u32,
    unsynchronised: bool,
}

impl FrameFlags {
    fn of(version: Version, byte: u8) -> Self {
        match version {
            Version::V22 => Self {
                skipped: false,
                extra_len: 0,
                unsynchronised: false,
            },
            Version::V23 => Self {
                skipped: byte & 0xc0 != 0,
                extra_len: u32::from(byte & 0x20 != 0),
                unsynchronised: false,
            },
            Version::V24 => Self {
                skipped: byte & 0x0c != 0,
                extra_len: u32::from(byte & 0x40 != 0) + 4 * u32::from(byte & 0x01 != 0),
                unsynchronised: byte & 0x02 != 0,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Tag {
    version: Version,
    unsynchronised: bool,
    frames_end: u32,
}

impl Tag {
    /// v2.2/v2.3 tag-wide unsynchronisation applies to headers and sizes too; v2.4 only applies to frame bodies.
    fn structure_unsynchronised(&self) -> bool {
        self.unsynchronised && self.version != Version::V24
    }
}

pub(crate) async fn read_v2<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    start: u32,
    bound_end: u32,
    tags: &mut ParsedTags,
) -> Result<Option<u32>, Source::Error> {
    debug_assert!(start <= bound_end && bound_end <= window.file_len());

    if bound_end - start < HEADER_LEN {
        return Ok(None);
    }

    let header = window.bytes(start, HEADER_LEN as usize).await?;
    let [b'I', b'D', b'3', major, revision, flags, s0, s1, s2, s3] = *header else {
        return Ok(None);
    };
    let Some(version) = Version::of(major) else {
        return Ok(None);
    };

    if revision == 0xff {
        return Ok(None);
    }

    let Some(size) = parse_syncsafe([s0, s1, s2, s3]) else {
        return Ok(None);
    };

    let footer = if version == Version::V24 && flags & 0x10 != 0 {
        HEADER_LEN
    } else {
        0
    };
    let frames_start = start + HEADER_LEN;
    let frames_end = frames_start + size.min(bound_end - frames_start);
    let data_end = frames_end + footer.min(bound_end - frames_end);
    let tag = Tag {
        version,
        unsynchronised: flags & 0x80 != 0,
        frames_end,
    };

    if version == Version::V22 && flags & 0x40 != 0 {
        return Ok(Some(data_end));
    }

    let mut position = frames_start;

    if version != Version::V22 && flags & 0x40 != 0 {
        let mut size_bytes = [0_u8; 4];
        let Some(size_end) = read_structure(window, pace, tag, position, &mut size_bytes).await?
        else {
            return Ok(Some(data_end));
        };

        // v2.3 extended header size excludes its 4 size bytes (min 6); v2.4 includes them (min 6).
        let skipped = match version {
            Version::V23 => {
                let ext_size = u32::from_be_bytes(size_bytes);

                if ext_size < 6 {
                    None
                } else {
                    skip_structure(window, pace, tag, size_end, ext_size).await?
                }
            }
            Version::V24 => parse_syncsafe(size_bytes)
                .filter(|&ext_size| ext_size >= 6 && ext_size <= tag.frames_end - position)
                .map(|ext_size| position + ext_size),
            Version::V22 => unreachable!("V22 excluded above"),
        };

        let Some(skipped) = skipped else {
            return Ok(Some(data_end));
        };

        position = skipped;
    }

    read_frames(window, pace, tag, position, tags).await?;

    Ok(Some(data_end))
}

pub(crate) async fn read_v1<Source: Window>(
    window: &mut Source,
    min_start: u32,
    tags: &mut ParsedTags,
) -> Result<bool, Source::Error> {
    let file_len = window.file_len();
    debug_assert!(min_start <= file_len);

    if file_len - min_start < V1_LEN {
        return Ok(false);
    }

    let trailer = window.bytes(file_len - V1_LEN, V1_LEN as usize).await?;

    if !trailer.starts_with(b"TAG") {
        return Ok(false);
    }

    let mut text = TagText::new();

    for (field, range) in [
        (TagField::Title, 3..33),
        (TagField::Artist, 33..63),
        (TagField::Album, 63..93),
        (TagField::Year, 93..97),
    ] {
        text.set_latin1(&trailer[range]);
        tags.offer(field, &text);
    }

    let comment = &trailer[97..127];
    let (comment, track) = match comment {
        [text @ .., 0, track] if *track != 0 => (text, Some(*track)),
        _ => (comment, None),
    };

    text.set_latin1(comment);
    tags.offer(TagField::Comment, &text);

    if let Some(track) = track {
        tags.track_number = tags.track_number.or(Some(u16::from(track)));
    }

    if let Some(genre) = id3v1_genre(trailer[127]) {
        text.set_latin1(genre.as_bytes());
        tags.offer(TagField::Genre, &text);
    }

    Ok(true)
}

async fn read_frames<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    tag: Tag,
    mut position: u32,
    tags: &mut ParsedTags,
) -> Result<(), Source::Error> {
    let header_len = tag.version.frame_header_len();
    let id_len = tag.version.id_len();

    loop {
        pace.step().await;

        let mut copied = [0_u8; 10];
        let header = &mut copied[..header_len];
        let Some(header_end) = read_structure(window, pace, tag, position, header).await? else {
            return Ok(());
        };

        let header = &*header;
        let id = &header[..id_len];

        if !is_frame_id(id) {
            return Ok(());
        }

        let (size, flags) = match tag.version {
            Version::V22 => (u32::from_be_bytes([0, header[3], header[4], header[5]]), 0),
            Version::V23 => (be_u32(&header[4..8]), header[9]),
            Version::V24 => (
                v24_frame_size(window, header_end, tag.frames_end, fourcc(&header[4..8])).await?,
                header[9],
            ),
        };

        let Some(body_end) = skip_structure(window, pace, tag, header_end, size).await? else {
            return Ok(());
        };
        let flags = FrameFlags::of(tag.version, flags);

        if let Some(kind) = FrameKind::of(id)
            && !flags.skipped
            && flags.extra_len <= size
        {
            let body_start = if flags.extra_len == 0 {
                header_end
            } else {
                skip_structure(window, pace, tag, header_end, flags.extra_len)
                    .await?
                    .expect("extra_len <= size fits within body_end")
            };
            let unsynchronised = tag.unsynchronised || flags.unsynchronised;

            match kind {
                FrameKind::Picture => {
                    if !unsynchronised {
                        read_picture(window, tag.version, body_start, body_end, tags).await?;
                    }
                }
                FrameKind::Text(text_kind) => {
                    let stored = text_source(window, body_start, body_end - body_start).await?;

                    decode_text_frame(stored, text_kind, unsynchronised, tags);
                }
            }
        }

        position = body_end;
    }
}

async fn read_structure<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    tag: Tag,
    position: u32,
    out: &mut [u8],
) -> Result<Option<u32>, Source::Error> {
    debug_assert!(position <= tag.frames_end);

    if tag.structure_unsynchronised() {
        return read_unsynchronised(window, pace, position, tag.frames_end, Some(out), 0).await;
    }

    let len = out.len() as u32;

    if tag.frames_end - position < len {
        return Ok(None);
    }

    out.copy_from_slice(window.bytes(position, out.len()).await?);

    Ok(Some(position + len))
}

async fn skip_structure<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    tag: Tag,
    position: u32,
    count: u32,
) -> Result<Option<u32>, Source::Error> {
    debug_assert!(position <= tag.frames_end);

    if tag.structure_unsynchronised() {
        return read_unsynchronised(window, pace, position, tag.frames_end, None, count).await;
    }

    Ok((count <= tag.frames_end - position).then(|| position + count))
}

async fn read_unsynchronised<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    mut position: u32,
    end: u32,
    mut out: Option<&mut [u8]>,
    skip: u32,
) -> Result<Option<u32>, Source::Error> {
    debug_assert!(position <= end);

    let wanted = out.as_ref().map_or(skip as usize, |out| out.len());
    let mut decoded = 0;
    let mut after_ff = false;

    while decoded < wanted {
        if position == end {
            return Ok(None);
        }

        pace.step().await;

        let max = ((end - position) as usize).min(UNSYNC_CHUNK_BYTES);
        let held = window.bytes_from(position, 1, max).await?;

        for &byte in held {
            if decoded == wanted {
                break;
            }

            position += 1;

            if after_ff && byte == 0 {
                after_ff = false;
                continue;
            }

            if let Some(out) = out.as_deref_mut() {
                out[decoded] = byte;
            }

            decoded += 1;
            after_ff = byte == 0xff;
        }
    }

    if after_ff && position < end && window.bytes(position, 1).await?[0] == 0 {
        position += 1;
    }

    Ok(Some(position))
}

/// v2.4 frame size: syncsafe unless only plain big-endian lands on a frame/padding/end (iTunes quirk).
async fn v24_frame_size<Source: Window>(
    window: &mut Source,
    body_start: u32,
    frames_end: u32,
    bytes: [u8; 4],
) -> Result<u32, Source::Error> {
    let plain = u32::from_be_bytes(bytes);
    let Some(synced) = parse_syncsafe(bytes) else {
        return Ok(plain);
    };

    if synced == plain {
        return Ok(synced);
    }

    if !frame_lands(window, body_start, synced, frames_end).await?
        && frame_lands(window, body_start, plain, frames_end).await?
    {
        return Ok(plain);
    }

    Ok(synced)
}

async fn frame_lands<Source: Window>(
    window: &mut Source,
    body_start: u32,
    size: u32,
    frames_end: u32,
) -> Result<bool, Source::Error> {
    debug_assert!(body_start <= frames_end);

    let remaining = frames_end - body_start;

    if size == remaining {
        return Ok(true);
    }

    if size > remaining {
        return Ok(false);
    }

    let tail = remaining - size;

    if tail < 10 {
        let pad = window.bytes(body_start + size, tail as usize).await?;

        return Ok(pad.iter().all(|byte| *byte == 0));
    }

    let header = window.bytes(body_start + size, 10).await?;
    let id = &header[..4];

    if id == [0, 0, 0, 0] {
        return Ok(true);
    }

    if !is_frame_id(id) || header[8] & 0x8f != 0 || header[9] & 0xb0 != 0 {
        return Ok(false);
    }

    let size_bytes = fourcc(&header[4..8]);
    let next_size = parse_syncsafe(size_bytes).unwrap_or_else(|| u32::from_be_bytes(size_bytes));

    Ok((1..=tail - 10).contains(&next_size))
}

fn decode_text_frame(
    stored: &[u8],
    kind: TextFrameKind,
    unsynchronised: bool,
    tags: &mut ParsedTags,
) {
    let mut synced = [0_u8; MAX_TEXT_SOURCE_BYTES];
    let body = if unsynchronised {
        let len = resynchronise(stored, &mut synced);

        &synced[..len]
    } else {
        stored
    };

    let Some((&encoding, rest)) = body.split_first() else {
        return;
    };
    let mut text = TagText::new();

    match kind {
        TextFrameKind::Field(field) => {
            decode(encoding, rest, &mut text);
            tags.offer(field, &text);
        }
        TextFrameKind::Genre => {
            decode(encoding, rest, &mut text);
            offer_genre(&text, tags);
        }
        TextFrameKind::Comment => {
            // Three bytes of language, then a description: only an empty description is the track comment.
            let Some(described) = rest.get(3..) else {
                return;
            };
            let Some(value_start) = terminator_end(encoding, described) else {
                return;
            };

            // An empty UTF-16 description is often just its BOM.
            let description = &described[..value_start - terminator_width(encoding)];

            if matches!(description, [] | [0xff, 0xfe] | [0xfe, 0xff]) {
                decode(encoding, &described[value_start..], &mut text);
                tags.offer(TagField::Comment, &text);
            }
        }
    }
}

fn offer_genre(text: &TagText, tags: &mut ParsedTags) {
    let value = text.as_str();
    let (number, refinement) = match value.strip_prefix('(') {
        Some(rest) => match rest.split_once(')') {
            Some((number, refinement)) => (number, refinement),
            None => ("", value),
        },
        None => (value, ""),
    };

    let named = (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| number.parse::<u8>().ok().and_then(id3v1_genre))
        .flatten();
    let mut resolved = TagText::new();

    match (named, refinement.trim()) {
        (Some(genre), "") => resolved.set_utf8(genre.as_bytes()),
        (Some(_), refinement) => resolved.set_utf8(refinement.as_bytes()),
        (None, _) => resolved = *text,
    }

    tags.offer(TagField::Genre, &resolved);
}

async fn read_picture<Source: Window>(
    window: &mut Source,
    version: Version,
    start: u32,
    end: u32,
    tags: &mut ParsedTags,
) -> Result<(), Source::Error> {
    let header_len = (end - start).min(MAX_PICTURE_HEADER_BYTES) as usize;
    let header = window.bytes(start, header_len).await?;
    let Some((picture_type, image_offset)) = picture_fields(header, version) else {
        return Ok(());
    };

    let image_start = start + image_offset;
    let image_len = end - image_start;

    if let Some(picture) = sniff_picture(window, image_start, image_len, picture_type == 3).await? {
        tags.offer_picture(picture);
    }

    Ok(())
}

fn picture_fields(header: &[u8], version: Version) -> Option<(u8, u32)> {
    let (&encoding, rest) = header.split_first()?;
    let after_format = match version {
        Version::V22 => 1 + 3,
        Version::V23 | Version::V24 => {
            let mime_len = rest.iter().position(|byte| *byte == 0)?;

            if &rest[..mime_len] == b"-->" {
                return None;
            }

            1 + mime_len + 1
        }
    };

    let picture_type = *header.get(after_format)?;
    let description = header.get(after_format + 1..)?;
    let image_offset = after_format + 1 + terminator_end(encoding, description)?;

    Some((picture_type, image_offset as u32))
}

fn terminator_width(encoding: u8) -> usize {
    match encoding {
        1 | 2 => 2,
        _ => 1,
    }
}

fn terminator_end(encoding: u8, bytes: &[u8]) -> Option<usize> {
    match terminator_width(encoding) {
        2 => bytes
            .as_chunks::<2>()
            .0
            .iter()
            .position(|pair| *pair == [0, 0])
            .map(|pair| pair * 2 + 2),
        _ => bytes.iter().position(|byte| *byte == 0).map(|at| at + 1),
    }
}

fn decode(encoding: u8, bytes: &[u8], text: &mut TagText) {
    match encoding {
        0 => text.set_latin1(bytes),
        1 => match bytes {
            [0xff, 0xfe, rest @ ..] => text.set_utf16(rest, false),
            [0xfe, 0xff, rest @ ..] => text.set_utf16(rest, true),
            rest => text.set_utf16(rest, false),
        },
        2 => text.set_utf16(bytes, true),
        3 => text.set_utf8(bytes),
        _ => text.clear(),
    }
}

fn resynchronise(stored: &[u8], synced: &mut [u8]) -> usize {
    debug_assert!(stored.len() <= synced.len());

    let mut len = 0;
    let mut after_ff = false;

    for &byte in stored {
        if after_ff && byte == 0 {
            after_ff = false;
            continue;
        }

        synced[len] = byte;
        len += 1;
        after_ff = byte == 0xff;
    }

    len
}

fn is_frame_id(id: &[u8]) -> bool {
    id.iter()
        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

fn parse_syncsafe(bytes: [u8; 4]) -> Option<u32> {
    if bytes.iter().any(|byte| byte & 0x80 != 0) {
        return None;
    }

    Some(
        bytes
            .iter()
            .fold(0, |value, byte| (value << 7) | u32::from(*byte)),
    )
}
