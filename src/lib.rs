// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! Zero-dependency, zero-allocation, `no_std` reader for audio file tags, duration, average
//! bitrate, musical key, and embedded cover art.
//!
//! Each container reader inspects only headers, tags, and trailers through a [`Window`], never
//! decoding audio, never allocating, and using integer arithmetic only (no floating point, no
//! `u128`).
//!
//! Every reader fills a [`ParsedTags`]: each value found is offered in order and the first valid
//! offer for a field wins (MP3 ID3v2 before ID3v1; FLAC optional leading ID3v2 before
//! `VORBIS_COMMENT`; WAV `LIST/INFO` and `id3 ` as well as AIFF text and `ID3 ` in physical chunk
//! order; front cover preferred over secondary pictures).
//!
//! # Supported formats
//!
//! - **MP3:** ID3v2.2 / v2.3 / v2.4 (including tag-wide and frame-level unsynchronisation,
//!   extended headers, footers, and iTunes plain v2.4 sizes), ID3v1 / 1.1 fallback, and MPEG frame
//!   sync with Xing / Info / VBRI or CBR timing.
//! - **FLAC:** optional leading ID3v2 tag (takes precedence where present), `STREAMINFO` duration
//!   and bitrate, `VORBIS_COMMENT`, and `PICTURE`.
//! - **WAV:** RIFF `WAVE` `fmt ` (PCM / IEEE float / extensible), `data`, and `LIST/INFO` /
//!   `id3 ` / `ID3 ` chunks (in chunk order).
//! - **AIFF / AIFC:** `FORM` `COMM` (80-bit IEEE extended sample rate), `SSND`, and `NAME` /
//!   `AUTH` / `ANNO` (Mac OS Roman) / `ID3 ` / `id3 ` chunks (in chunk order).
//! - **MP4 / M4A:** 32- and 64-bit atom walk for `mvhd` / `mdhd` duration, `ilst` metadata,
//!   QuickTime `meta`, freeform `----` (`initialkey` / `KEY` / `BPM`), and `covr`.
//!
//! # Examples
//!
//! Reading from an in-memory buffer with [`read_slice`]:
//!
//! ```
//! use backspin_audio_tags::{Container, read_slice};
//!
//! // Minimal ID3v1 trailer at the end of an MP3 buffer.
//! let mut mp3 = vec![0u8; 128];
//! mp3[0..3].copy_from_slice(b"TAG");
//! mp3[3..14].copy_from_slice(b"Deep Groove");
//! mp3[33..36].copy_from_slice(b"Ana");
//! mp3[127] = 35; // House
//!
//! let tags = read_slice(&mp3, Container::Mp3);
//! assert_eq!(tags.title.as_str(), "Deep Groove");
//! assert_eq!(tags.artist.as_str(), "Ana");
//! assert_eq!(tags.genre.as_str(), "House");
//! ```
//!
//! Parsing DJ musical key notations with [`parse_musical_key`]:
//!
//! ```
//! use backspin_audio_tags::{MusicalKey, MusicalMode, PitchClass, parse_musical_key};
//!
//! let expected = Some(MusicalKey::new(PitchClass::A, MusicalMode::Minor));
//! assert_eq!(parse_musical_key("Am"), expected);
//! assert_eq!(parse_musical_key("8A"), expected);
//! assert_eq!(parse_musical_key("1m"), expected);
//! ```
//!
//! Streaming asynchronously with a custom [`Window`] and [`Pacer`] via [`read_tags`]:
//!
//! ```
//! use core::pin::pin;
//! use core::task::{Context, Poll, Waker};
//! use backspin_audio_tags::{Container, ParsedTags, SliceWindow, Unpaced, read_tags};
//!
//! let mut window = SliceWindow::new(b"not a flac file");
//! let mut pace = Unpaced;
//! let mut tags = ParsedTags::new();
//! let mut cx = Context::from_waker(Waker::noop());
//!
//! let result = pin!(read_tags(&mut window, &mut pace, Container::Flac, &mut tags)).poll(&mut cx);
//! assert_eq!(result, Poll::Ready(Ok(())));
//! assert!(tags.title.is_empty());
//! ```
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod aiff;
mod flac;
mod id3;
mod mp3;
mod mp4;
mod musical_key;
mod wav;

use core::error::Error;
use core::fmt;
use core::future::Future;
use core::hash::{Hash, Hasher};
use core::pin::pin;
use core::task::{Context, Poll, Waker};

pub use self::musical_key::{MusicalKey, MusicalMode, PitchClass, parse_musical_key};

/// Maximum UTF-8 bytes stored per text field; longer text is cut at a character boundary.
pub const MAX_TAG_TEXT_BYTES: usize = 256;

/// Maximum raw source bytes fetched for a text field (fits a full UTF-16 field with BOM).
const MAX_TEXT_SOURCE_BYTES: usize = 2 * MAX_TAG_TEXT_BYTES + 4;

/// Length of the longest image magic header checked (PNG's 8-byte signature).
const IMAGE_MAGIC_BYTES: usize = 8;

/// Supported audio container formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Container {
    /// MPEG audio stream with ID3v2 / ID3v1 tags and Xing / Info / VBRI or CBR timing.
    Mp3,
    /// Free Lossless Audio Codec container (with optional leading ID3v2 tag).
    Flac,
    /// RIFF `WAVE` container.
    Wav,
    /// Apple `FORM` AIFF or AIFC container.
    Aiff,
    /// ISO Base Media File Format (MP4 / M4A).
    Mp4,
}

impl Container {
    /// Recognises a container by file extension (case-insensitive, without leading dot).
    pub fn from_extension(extension: &str) -> Option<Self> {
        if extension.eq_ignore_ascii_case("mp3") {
            Some(Self::Mp3)
        } else if extension.eq_ignore_ascii_case("flac") {
            Some(Self::Flac)
        } else if extension.eq_ignore_ascii_case("wav") {
            Some(Self::Wav)
        } else if extension.eq_ignore_ascii_case("aif") || extension.eq_ignore_ascii_case("aiff") {
            Some(Self::Aiff)
        } else if extension.eq_ignore_ascii_case("m4a") || extension.eq_ignore_ascii_case("mp4") {
            Some(Self::Mp4)
        } else {
            None
        }
    }
}

/// Format of an embedded cover image, identified by its magic bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    /// JPEG image (`FF D8 FF`).
    Jpeg,
    /// PNG image (`89 50 4E 47 0D 0A 1A 0A`).
    Png,
}

/// Byte location and format of an embedded cover image inside its audio file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EmbeddedArtwork {
    /// Byte offset from the start of the audio file.
    pub offset: u32,
    /// Length of the embedded image payload in bytes.
    pub len: u32,
    /// Sniffed image format.
    pub format: ImageFormat,
}

/// An embedded picture found in a tag, together with whether the tag marks it as front cover.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FoundPicture {
    /// Byte range and image format within the audio file.
    pub artwork: EmbeddedArtwork,
    /// `true` when the container explicitly marks this image as the front cover (or uses a single
    /// cover slot such as MP4 `covr`).
    pub front_cover: bool,
}

/// Random-access byte window over an audio file.
///
/// Implementations enforce bounds against [`file_len`](Self::file_len) and may enforce an I/O fill
/// budget so corrupt or adversarial files cannot cause unbounded disk reads.
///
/// Every reader in this crate keeps single [`bytes`](Self::bytes) calls at or below 1,024 bytes, so
/// implementations backed by a fixed buffer of at least 1,024 bytes can serve every request without
/// heap allocation. [`bytes_from`](Self::bytes_from) is independent of that limit and may return
/// any slice of `min..=max` bytes (fewer only at EOF).
pub trait Window {
    /// Error returned when an I/O read fails, goes out of bounds, or exhausts an I/O budget.
    type Error;

    /// Total length of the audio file in bytes.
    fn file_len(&self) -> u32;

    /// Returns exactly `len` bytes starting at `offset`.
    ///
    /// Readers in this crate request at most 1,024 bytes per call.
    fn bytes(
        &mut self,
        offset: u32,
        len: usize,
    ) -> impl Future<Output = Result<&[u8], Self::Error>>;

    /// Returns a slice starting at `offset` of at least `min` and at most `max` bytes (fewer only
    /// at EOF).
    ///
    /// Implementations may clamp the returned length to their internal buffer size as long as at
    /// least `min` bytes are returned before EOF.
    fn bytes_from(
        &mut self,
        offset: u32,
        min: usize,
        max: usize,
    ) -> impl Future<Output = Result<&[u8], Self::Error>>;
}

/// Cooperative step counter so long tag walks yield on single-threaded or embedded executors.
pub trait Pacer {
    /// Called periodically during tag walks and sync scans to yield if needed.
    fn step(&mut self) -> impl Future<Output = ()>;
}

/// A [`Pacer`] that never yields, for synchronous callers and tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct Unpaced;

impl Pacer for Unpaced {
    async fn step(&mut self) {}
}

/// Error returned by [`SliceWindow`] when a read goes past the end of the backing slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SliceOutOfBounds;

impl fmt::Display for SliceOutOfBounds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("audio-tags slice window read out of bounds")
    }
}

impl Error for SliceOutOfBounds {}

/// A zero-copy [`Window`] backed by an in-memory byte slice.
#[derive(Clone, Copy, Debug)]
pub struct SliceWindow<'bytes> {
    bytes: &'bytes [u8],
}

impl<'bytes> SliceWindow<'bytes> {
    /// Creates a window over `bytes`.
    pub const fn new(bytes: &'bytes [u8]) -> Self {
        Self { bytes }
    }
}

impl Window for SliceWindow<'_> {
    type Error = SliceOutOfBounds;

    fn file_len(&self) -> u32 {
        u32::try_from(self.bytes.len()).unwrap_or(u32::MAX)
    }

    async fn bytes(&mut self, offset: u32, len: usize) -> Result<&[u8], SliceOutOfBounds> {
        self.bytes
            .get(offset as usize..)
            .and_then(|rest| rest.get(..len))
            .ok_or(SliceOutOfBounds)
    }

    async fn bytes_from(
        &mut self,
        offset: u32,
        _min: usize,
        max: usize,
    ) -> Result<&[u8], SliceOutOfBounds> {
        let rest = self.bytes.get(offset as usize..).unwrap_or(&[]);

        Ok(&rest[..max.min(rest.len())])
    }
}

/// Reads `container`'s tags and stream properties from `window` into `tags`.
///
/// Any fields already populated in `tags` are preserved (with a front-cover picture still
/// preferred over a non-front picture); call [`ParsedTags::clear`] before reusing a buffer across
/// files.
pub async fn read_tags<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    container: Container,
    tags: &mut ParsedTags,
) -> Result<(), Source::Error> {
    match container {
        Container::Mp3 => mp3::read(window, pace, tags).await,
        Container::Flac => flac::read(window, pace, tags).await,
        Container::Wav => wav::read(window, pace, tags).await,
        Container::Aiff => aiff::read(window, pace, tags).await,
        Container::Mp4 => mp4::read(window, pace, tags).await,
    }
}

/// Synchronously reads `container`'s tags and stream properties from an in-memory byte slice.
pub fn read_slice(bytes: &[u8], container: Container) -> ParsedTags {
    let mut tags = ParsedTags::new();
    let mut window = SliceWindow::new(bytes);
    let mut pace = Unpaced;
    let mut context = Context::from_waker(Waker::noop());

    {
        let mut future = pin!(read_tags(&mut window, &mut pace, container, &mut tags));

        match future.as_mut().poll(&mut context) {
            Poll::Ready(Ok(()) | Err(SliceOutOfBounds)) => {}
            Poll::Pending => unreachable!("SliceWindow and Unpaced never suspend"),
        }
    }

    tags
}

/// Tags, stream properties, and cover-art location read from one audio file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedTags {
    /// Track title.
    pub title: TagText,
    /// Primary artist.
    pub artist: TagText,
    /// Album title.
    pub album: TagText,
    /// Genre name (with numeric ID3v1 genre references resolved).
    pub genre: TagText,
    /// Track comment.
    pub comment: TagText,
    /// Tempo in hundredths of a BPM (e.g. `12_850` for 128.50 BPM).
    pub bpm_hundredths: Option<u32>,
    /// Parsed musical key (classical, Camelot, or Open Key).
    pub key: Option<MusicalKey>,
    /// Four-digit release year.
    pub year: Option<u16>,
    /// Track number within its disc/album.
    pub track_number: Option<u16>,
    /// Stream duration in microseconds.
    pub duration_us: Option<u64>,
    /// Average audio bitrate in kbit/s.
    pub bitrate_kbps: Option<u16>,
    /// Embedded cover artwork, preferring a front cover when multiple pictures are present.
    pub picture: Option<FoundPicture>,
}

impl ParsedTags {
    /// Creates an empty `ParsedTags` with all fields cleared.
    pub const fn new() -> Self {
        Self {
            title: TagText::new(),
            artist: TagText::new(),
            album: TagText::new(),
            genre: TagText::new(),
            comment: TagText::new(),
            bpm_hundredths: None,
            key: None,
            year: None,
            track_number: None,
            duration_us: None,
            bitrate_kbps: None,
            picture: None,
        }
    }

    /// Resets all fields to empty so this buffer can be reused for another file.
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    pub(crate) fn offer(&mut self, field: TagField, value: &TagText) {
        if value.is_empty() {
            return;
        }

        let text = value.as_str();

        match field {
            TagField::Title => self.title.fill_from(value),
            TagField::Artist => self.artist.fill_from(value),
            TagField::Album => self.album.fill_from(value),
            TagField::Genre => self.genre.fill_from(value),
            TagField::Comment => self.comment.fill_from(value),
            TagField::Bpm => self.bpm_hundredths = self.bpm_hundredths.or_else(|| parse_bpm(text)),
            TagField::Key => self.key = self.key.or_else(|| parse_musical_key(text)),
            TagField::Year => self.year = self.year.or_else(|| parse_year(text)),
            TagField::TrackNumber => {
                self.track_number = self.track_number.or_else(|| parse_track_number(text));
            }
        }
    }

    pub(crate) fn offer_picture(&mut self, picture: FoundPicture) {
        let replaces = match self.picture {
            None => true,
            Some(kept) => picture.front_cover && !kept.front_cover,
        };

        if replaces {
            self.picture = Some(picture);
        }
    }

    pub(crate) fn offer_stream(&mut self, duration_us: Option<u64>, bitrate_kbps: Option<u16>) {
        self.duration_us = self.duration_us.or(duration_us);
        self.bitrate_kbps = self.bitrate_kbps.or(bitrate_kbps);
    }
}

impl Default for ParsedTags {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TagField {
    Title,
    Artist,
    Album,
    Genre,
    Comment,
    Bpm,
    Key,
    Year,
    TrackNumber,
}

/// Fixed-capacity UTF-8 text field holding up to [`MAX_TAG_TEXT_BYTES`] bytes.
#[derive(Clone, Copy)]
pub struct TagText {
    bytes: [u8; MAX_TAG_TEXT_BYTES],
    len: u16,
}

impl TagText {
    /// Creates an empty text field.
    pub const fn new() -> Self {
        Self {
            bytes: [0; MAX_TAG_TEXT_BYTES],
            len: 0,
        }
    }

    /// Returns the stored UTF-8 text with leading and trailing whitespace trimmed.
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..usize::from(self.len)])
            .expect("TagText holds valid UTF-8")
            .trim()
    }

    /// Returns `true` when the trimmed text is empty.
    pub fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }

    /// Clears the text field to empty.
    pub fn clear(&mut self) {
        self.len = 0;
    }

    fn fill_from(&mut self, other: &Self) {
        if self.is_empty() {
            *self = *other;
        }
    }

    fn push(&mut self, character: char) -> bool {
        if character.is_control() {
            return true;
        }

        let current = usize::from(self.len);
        let len = character.len_utf8();

        if current + len > MAX_TAG_TEXT_BYTES {
            return false;
        }

        character.encode_utf8(&mut self.bytes[current..current + len]);
        self.len = (current + len) as u16;

        true
    }

    pub(crate) fn set_utf8(&mut self, bytes: &[u8]) {
        self.clear();

        for chunk in until_nul(bytes).utf8_chunks() {
            let fits = chunk.valid().chars().all(|character| self.push(character))
                && (chunk.invalid().is_empty() || self.push(char::REPLACEMENT_CHARACTER));

            if !fits {
                return;
            }
        }
    }

    pub(crate) fn set_latin1(&mut self, bytes: &[u8]) {
        self.clear();

        for byte in until_nul(bytes) {
            if !self.push(char::from(*byte)) {
                return;
            }
        }
    }

    pub(crate) fn set_utf8_or_latin1(&mut self, bytes: &[u8], truncated: bool) {
        let trimmed = until_nul(bytes);
        let cut = truncated && trimmed.len() == bytes.len();

        match core::str::from_utf8(trimmed) {
            Ok(_) => self.set_utf8(trimmed),
            Err(err) if cut && err.error_len().is_none() => {
                self.set_utf8(&trimmed[..err.valid_up_to()]);
            }
            Err(_) => self.set_latin1(trimmed),
        }
    }

    pub(crate) fn set_mac_roman(&mut self, bytes: &[u8]) {
        self.clear();

        for &byte in until_nul(bytes) {
            let character = if byte >= 0x80 {
                MAC_ROMAN_HIGH[usize::from(byte - 0x80)]
            } else {
                char::from(byte)
            };

            if !self.push(character) {
                return;
            }
        }
    }

    pub(crate) fn set_utf16(&mut self, bytes: &[u8], big_endian: bool) {
        self.clear();

        let units = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                if big_endian {
                    u16::from_be_bytes(*pair)
                } else {
                    u16::from_le_bytes(*pair)
                }
            })
            .take_while(|unit| *unit != 0);

        for decoded in char::decode_utf16(units) {
            if !self.push(decoded.unwrap_or(char::REPLACEMENT_CHARACTER)) {
                return;
            }
        }
    }
}

impl Default for TagText {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for TagText {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for TagText {}

impl Hash for TagText {
    fn hash<State: Hasher>(&self, state: &mut State) {
        self.as_str().hash(state);
    }
}

impl fmt::Debug for TagText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl AsRef<str> for TagText {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for TagText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn until_nul(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());

    &bytes[..end]
}

/// Parses tempo text with up to two decimal places after `.` or `,` (1..=999.99) into hundredths of a BPM.
fn parse_bpm(text: &str) -> Option<u32> {
    let (whole, fraction) = text.split_once(['.', ',']).unwrap_or((text, ""));

    if whole.is_empty()
        || whole.len() > 3
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }

    let whole: u32 = whole.parse().ok()?;
    let mut hundredths = 0;

    for (place, digit) in [10, 1].into_iter().zip(fraction.bytes()) {
        hundredths += place * u32::from(digit - b'0');
    }

    let bpm = whole * 100 + hundredths;

    (bpm > 0).then_some(bpm)
}

fn parse_year(text: &str) -> Option<u16> {
    let digits = text.get(..4)?;

    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }

    digits.parse().ok().filter(|year| *year > 0)
}

fn parse_track_number(text: &str) -> Option<u16> {
    let digits = text.split('/').next()?.trim();

    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }

    digits.parse().ok().filter(|number| *number > 0)
}

pub(crate) fn duration_of(units: u64, units_per_second: u32) -> Option<u64> {
    debug_assert!(units_per_second > 0);

    if units == 0 {
        return None;
    }

    let rate = u64::from(units_per_second);
    let whole = (units / rate).checked_mul(1_000_000)?;
    let part = (units % rate) * 1_000_000 / rate;
    let total = whole.checked_add(part)?;

    (total > 0).then_some(total)
}

pub(crate) fn kilobits_per_second(bytes: u32, duration_us: u64) -> Option<u16> {
    debug_assert!(duration_us > 0);

    let kbps = u64::from(bytes) * 8_000 / duration_us;

    (kbps > 0).then(|| u16::try_from(kbps).ok()).flatten()
}

/// Identifies JPEG or PNG from magic bytes.
pub fn image_format(head: &[u8]) -> Option<ImageFormat> {
    if head.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(ImageFormat::Jpeg)
    } else if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some(ImageFormat::Png)
    } else {
        None
    }
}

pub(crate) async fn sniff_picture<Source: Window>(
    window: &mut Source,
    offset: u32,
    len: u32,
    front_cover: bool,
) -> Result<Option<FoundPicture>, Source::Error> {
    if len < IMAGE_MAGIC_BYTES as u32 {
        return Ok(None);
    }

    let head = window.bytes(offset, IMAGE_MAGIC_BYTES).await?;

    Ok(image_format(head).map(|format| FoundPicture {
        artwork: EmbeddedArtwork {
            offset,
            len,
            format,
        },
        front_cover,
    }))
}

pub(crate) async fn text_source<Source: Window>(
    window: &mut Source,
    offset: u32,
    len: u32,
) -> Result<&[u8], Source::Error> {
    let len = len.min(MAX_TEXT_SOURCE_BYTES as u32) as usize;

    window.bytes(offset, len).await
}

pub(crate) fn id3v1_genre(index: u8) -> Option<&'static str> {
    ID3V1_GENRES.get(usize::from(index)).copied()
}

pub(crate) fn be_u16(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

pub(crate) fn be_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

pub(crate) fn be_u64(bytes: &[u8]) -> u64 {
    u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

pub(crate) fn le_u16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

pub(crate) fn le_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

pub(crate) fn fourcc(bytes: &[u8]) -> [u8; 4] {
    [bytes[0], bytes[1], bytes[2], bytes[3]]
}

/// ID3v1 genre table with Winamp extensions (0..=147).
const ID3V1_GENRES: [&str; 148] = [
    "Blues",
    "Classic Rock",
    "Country",
    "Dance",
    "Disco",
    "Funk",
    "Grunge",
    "Hip-Hop",
    "Jazz",
    "Metal",
    "New Age",
    "Oldies",
    "Other",
    "Pop",
    "R&B",
    "Rap",
    "Reggae",
    "Rock",
    "Techno",
    "Industrial",
    "Alternative",
    "Ska",
    "Death Metal",
    "Pranks",
    "Soundtrack",
    "Euro-Techno",
    "Ambient",
    "Trip-Hop",
    "Vocal",
    "Jazz+Funk",
    "Fusion",
    "Trance",
    "Classical",
    "Instrumental",
    "Acid",
    "House",
    "Game",
    "Sound Clip",
    "Gospel",
    "Noise",
    "Alternative Rock",
    "Bass",
    "Soul",
    "Punk",
    "Space",
    "Meditative",
    "Instrumental Pop",
    "Instrumental Rock",
    "Ethnic",
    "Gothic",
    "Darkwave",
    "Techno-Industrial",
    "Electronic",
    "Pop-Folk",
    "Eurodance",
    "Dream",
    "Southern Rock",
    "Comedy",
    "Cult",
    "Gangsta",
    "Top 40",
    "Christian Rap",
    "Pop/Funk",
    "Jungle",
    "Native American",
    "Cabaret",
    "New Wave",
    "Psychedelic",
    "Rave",
    "Showtunes",
    "Trailer",
    "Lo-Fi",
    "Tribal",
    "Acid Punk",
    "Acid Jazz",
    "Polka",
    "Retro",
    "Musical",
    "Rock & Roll",
    "Hard Rock",
    "Folk",
    "Folk-Rock",
    "National Folk",
    "Swing",
    "Fast Fusion",
    "Bebop",
    "Latin",
    "Revival",
    "Celtic",
    "Bluegrass",
    "Avantgarde",
    "Gothic Rock",
    "Progressive Rock",
    "Psychedelic Rock",
    "Symphonic Rock",
    "Slow Rock",
    "Big Band",
    "Chorus",
    "Easy Listening",
    "Acoustic",
    "Humour",
    "Speech",
    "Chanson",
    "Opera",
    "Chamber Music",
    "Sonata",
    "Symphony",
    "Booty Bass",
    "Primus",
    "Porn Groove",
    "Satire",
    "Slow Jam",
    "Club",
    "Tango",
    "Samba",
    "Folklore",
    "Ballad",
    "Power Ballad",
    "Rhythmic Soul",
    "Freestyle",
    "Duet",
    "Punk Rock",
    "Drum Solo",
    "A Cappella",
    "Euro-House",
    "Dance Hall",
    "Goa",
    "Drum & Bass",
    "Club-House",
    "Hardcore",
    "Terror",
    "Indie",
    "BritPop",
    "Afro-Punk",
    "Polsk Punk",
    "Beat",
    "Christian Gangsta Rap",
    "Heavy Metal",
    "Black Metal",
    "Crossover",
    "Contemporary Christian",
    "Christian Rock",
    "Merengue",
    "Salsa",
    "Thrash Metal",
    "Anime",
    "JPop",
    "Synthpop",
];

/// Mac OS Roman characters for bytes `0x80..=0xff`.
const MAC_ROMAN_HIGH: [char; 128] = [
    'Ä', 'Å', 'Ç', 'É', 'Ñ', 'Ö', 'Ü', 'á', 'à', 'â', 'ä', 'ã', 'å', 'ç', 'é', 'è', //
    'ê', 'ë', 'í', 'ì', 'î', 'ï', 'ñ', 'ó', 'ò', 'ô', 'ö', 'õ', 'ú', 'ù', 'û', 'ü', //
    '†', '°', '¢', '£', '§', '•', '¶', 'ß', '®', '©', '™', '´', '¨', '≠', 'Æ', 'Ø', //
    '∞', '±', '≤', '≥', '¥', 'µ', '∂', '∑', '∏', 'π', '∫', 'ª', 'º', 'Ω', 'æ', 'ø', //
    '¿', '¡', '¬', '√', 'ƒ', '≈', '∆', '«', '»', '…', '\u{a0}', 'À', 'Ã', 'Õ', 'Œ', 'œ', //
    '–', '—', '“', '”', '‘', '’', '÷', '◊', 'ÿ', 'Ÿ', '⁄', '€', '‹', '›', 'ﬁ', 'ﬂ', //
    '‡', '·', '‚', '„', '‰', 'Â', 'Ê', 'Á', 'Ë', 'È', 'Í', 'Î', 'Ï', 'Ì', 'Ó', 'Ô', //
    '\u{f8ff}', 'Ò', 'Ú', 'Û', 'Ù', 'ı', 'ˆ', '˜', '¯', '˘', '˙', '˚', '¸', '˝', '˛', 'ˇ',
];
