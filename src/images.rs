// SPDX-License-Identifier: Apache-2.0

use std::io::Cursor;
use std::sync::Arc;

use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

use crate::domain::{MAX_IMAGE_PIXELS, MAX_PAYLOAD_BYTES};
use crate::store::{Result, StoreError};

#[derive(Debug, Clone)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Immutable proof of a fully validated image; it can be borrowed and reused
/// by prepared insertion without decoding or hashing again.
#[derive(Debug)]
pub struct ValidatedImage {
    input: ImageInput,
    dimensions: (u32, u32),
    thumbnail: Thumbnail,
}

#[derive(Debug, Clone)]
pub struct ImageInput {
    bytes: Arc<[u8]>,
    mime: String,
    hash: String,
}

impl ValidatedImage {
    pub fn bytes(&self) -> &[u8] {
        &self.input.bytes
    }
    pub fn mime(&self) -> &str {
        &self.input.mime
    }
    pub fn hash(&self) -> &str {
        &self.input.hash
    }
    pub fn dimensions(&self) -> (u32, u32) {
        self.dimensions
    }
    pub fn thumbnail(&self) -> &Thumbnail {
        &self.thumbnail
    }
}

impl ImageInput {
    pub fn hash(&self) -> &str {
        &self.hash
    }
    pub fn byte_len(&self) -> u64 {
        self.bytes.len() as u64
    }
    pub fn validate(self) -> Result<ValidatedImage> {
        validate_input(self)
    }
}

pub fn inspect(bytes: Vec<u8>, mime: String) -> Result<ImageInput> {
    reader(&bytes, &mime)?;
    let hash = crate::domain::content_hash(&bytes);
    Ok(ImageInput {
        bytes: bytes.into(),
        mime,
        hash,
    })
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 8);
    limits.max_image_width = Some(MAX_IMAGE_PIXELS as u32);
    limits.max_image_height = Some(MAX_IMAGE_PIXELS as u32);
    limits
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
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits());
    Ok(reader)
}

pub fn dimensions(bytes: &[u8], mime: &str) -> Result<(u32, u32)> {
    Ok(inspect_dimensions(bytes, mime)?.dimensions)
}

struct ImageLayout {
    dimensions: (u32, u32),
    frames: u64,
    webp_animated: bool,
}

fn inspect_dimensions(bytes: &[u8], mime: &str) -> Result<ImageLayout> {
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
    if mime == "image/png" {
        let decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(bytes), limits())
            .map_err(|_| StoreError::InvalidImage("invalid PNG data"))?;
        if decoder
            .is_apng()
            .map_err(|_| StoreError::InvalidImage("invalid PNG animation"))?
        {
            return Err(StoreError::InvalidImage("animated PNG is not supported"));
        }
    }
    let mut frames = 1;
    let mut webp_animated = false;
    if mime == "image/gif" {
        frames = check_gif(bytes)?;
        check_work(dimensions, frames)?;
    }
    if mime == "image/webp" {
        if bytes.len() < 12
            || u64::from(u32::from_le_bytes(bytes[4..8].try_into().unwrap())) + 8
                != bytes.len() as u64
        {
            return Err(StoreError::InvalidImage("invalid WebP container"));
        }
        let (count, animated) = check_webp_chunks(&bytes[12..], dimensions, true)?;
        frames = count;
        webp_animated = animated;
        check_work(dimensions, frames)?;
    }
    Ok(ImageLayout {
        dimensions,
        frames,
        webp_animated,
    })
}

fn u24(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

fn check_webp_chunks(
    mut bytes: &[u8],
    expected: (u32, u32),
    allow_frames: bool,
) -> Result<(u64, bool)> {
    let invalid = || StoreError::InvalidImage("invalid WebP structure or frame dimensions");
    let mut found = false;
    let mut frames = 0;
    let mut animated = false;
    let mut extended = false;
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
                    || extended
                    || found
                    || payload.len() != 10
                    || (u24(&payload[4..7]) + 1, u24(&payload[7..10]) + 1) != expected
                {
                    return Err(invalid());
                }
                extended = true;
                animated = payload[0] & 2 != 0;
            }
            b"ANMF" => {
                if !allow_frames || !animated || payload.len() < 16 {
                    return Err(invalid());
                }
                let left = u24(&payload[..3]) * 2;
                let top = u24(&payload[3..6]) * 2;
                let width = u24(&payload[6..9]) + 1;
                let height = u24(&payload[9..12]) + 1;
                if left + width > expected.0 || top + height > expected.1 {
                    return Err(invalid());
                }
                let _ = check_webp_chunks(&payload[16..], (width, height), false)?;
                frames += 1;
                check_work(expected, frames)?;
                found = true;
            }
            b"VP8 " => {
                if found
                    || animated
                    || payload.len() < 10
                    || payload[0] & 1 != 0
                    || payload[3..6] != [0x9d, 0x01, 0x2a]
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
                if found || animated || payload.len() < 5 || payload[0] != 0x2f {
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
    if !found || (animated && frames == 0) {
        return Err(invalid());
    }
    Ok((frames.max(1), animated))
}

fn check_gif(bytes: &[u8]) -> Result<u64> {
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
    let canvas = (u32::from(decoder.width()), u32::from(decoder.height()));
    let mut frames = 0;
    while let Some(frame) = decoder.read_next_frame().map_err(|_| invalid())? {
        if frame.width == 0 || frame.height == 0 {
            return Err(invalid());
        }
        frames += 1;
        check_work(canvas, frames)?;
    }
    if frames == 0 {
        return Err(invalid());
    }
    Ok(frames)
}

fn check_work((width, height): (u32, u32), frames: u64) -> Result<()> {
    if u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(frames))
        .is_none_or(|pixels| pixels > MAX_IMAGE_PIXELS)
    {
        return Err(StoreError::InvalidImage(
            "cumulative image pixels exceed limit",
        ));
    }
    Ok(())
}

fn make_thumbnail(image: DynamicImage) -> Thumbnail {
    let rgba = image
        .thumbnail(image.width().min(256), image.height().min(256))
        .to_rgba8();
    Thumbnail {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    }
}

pub fn validate(bytes: Vec<u8>, mime: String) -> Result<ValidatedImage> {
    inspect(bytes, mime)?.validate()
}

fn validate_input(input: ImageInput) -> Result<ValidatedImage> {
    let bytes = &input.bytes;
    let mime = &input.mime;
    let layout = inspect_dimensions(bytes, mime)?;
    let dimensions = layout.dimensions;
    let frame_count = layout.frames;
    let invalid = || StoreError::InvalidImage("invalid compressed image frame");
    let thumbnail = if mime == "image/gif" {
        validate_gif(bytes, dimensions, frame_count)?
    } else if mime == "image/webp" {
        let mut decoder =
            image::codecs::webp::WebPDecoder::new(Cursor::new(&bytes)).map_err(|_| invalid())?;
        decoder.set_limits(limits()).map_err(|_| invalid())?;
        if decoder.has_animation() != layout.webp_animated {
            return Err(invalid());
        }
        if layout.webp_animated {
            let mut frames = decoder.into_frames();
            let mut first = None;
            for count in 1..=frame_count {
                check_work(dimensions, count)?;
                let frame = frames.next().ok_or_else(invalid)?.map_err(|_| invalid())?;
                if frame.buffer().dimensions() != dimensions {
                    return Err(invalid());
                }
                if first.is_none() {
                    first = Some(make_thumbnail(DynamicImage::ImageRgba8(
                        frame.into_buffer(),
                    )));
                }
            }
            first.ok_or_else(invalid)?
        } else {
            make_thumbnail(DynamicImage::from_decoder(decoder).map_err(|_| invalid())?)
        }
    } else {
        make_thumbnail(reader(bytes, mime)?.decode().map_err(|_| invalid())?)
    };
    Ok(ValidatedImage {
        input,
        dimensions,
        thumbnail,
    })
}

fn validate_gif(bytes: &[u8], dimensions: (u32, u32), frame_count: u64) -> Result<Thumbnail> {
    let invalid = || StoreError::InvalidImage("invalid compressed GIF frame");
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::Indexed);
    options.check_frame_consistency(true);
    options.check_lzw_end_code(true);
    options.set_memory_limit(gif::MemoryLimit::Bytes(
        MAX_IMAGE_PIXELS.try_into().unwrap(),
    ));
    let mut decoder = options
        .read_info(Cursor::new(bytes))
        .map_err(|_| invalid())?;
    let global = decoder.global_palette().map(ToOwned::to_owned);
    let mut first = None;
    for count in 1..=frame_count {
        check_work(dimensions, count)?;
        let frame = decoder
            .read_next_frame()
            .map_err(|_| invalid())?
            .ok_or_else(invalid)?;
        let palette = frame
            .palette
            .as_deref()
            .or(global.as_deref())
            .ok_or_else(invalid)?;
        if frame
            .buffer
            .iter()
            .any(|index| usize::from(*index) * 3 + 2 >= palette.len())
        {
            return Err(invalid());
        }
        if first.is_none() {
            let mut canvas = image::RgbaImage::new(dimensions.0, dimensions.1);
            for (position, index) in frame.buffer.iter().enumerate() {
                let color = usize::from(*index) * 3;
                let alpha = if frame.transparent == Some(*index) {
                    0
                } else {
                    255
                };
                canvas.put_pixel(
                    u32::from(frame.left) + position as u32 % u32::from(frame.width),
                    u32::from(frame.top) + position as u32 / u32::from(frame.width),
                    image::Rgba([
                        palette[color],
                        palette[color + 1],
                        palette[color + 2],
                        alpha,
                    ]),
                );
            }
            first = Some(make_thumbnail(DynamicImage::ImageRgba8(canvas)));
        }
        if decoder.fill_buffer(&mut [0]).map_err(|_| invalid())? {
            return Err(invalid());
        }
    }
    if decoder.next_frame_info().map_err(|_| invalid())?.is_some() {
        return Err(invalid());
    }
    first.ok_or_else(invalid)
}

pub fn thumbnail(bytes: &[u8], mime: &str) -> Result<Thumbnail> {
    Ok(validate(bytes.to_vec(), mime.to_owned())?.thumbnail)
}
