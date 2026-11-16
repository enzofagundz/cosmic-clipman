use std::io::Cursor;

use image::{ImageFormat, ImageReader, Limits};

use crate::domain::{MAX_IMAGE_PIXELS, MAX_PAYLOAD_BYTES};
use crate::store::{Result, StoreError};

#[derive(Debug, Clone)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn reader<'a>(bytes: &'a [u8], mime: &str) -> Result<ImageReader<Cursor<&'a [u8]>>> {
    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/webp" => ImageFormat::WebP,
        "image/gif" => ImageFormat::Gif,
        _ => return Err(StoreError::InvalidImage("unsupported image MIME")),
    };
    if bytes.len() > MAX_PAYLOAD_BYTES || image::guess_format(bytes).ok() != Some(format) {
        return Err(StoreError::InvalidImage("unsupported or oversized image"));
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 8);
    limits.max_image_width = Some(MAX_IMAGE_PIXELS as u32);
    limits.max_image_height = Some(MAX_IMAGE_PIXELS as u32);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    Ok(reader)
}

pub fn dimensions(bytes: &[u8], mime: &str) -> Result<(u32, u32)> {
    if mime == "image/jpeg" && !bytes.ends_with(&[0xff, 0xd9]) {
        return Err(StoreError::InvalidImage("incomplete JPEG image"));
    }
    let dimensions = reader(bytes, mime)?
        .into_dimensions()
        .map_err(|_| StoreError::InvalidImage("invalid image header"))?;
    let (width, height) = dimensions;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(StoreError::InvalidImage("image dimensions exceed limit"));
    }
    if mime == "image/gif" {
        check_gif(bytes)?;
    }
    if mime == "image/webp" {
        if bytes.len() < 12
            || u64::from(u32::from_le_bytes(bytes[4..8].try_into().unwrap())) + 8
                != bytes.len() as u64
        {
            return Err(StoreError::InvalidImage("invalid WebP container"));
        }
        check_webp_chunks(&bytes[12..], dimensions, true)?;
    }
    Ok(dimensions)
}

fn u24(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

fn check_webp_chunks(mut bytes: &[u8], expected: (u32, u32), allow_frames: bool) -> Result<()> {
    let invalid = || StoreError::InvalidImage("invalid WebP structure or frame dimensions");
    let mut found = false;
    while !bytes.is_empty() {
        if bytes.len() < 8 {
            return Err(invalid());
        }
        let size = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let end = 8usize.checked_add(size).ok_or_else(invalid)?;
        let payload = bytes.get(8..end).ok_or_else(invalid)?;
        match &bytes[..4] {
            b"VP8X" => {
                if !allow_frames
                    || payload.len() != 10
                    || (u24(&payload[4..7]) + 1, u24(&payload[7..10]) + 1) != expected
                {
                    return Err(invalid());
                }
            }
            b"ANMF" => {
                if !allow_frames || payload.len() < 16 {
                    return Err(invalid());
                }
                let left = u24(&payload[..3]) * 2;
                let top = u24(&payload[3..6]) * 2;
                let width = u24(&payload[6..9]) + 1;
                let height = u24(&payload[9..12]) + 1;
                if left + width > expected.0 || top + height > expected.1 {
                    return Err(invalid());
                }
                check_webp_chunks(&payload[16..], (width, height), false)?;
                found = true;
            }
            b"VP8 " => {
                if payload.len() < 10 || payload[0] & 1 != 0 || payload[3..6] != [0x9d, 0x01, 0x2a]
                {
                    return Err(invalid());
                }
                let width =
                    u32::from(u16::from_le_bytes(payload[6..8].try_into().unwrap()) & 0x3fff);
                let height =
                    u32::from(u16::from_le_bytes(payload[8..10].try_into().unwrap()) & 0x3fff);
                if (width, height) != expected {
                    return Err(invalid());
                }
                found = true;
            }
            b"VP8L" => {
                if payload.len() < 5 || payload[0] != 0x2f {
                    return Err(invalid());
                }
                let bits = u32::from_le_bytes(payload[1..5].try_into().unwrap());
                if (1 + (bits & 0x3fff), 1 + ((bits >> 14) & 0x3fff)) != expected {
                    return Err(invalid());
                }
                found = true;
            }
            _ => {}
        }
        let padded = end.checked_add(size % 2).ok_or_else(invalid)?;
        bytes = bytes.get(padded..).ok_or_else(invalid)?;
    }
    if !found {
        return Err(invalid());
    }
    Ok(())
}

fn check_gif(bytes: &[u8]) -> Result<()> {
    let invalid = || StoreError::InvalidImage("invalid GIF structure");
    if bytes.last() != Some(&0x3b) {
        return Err(invalid());
    }
    let mut options = gif::DecodeOptions::new();
    options.check_frame_consistency(true);
    options.skip_frame_decoding(true);
    options.set_memory_limit(gif::MemoryLimit::Bytes(
        (MAX_PAYLOAD_BYTES as u64).try_into().unwrap(),
    ));
    let mut decoder = options
        .read_info(Cursor::new(bytes))
        .map_err(|_| invalid())?;
    let mut frames = 0;
    while let Some(frame) = decoder.read_next_frame().map_err(|_| invalid())? {
        if frame.width == 0 || frame.height == 0 {
            return Err(invalid());
        }
        frames += 1;
    }
    if frames == 0 {
        return Err(invalid());
    }
    Ok(())
}

pub fn thumbnail(bytes: &[u8], mime: &str) -> Result<Thumbnail> {
    dimensions(bytes, mime)?;
    let image = reader(bytes, mime)?
        .decode()
        .map_err(|_| StoreError::InvalidImage("invalid image data"))?;
    let rgba = image
        .thumbnail(image.width().min(256), image.height().min(256))
        .to_rgba8();
    Ok(Thumbnail {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}
