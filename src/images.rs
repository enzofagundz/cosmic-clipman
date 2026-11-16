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
    if mime != "image/png"
        || bytes.len() > MAX_PAYLOAD_BYTES
        || image::guess_format(bytes).ok() != Some(ImageFormat::Png)
    {
        return Err(StoreError::InvalidImage("unsupported or oversized image"));
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 8);
    limits.max_image_width = Some(MAX_IMAGE_PIXELS as u32);
    limits.max_image_height = Some(MAX_IMAGE_PIXELS as u32);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    reader.limits(limits);
    Ok(reader)
}

pub fn dimensions(bytes: &[u8], mime: &str) -> Result<(u32, u32)> {
    let dimensions = reader(bytes, mime)?
        .into_dimensions()
        .map_err(|_| StoreError::InvalidImage("invalid image header"))?;
    let (width, height) = dimensions;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(StoreError::InvalidImage("image dimensions exceed limit"));
    }
    Ok(dimensions)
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
