//! Turns a stored attachment into MCP content blocks.

use std::io::Cursor;

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, imageops::FilterType};
use serde_json::{Value, json};

use crate::model::Attachment;

/// The image formats agents can view, recognized from the bytes rather than the filename.
fn viewable_format(data: &[u8]) -> Option<ImageFormat> {
    image::guess_format(data).ok().filter(|f| {
        matches!(
            f,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
        )
    })
}

/// The data as text, unless its type or bytes say it is binary.
fn as_text<'a>(mime: &str, data: &'a [u8]) -> Option<&'a str> {
    let binary_type = ["application/pdf", "application/zip", "application/gzip", "application/x-tar"]
        .contains(&mime)
        || mime.starts_with("audio/")
        || mime.starts_with("video/");
    if binary_type || data.contains(&0) {
        return None;
    }
    std::str::from_utf8(data).ok()
}

/// Scales an image down to `max_width`, or returns `None` if it is already narrow enough.
/// A scaled GIF or animated image shows its first frame only.
fn preview(
    data: &[u8],
    format: ImageFormat,
    max_width: u32,
) -> image::ImageResult<Option<(ImageFormat, Vec<u8>)>> {
    let mut decoder = ImageReader::with_format(Cursor::new(data), format).into_decoder()?;
    // Re-encoding drops the EXIF data, so rotate the pixels as it says first.
    let orientation = decoder.orientation()?;
    let mut img = DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    if img.width() <= max_width {
        return Ok(None);
    }
    let height = (u64::from(img.height()) * u64::from(max_width) / u64::from(img.width())).max(1);
    let small = img.resize_exact(max_width, height as u32, FilterType::Lanczos3);

    let out_format = match format {
        ImageFormat::Jpeg => ImageFormat::Jpeg,
        _ => ImageFormat::Png,
    };
    let mut out = Cursor::new(Vec::new());
    small.write_to(&mut out, out_format)?;
    Ok(Some((out_format, out.into_inner())))
}

/// A text block describing the attachment, followed by the file itself.
pub fn attachment_content(
    att: &Attachment,
    data: &[u8],
    max_width: Option<u32>,
) -> Result<Vec<Value>, String> {
    let mut info = format!(
        "Attachment {}: {} ({}, {} bytes), TASK-{}",
        att.id, att.filename, att.mime_type, att.size, att.task_id
    );
    if let Some(comment_id) = att.comment_id {
        info.push_str(&format!(", comment {comment_id}"));
    }

    let body = if let Some(format) = viewable_format(data) {
        let scaled = match max_width {
            Some(width) => preview(data, format, width)
                .map_err(|e| format!("Failed to scale '{}': {e}", att.filename))?,
            None => None,
        };
        let (format, bytes) = match &scaled {
            Some((format, bytes)) => {
                info.push_str(", scaled down");
                (*format, bytes.as_slice())
            }
            None => (format, data),
        };
        json!({ "type": "image", "data": STANDARD.encode(bytes), "mimeType": format.to_mime_type() })
    } else if let Some(text) = as_text(&att.mime_type, data) {
        json!({ "type": "text", "text": text })
    } else {
        json!({
            "type": "resource",
            "resource": {
                "uri": format!("attachment://{}", att.id),
                "mimeType": att.mime_type,
                "blob": STANDARD.encode(data)
            }
        })
    };

    Ok(vec![json!({ "type": "text", "text": info }), body])
}
