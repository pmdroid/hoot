//! Complete workspace files for inspection and delivery. Image decoding
//! runs in a disposable workload process with the daemon's command deadline.
use std::io::{Cursor, Write};
use std::path::Path;

use flate2::{Compression, write::ZlibEncoder};
use hoot_sandbox_protocol::fs::{ExportRequest, MAX_EXPORT_BYTES, MAX_IMAGE_SIDE};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

use super::{Kind, locate, open_dir, read_file};

const MAX_SOURCE_SIDE: u32 = 8192;
const MAX_PIXELS: u32 = 16 * 1024 * 1024;
const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;

/// Returns no partial data or decoder diagnostics on failure.
pub fn export(workspace: &Path, request: &str) -> Option<Vec<u8>> {
    let request: ExportRequest = serde_json::from_str(request).ok()?;
    let (path, cap, _) = request.bounds()?;
    let root = open_dir(workspace).ok()?;
    let (dir, name, kind) = locate(&root, path).ok()?;
    if !matches!(kind, Kind::File { size, .. } if size <= cap) {
        return None;
    }
    let bytes = read_file(&dir, &name, cap).ok()?;
    match request {
        ExportRequest::Image { .. } => pixels(&name, &bytes),
        ExportRequest::Text { .. } => {
            std::str::from_utf8(&bytes).ok()?;
            (!bytes.contains(&0)).then_some(bytes)
        }
    }
}

fn pixels(name: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    let format = image::guess_format(bytes).ok()?;
    if ImageFormat::from_path(name).ok()? != format {
        return None;
    }
    // Decoders can tolerate missing end markers. Require a complete file.
    match format {
        ImageFormat::Png if bytes.ends_with(b"\0\0\0\0IEND\xaeB`\x82") => {}
        ImageFormat::Jpeg if bytes.ends_with(b"\xff\xd9") => {}
        _ => return None,
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_SIDE);
    limits.max_image_height = Some(MAX_SOURCE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || w.checked_mul(h)? > MAX_PIXELS
        || decoder.total_bytes() > MAX_DECODE_BYTES
    {
        return None;
    }
    let orientation = decoder.orientation().ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);

    // A large photo may not compress enough for one guest response. Shrink
    // again rather than returning a truncated stream. Never upscale.
    let mut side = MAX_IMAGE_SIDE;
    loop {
        if image.width().max(image.height()) > side {
            image = image.thumbnail(side, side);
        }
        let mut header = image.width().to_be_bytes().to_vec();
        header.extend(image.height().to_be_bytes());
        let mut output = ZlibEncoder::new(header, Compression::fast());
        output.write_all(&image.to_rgba8()).ok()?;
        let bytes = output.finish().ok()?;
        if bytes.len() <= MAX_EXPORT_BYTES as usize {
            return Some(bytes);
        }
        side /= 2;
        if side == 0 {
            return None;
        }
    }
}
