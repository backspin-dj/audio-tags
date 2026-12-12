// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Geraghty

//! Reads tags, duration, bitrate, key, and cover art offset from an audio file using a fixed
//! 4 KiB stack buffer (zero heap allocation inside the tag parser).
//!
//! Usage: `cargo run --example read_file -- path/to/track.mp3`

use std::env;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::pin::pin;
use std::process::ExitCode;
use std::task::{Context, Poll, Waker};

use backspin_audio_tags::{Container, ParsedTags, Unpaced, Window, read_tags};

const WINDOW_BYTES: usize = 4_096;

struct FileWindow {
    file: File,
    file_len: u32,
    buf: [u8; WINDOW_BYTES],
    buf_start: u32,
    buf_len: usize,
}

impl FileWindow {
    fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        let file_len = u32::try_from(len).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "file exceeds 4 GiB u32 limit")
        })?;

        Ok(Self {
            file,
            file_len,
            buf: [0; WINDOW_BYTES],
            buf_start: 0,
            buf_len: 0,
        })
    }

    fn ensure_loaded(&mut self, offset: u32, len: usize) -> io::Result<&[u8]> {
        let len_u32 = u32::try_from(len)
            .map_err(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "read length overflow"))?;
        let end = offset
            .checked_add(len_u32)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "offset overflow"))?;

        if end > self.file_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "read past EOF",
            ));
        }

        let buf_end = self.buf_start as usize + self.buf_len;
        let hit = offset >= self.buf_start && (end as usize) <= buf_end;

        if !hit {
            self.file.seek(SeekFrom::Start(u64::from(offset)))?;

            let mut filled = 0;

            while filled < WINDOW_BYTES {
                let n = self.file.read(&mut self.buf[filled..])?;

                if n == 0 {
                    break;
                }

                filled += n;
            }

            self.buf_start = offset;
            self.buf_len = filled;
        }

        let start = (offset - self.buf_start) as usize;

        self.buf[..self.buf_len]
            .get(start..start + len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "short read"))
    }
}

impl Window for FileWindow {
    type Error = io::Error;

    fn file_len(&self) -> u32 {
        self.file_len
    }

    async fn bytes(&mut self, offset: u32, len: usize) -> io::Result<&[u8]> {
        self.ensure_loaded(offset, len)
    }

    async fn bytes_from(&mut self, offset: u32, _min: usize, max: usize) -> io::Result<&[u8]> {
        if offset >= self.file_len {
            return Ok(&[]);
        }

        let available = (self.file_len - offset) as usize;
        let len = max.min(available).min(WINDOW_BYTES);

        self.ensure_loaded(offset, len)
    }
}

fn main() -> ExitCode {
    let Some(arg) = env::args().nth(1) else {
        eprintln!("usage: cargo run --example read_file -- <audio-file>");

        return ExitCode::FAILURE;
    };

    let path = Path::new(&arg);
    let Some(container) = path
        .extension()
        .and_then(|ext| ext.to_str())
        .and_then(Container::from_extension)
    else {
        eprintln!("unsupported extension: {}", path.display());

        return ExitCode::FAILURE;
    };

    let mut window = match FileWindow::open(path) {
        Ok(window) => window,
        Err(err) => {
            eprintln!("failed to open {}: {err}", path.display());

            return ExitCode::FAILURE;
        }
    };

    let mut pace = Unpaced;
    let mut tags = ParsedTags::new();
    let mut cx = Context::from_waker(Waker::noop());

    let result = {
        let mut fut = pin!(read_tags(&mut window, &mut pace, container, &mut tags));

        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(result) => result,
            Poll::Pending => unreachable!("FileWindow and Unpaced never suspend"),
        }
    };

    if let Err(err) = result {
        eprintln!("I/O error while reading tags: {err}");

        return ExitCode::FAILURE;
    }

    println!("title:    {}", tags.title);
    println!("artist:   {}", tags.artist);
    println!("album:    {}", tags.album);
    println!("genre:    {}", tags.genre);
    println!("comment:  {}", tags.comment);
    println!("bpm:      {:?}", tags.bpm_hundredths);
    println!("key:      {:?}", tags.key);
    println!("year:     {:?}", tags.year);
    println!("track:    {:?}", tags.track_number);
    println!("duration: {:?} us", tags.duration_us);
    println!("bitrate:  {:?} kbps", tags.bitrate_kbps);
    println!("picture:  {:?}", tags.picture);

    ExitCode::SUCCESS
}
