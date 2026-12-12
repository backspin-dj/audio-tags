// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! MP4 and M4A: atom tree walk for `mvhd`/`mdhd` duration, `ilst` metadata, freeform `----` tags, and `covr`.

use crate::{
    Pacer, ParsedTags, TagField, TagText, Window, be_u16, be_u32, be_u64, duration_of, fourcc,
    id3v1_genre, sniff_picture, text_source,
};

const MAX_DEPTH: usize = 6;

const MOOV: &[u8; 4] = b"moov";
const MVHD: &[u8; 4] = b"mvhd";
const TRAK: &[u8; 4] = b"trak";
const MDIA: &[u8; 4] = b"mdia";
const MDHD: &[u8; 4] = b"mdhd";
const HDLR: &[u8; 4] = b"hdlr";
const UDTA: &[u8; 4] = b"udta";
const META: &[u8; 4] = b"meta";
const ILST: &[u8; 4] = b"ilst";
const DATA: &[u8; 4] = b"data";
const NAME: &[u8; 4] = b"name";
const FREEFORM: &[u8; 4] = b"----";
const TITLE: &[u8; 4] = b"\xa9nam";
const ARTIST: &[u8; 4] = b"\xa9ART";
const ALBUM: &[u8; 4] = b"\xa9alb";
const GENRE: &[u8; 4] = b"\xa9gen";
const YEAR: &[u8; 4] = b"\xa9day";
const COMMENT: &[u8; 4] = b"\xa9cmt";
const GENRE_NUMBER: &[u8; 4] = b"gnre";
const TEMPO: &[u8; 4] = b"tmpo";
const TRACK_NUMBER: &[u8; 4] = b"trkn";
const COVER: &[u8; 4] = b"covr";

const DATA_PREFIX_LEN: u32 = 8;
const UTF16_TEXT: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    File,
    Movie,
    Track,
    Media,
    UserData,
    Meta,
    ItemList,
    Item([u8; 4]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Level {
    scope: Scope,
    end: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MediaFindings {
    sound: Option<bool>,
    duration_us: Option<u64>,
}

pub(crate) async fn read<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    tags: &mut ParsedTags,
) -> Result<(), Source::Error> {
    let file_len = window.file_len();
    let mut levels = [Level {
        scope: Scope::File,
        end: file_len,
    }; MAX_DEPTH];
    let mut depth = 1;
    let mut position = 0;
    let mut movie = None;
    let mut media = MediaFindings::default();
    let mut sound = None;
    let mut freeform = None;

    loop {
        pace.step().await;

        let level = levels[depth - 1];

        if level.end - position < 8 {
            if depth == 1 {
                break;
            }

            if level.scope == Scope::Media && media.sound == Some(true) && sound.is_none() {
                sound = media.duration_us;
            }

            depth -= 1;
            position = level.end;
            continue;
        }

        let Some(atom) = atom_at(window, position, level, depth == 1).await? else {
            position = level.end;
            continue;
        };

        let child = match (level.scope, atom.kind) {
            (Scope::File, kind) if is(&kind, MOOV) => Some((Scope::Movie, atom.body)),
            (Scope::Movie, kind) if is(&kind, TRAK) => Some((Scope::Track, atom.body)),
            (Scope::Movie, kind) if is(&kind, UDTA) => Some((Scope::UserData, atom.body)),
            (Scope::Movie | Scope::UserData, kind) if is(&kind, META) => {
                meta_children(window, atom.body, atom.end)
                    .await?
                    .map(|children| (Scope::Meta, children))
            }
            (Scope::Track, kind) if is(&kind, MDIA) => {
                media = MediaFindings::default();
                Some((Scope::Media, atom.body))
            }
            (Scope::Meta, kind) if is(&kind, ILST) => Some((Scope::ItemList, atom.body)),
            (Scope::ItemList, kind) => {
                freeform = None;
                Some((Scope::Item(kind), atom.body))
            }
            (Scope::Movie, kind) if is(&kind, MVHD) => {
                if movie.is_none() {
                    movie = timing(window, atom.body, atom.end).await?;
                }

                None
            }
            (Scope::Media, kind) if is(&kind, MDHD) => {
                if media.duration_us.is_none() {
                    media.duration_us = timing(window, atom.body, atom.end).await?;
                }

                None
            }
            (Scope::Media, kind) if is(&kind, HDLR) => {
                if media.sound.is_none() && atom.body_len() >= 12 {
                    media.sound = Some(window.bytes(atom.body + 8, 4).await? == b"soun");
                }

                None
            }
            (Scope::Item(item), kind) if is(&item, FREEFORM) && is(&kind, NAME) => {
                freeform = freeform_field(window, atom.body, atom.end).await?;
                None
            }
            (Scope::Item(item), kind) if is(&kind, DATA) => {
                read_item(window, item, freeform, atom.body, atom.end, tags).await?;
                None
            }
            (
                Scope::File
                | Scope::Movie
                | Scope::Track
                | Scope::Media
                | Scope::UserData
                | Scope::Meta
                | Scope::Item(_),
                _,
            ) => None,
        };

        match child {
            Some((scope, children)) => {
                debug_assert!(depth < MAX_DEPTH);

                levels[depth] = Level {
                    scope,
                    end: atom.end,
                };
                depth += 1;
                position = children;
            }
            None => position = atom.end,
        }
    }

    tags.offer_stream(sound.or(movie), None);

    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Atom {
    kind: [u8; 4],
    body: u32,
    end: u32,
}

impl Atom {
    fn body_len(&self) -> u32 {
        self.end - self.body
    }
}

async fn atom_at<Source: Window>(
    window: &mut Source,
    position: u32,
    level: Level,
    top_level: bool,
) -> Result<Option<Atom>, Source::Error> {
    debug_assert!(level.end - position >= 8);

    let header = window.bytes(position, 8).await?;
    let size = be_u32(&header[..4]);
    let kind = fourcc(&header[4..8]);
    let remaining = level.end - position;

    let (header_len, size) = match size {
        0 if top_level => (8, remaining),
        0 => return Ok(None),
        1 => {
            if remaining < 16 {
                return Ok(None);
            }

            let large = be_u64(window.bytes(position + 8, 8).await?);

            if large > u64::from(remaining) {
                return Ok(None);
            }

            (16, large as u32)
        }
        size if size <= remaining => (8, size),
        _ => return Ok(None),
    };

    if size < header_len {
        return Ok(None);
    }

    Ok(Some(Atom {
        kind,
        body: position + header_len,
        end: position + size,
    }))
}

fn is(kind: &[u8; 4], wanted: &[u8; 4]) -> bool {
    kind.eq_ignore_ascii_case(wanted)
}

/// QuickTime `meta` omits the 4-byte version/flags header and starts directly with a `hdlr` child.
async fn meta_children<Source: Window>(
    window: &mut Source,
    body: u32,
    end: u32,
) -> Result<Option<u32>, Source::Error> {
    let len = end - body;

    if len < 4 {
        return Ok(None);
    }

    if len >= 8 {
        let kind = fourcc(window.bytes(body + 4, 4).await?);

        if is(&kind, HDLR) {
            return Ok(Some(body));
        }
    }

    Ok(Some(body + 4))
}

async fn timing<Source: Window>(
    window: &mut Source,
    body: u32,
    end: u32,
) -> Result<Option<u64>, Source::Error> {
    let len = end - body;

    if len < 20 {
        return Ok(None);
    }

    let version = window.bytes(body, 1).await?[0];
    let (timescale, duration) = match version {
        0 => {
            let fields = window.bytes(body + 12, 8).await?;
            let duration = be_u32(&fields[4..8]);

            (
                be_u32(&fields[..4]),
                (duration != u32::MAX).then_some(u64::from(duration)),
            )
        }
        1 if len >= 32 => {
            let fields = window.bytes(body + 20, 12).await?;
            let duration = be_u64(&fields[4..12]);

            (
                be_u32(&fields[..4]),
                (duration != u64::MAX).then_some(duration),
            )
        }
        _ => return Ok(None),
    };

    if timescale == 0 {
        return Ok(None);
    }

    Ok(duration.and_then(|units| duration_of(units, timescale)))
}

async fn freeform_field<Source: Window>(
    window: &mut Source,
    body: u32,
    end: u32,
) -> Result<Option<TagField>, Source::Error> {
    let len = end - body;

    if !(4..=20).contains(&len) {
        return Ok(None);
    }

    let name = window.bytes(body + 4, (len - 4) as usize).await?;

    Ok(
        if name.eq_ignore_ascii_case(b"initialkey") || name.eq_ignore_ascii_case(b"KEY") {
            Some(TagField::Key)
        } else if name.eq_ignore_ascii_case(b"BPM") {
            Some(TagField::Bpm)
        } else {
            None
        },
    )
}

async fn read_item<Source: Window>(
    window: &mut Source,
    item: [u8; 4],
    freeform: Option<TagField>,
    body: u32,
    end: u32,
    tags: &mut ParsedTags,
) -> Result<(), Source::Error> {
    if end - body < DATA_PREFIX_LEN {
        return Ok(());
    }

    let payload_len = end - body - DATA_PREFIX_LEN;
    let data_type = be_u32(window.bytes(body, 4).await?) & 0x00ff_ffff;
    let payload = body + DATA_PREFIX_LEN;
    let text_field = [
        (TITLE, TagField::Title),
        (ARTIST, TagField::Artist),
        (ALBUM, TagField::Album),
        (GENRE, TagField::Genre),
        (YEAR, TagField::Year),
        (COMMENT, TagField::Comment),
    ]
    .iter()
    .find(|(kind, _)| is(&item, kind))
    .map(|(_, field)| *field)
    .or(if is(&item, FREEFORM) { freeform } else { None });
    let mut text = TagText::new();

    if let Some(field) = text_field {
        let stored = text_source(window, payload, payload_len).await?;

        if data_type == UTF16_TEXT {
            text.set_utf16(stored, true);
        } else {
            text.set_utf8(stored);
        }

        tags.offer(field, &text);
    } else if is(&item, COVER) {
        if let Some(picture) = sniff_picture(window, payload, payload_len, true).await? {
            tags.offer_picture(picture);
        }
    } else if is(&item, GENRE_NUMBER) && payload_len >= 2 {
        let number = be_u16(window.bytes(payload, 2).await?);

        if (1..=255).contains(&number)
            && let Some(genre) = id3v1_genre((number - 1) as u8)
        {
            text.set_utf8(genre.as_bytes());
            tags.offer(TagField::Genre, &text);
        }
    } else if is(&item, TEMPO) && payload_len >= 1 {
        let stored = window.bytes(payload, payload_len.min(2) as usize).await?;
        let tempo = if stored.len() == 2 {
            be_u16(stored)
        } else {
            u16::from(stored[0])
        };

        if tempo > 0 && tags.bpm_hundredths.is_none() {
            tags.bpm_hundredths = Some(u32::from(tempo) * 100);
        }
    } else if is(&item, TRACK_NUMBER) && payload_len >= 4 {
        let number = be_u16(window.bytes(payload + 2, 2).await?);

        if number > 0 {
            tags.track_number = tags.track_number.or(Some(number));
        }
    }

    Ok(())
}
