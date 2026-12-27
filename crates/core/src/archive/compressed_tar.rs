// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::io::{self, BufRead, Read};

use ruzstd::decoding::{FrameDecoder, StreamingDecoder};

use super::{ArchiveError, ArchiveKind};

pub(super) fn decode<'a>(
    kind: ArchiveKind,
    mut reader: impl BufRead + 'a,
) -> Result<Box<dyn Read + 'a>, ArchiveError> {
    let header = reader
        .fill_buf()
        .map_err(|source| ArchiveError::NotTar { source })?;
    // The former Windows reader also accepted uncompressed tar files with these extensions.
    let decoder: Box<dyn Read> = match kind {
        ArchiveKind::TarGz => Box::new(flate2::bufread::MultiGzDecoder::new(reader)),
        ArchiveKind::TarXz if header.starts_with(b"\xfd7zXZ\0") => {
            Box::new(lzma_rust2::XzReader::new(reader, true))
        }
        ArchiveKind::TarBz2 if header.starts_with(b"BZh") => {
            Box::new(bzip2::bufread::MultiBzDecoder::new(reader))
        }
        ArchiveKind::TarZst if zstd_magic(header) => Box::new(Zstd {
            // Defers frame setup until the tar reader asks for bytes.
            state: Some(ZstdState::BetweenFrames(reader, FrameDecoder::new())),
        }),
        _ => Box::new(reader),
    };
    Ok(decoder)
}

fn zstd_magic(header: &[u8]) -> bool {
    header.starts_with(b"\x28\xb5\x2f\xfd") || skippable(header)
}

fn skippable(header: &[u8]) -> bool {
    matches!(header, [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..])
}

enum ZstdState<R: BufRead> {
    BetweenFrames(R, FrameDecoder),
    Reading(StreamingDecoder<R, FrameDecoder>),
}

struct Zstd<R: BufRead> {
    state: Option<ZstdState<R>>,
}

impl<R: BufRead> Read for Zstd<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while let Some(state) = self.state.take() {
            match state {
                ZstdState::BetweenFrames(mut source, frame) => {
                    while skippable(source.fill_buf()?) {
                        let mut header = [0; 8];
                        source.read_exact(&mut header)?;
                        let length = u64::from(u32::from_le_bytes([
                            header[4], header[5], header[6], header[7],
                        ]));
                        if io::copy(&mut (&mut source).take(length), &mut io::sink())? != length {
                            return Err(io::ErrorKind::UnexpectedEof.into());
                        }
                    }
                    if source.fill_buf()?.is_empty() {
                        return Ok(0);
                    }
                    let decoder = StreamingDecoder::new_with_decoder(source, frame)
                        .map_err(io::Error::other)?;
                    self.state = Some(ZstdState::Reading(decoder));
                }
                ZstdState::Reading(mut decoder) => {
                    let count = decoder.read(buffer)?;
                    if count > 0 {
                        self.state = Some(ZstdState::Reading(decoder));
                        return Ok(count);
                    }
                    let (source, frame) = decoder.into_parts();
                    self.state = Some(ZstdState::BetweenFrames(source, frame));
                }
            }
        }
        Ok(0)
    }
}
