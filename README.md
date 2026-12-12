# audio-tags

[![Crates.io](https://img.shields.io/crates/v/backspin-audio-tags.svg)](https://crates.io/crates/backspin-audio-tags)
[![Docs.rs](https://docs.rs/backspin-audio-tags/badge.svg)](https://docs.rs/backspin-audio-tags)
[![CI](https://github.com/backspin-dj/audio-tags/actions/workflows/ci.yml/badge.svg)](https://github.com/backspin-dj/audio-tags/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

Zero-dependency, zero-allocation, `#![no_std]` Rust reader for **MP3**, **FLAC**, **WAV**, **AIFF / AIFC**, and **MP4 / M4A** tags, duration, average bitrate, musical key, and embedded cover art.

Built for embedded, real-time, and desktop audio pipelines (SH-4, ARM Cortex-M, RISC-V, x86-64, Apple Silicon, and WebAssembly) as part of the [Backspin](https://github.com/backspin-dj) project, the crate compiles cleanly with zero external dependencies and `#![forbid(unsafe_code)]`.

## Key Properties

- **Pure `#![no_std]` with zero dependencies and zero `alloc`** - parses into a fixed-size caller-owned `ParsedTags` struct with no heap allocation and no mutable globals.
- **Zero `unsafe` and zero floating point** - `#![forbid(unsafe_code)]`, integer-only math (no soft-float helpers on no-FPU targets like SH-4A, no `u128` division).
- **Windowed random access (`Window`)** - reads only headers, metadata blocks, and trailers through a caller-supplied async byte window (e.g., a DMA block cache on embedded hardware or a small stack-buffered `File` on desktop) without loading whole audio files into memory.
- **Cooperative pacing (`Pacer`)** - yields periodically during long tag walks and MPEG frame sync scans so single-threaded embedded executors stay responsive.
- **First-valid-offer precedence** - each field keeps the first valid value encountered (MP3 ID3v2 before ID3v1; FLAC optional leading ID3v2 before `VORBIS_COMMENT`; WAV `LIST/INFO` and `id3 ` / AIFF text and `ID3 ` in physical chunk order; front cover preferred over secondary pictures).
- **Fuzz-hardened boundary validation** - validates untrusted container lengths, 64-bit MP4 atoms, syncsafe integers, and unsynchronisation at the file boundary; verified against 10,000+ mutated and random inputs with zero panics and bounded step counts.

## Supported Formats & Fields

### Format Matrix

| Container | Extensions | Tags & Artwork | Duration & Bitrate |
| --- | --- | --- | --- |
| **MP3** | `.mp3` | ID3v2.2 / v2.3 / v2.4 (Latin-1, UTF-16 BOM/BE, UTF-8; tag-wide & frame unsynchronisation; extended headers & footers; iTunes plain v2.4 frame sizes; `APIC`/`PIC`), ID3v1 / 1.1 fallback | MPEG-1/2/2.5 Layer I-III frame run sync; Xing / Info / VBRI frame count; CBR fallback |
| **FLAC** | `.flac` | Optional leading ID3v2 tag (takes precedence where present), `VORBIS_COMMENT` (UTF-8), `PICTURE` | `STREAMINFO` (20-bit sample rate, 36-bit total samples) + average bitrate from audio payload |
| **WAV** | `.wav` | `LIST/INFO` (UTF-8 with Latin-1 fallback) and `id3 ` / `ID3 ` chunks (in chunk order) | `fmt ` (PCM, IEEE float, extensible) + `data` chunk length |
| **AIFF / AIFC** | `.aif`, `.aiff` | `NAME`, `AUTH`, `ANNO` (Mac OS Roman) and `ID3 ` / `id3 ` chunks (in chunk order) | `COMM` (80-bit IEEE extended sample rate decoded in integer math) reconciled with `SSND` length |
| **MP4 / M4A** | `.m4a`, `.mp4` | 32- & 64-bit atom walk (`moov` before or after `mdat`), `ilst` (UTF-8 / UTF-16BE), QuickTime `meta`, `gnre`, `tmpo`, `trkn`, freeform `----` (`initialkey`/`KEY`/`BPM`), `covr` | Sound-track `mdhd` duration (v0 32-bit & v1 64-bit) with `mvhd` fallback |

### Extracted Fields (`ParsedTags`)

- **Text (UTF-8, trimmed, up to `MAX_TAG_TEXT_BYTES = 256` bytes):** `title`, `artist`, `album`, `genre` (with ID3v1/Winamp numeric genre resolution), `comment`
- **Numeric / DJ metadata:** `bpm_hundredths` (e.g. `128.5` -> `12_850`), `key` (`MusicalKey`: classical `Am`/`C#m`/`Eb`/`F♯`, Camelot `1A`-`12B`, Open Key `1m`-`12d`), `year`, `track_number`
- **Stream properties:** `duration_us`, `bitrate_kbps`
- **Artwork:** `picture` (`FoundPicture { artwork: EmbeddedArtwork { offset, len, format }, front_cover }`) with magic-byte sniffing for JPEG and PNG

### Caveats

- **No audio decoding** - this crate reads metadata and timing headers only; use `backspin-lossless-decoders` or `backspin-mpeg-decoders` for PCM decoding.
- **Offset-only cover art** - embedded images are reported by `(offset, len, format)` rather than copied or decoded, keeping memory usage fixed.
- **Fixed text cap (`256` bytes per field)** - longer strings are cleanly truncated at a UTF-8 character boundary.
- **4 GiB (`u32`) file offset range** - files larger than `u32::MAX` bytes are out of scope.
- **No Ogg / Opus / WMA / tag writing** - read-only support for the five DJ player container formats above.

## Usage

Add `backspin-audio-tags` to your `Cargo.toml`:

```toml
[dependencies]
backspin-audio-tags = "0.1"
```

### In-Memory Slice

```rust
use backspin_audio_tags::{Container, read_slice};

let tags = read_slice(bytes, Container::Mp3);
let title = tags.title.as_str();
let duration_us = tags.duration_us;
let bitrate_kbps = tags.bitrate_kbps;
```

### Streaming Through a Custom `Window` and `Pacer`

Implement `Window` for your file or block-cache reader and `Pacer` to yield cooperatively on embedded executors, then call `read_tags`:

```rust
use backspin_audio_tags::{Container, Pacer, ParsedTags, Window, read_tags};

async fn scan_file<Source: Window>(
    window: &mut Source,
    pace: &mut impl Pacer,
    container: Container,
) -> Result<ParsedTags, Source::Error> {
    let mut tags = ParsedTags::new();

    read_tags(window, pace, container, &mut tags).await?;

    Ok(tags)
}
```

See [examples/read_file.rs](examples/read_file.rs) for a complete runnable program that wraps `std::fs::File` in a fixed 4 KiB stack buffer.

### Standalone Musical Key Parsing

```rust
use backspin_audio_tags::{MusicalKey, MusicalMode, PitchClass, parse_musical_key};

assert_eq!(
    parse_musical_key("8A"),
    Some(MusicalKey::new(PitchClass::A, MusicalMode::Minor))
);
assert_eq!(parse_musical_key("1m"), parse_musical_key("Am"));
assert_eq!(parse_musical_key("1d"), parse_musical_key("8B"));
```

## Building & Testing

The test suite is 100% self-contained (synthetic container fixtures + deterministic mutational fuzzing across all five formats) and requires no external binaries:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
```

Run the CLI example on any local track:

```sh
cargo run --example read_file -- path/to/track.flac
```

## License & Attribution

Licensed under the **Apache License, Version 2.0** - see [LICENSE](LICENSE) and [NOTICE](NOTICE).

Copyright 2026 Thomas Geraghty. Originally developed as part of the [Backspin](https://github.com/backspin-dj) project.
