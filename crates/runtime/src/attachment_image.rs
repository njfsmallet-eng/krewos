//! Upload-time normalization of image attachments: bound the pixel size, apply the EXIF
//! orientation, and drop metadata, so every later turn sends a small, upright, anonymous copy.
//!
//! Decoding is the only place untrusted pixels are parsed: header dimensions are checked against
//! [`Limits`] before any pixel buffer is allocated, and callers run this off the async workers.

use std::borrow::Cow;
use std::io::Cursor;

use image::codecs::gif::GifDecoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits,
};
use krewos_web::composer::{IMAGE_ATTACHMENT_MAX_DECODE_PX, IMAGE_ATTACHMENT_MAX_EDGE_PX};

/// Quality of re-encoded JPEG copies.
pub const JPEG_QUALITY: u8 = 85;

/// Most memory one decode may allocate.
const MAX_DECODE_ALLOC_BYTES: u64 = 512 * 1024 * 1024;
const MAX_GIF_FRAMES: usize = 512;
const MAX_GIF_CUMULATIVE_PIXELS: u64 = 64_000_000;

/// The bytes to store, and their format (which may differ from the upload).
#[derive(Debug)]
pub struct NormalizedImage<'a> {
    pub mime: &'static str,
    pub bytes: Cow<'a, [u8]>,
}

#[derive(Debug, thiserror::Error)]
pub enum NormalizeError {
    #[error(
        "image is wider or taller than {IMAGE_ATTACHMENT_MAX_DECODE_PX} px, or too large to decode"
    )]
    TooLarge,
    #[error("image cannot be decoded: {0}")]
    Unreadable(String),
}

impl From<ImageError> for NormalizeError {
    fn from(err: ImageError) -> Self {
        Self::Unreadable(err.to_string())
    }
}

fn format_of(mime: &str) -> Option<ImageFormat> {
    match mime {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::WebP),
        _ => None,
    }
}

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(IMAGE_ATTACHMENT_MAX_DECODE_PX);
    limits.max_image_height = Some(IMAGE_ATTACHMENT_MAX_DECODE_PX);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits
}

/// Normalize an upload whose signature already matched `sniffed_mime`.
///
/// - Longest side above [`IMAGE_ATTACHMENT_MAX_EDGE_PX`]: resized (aspect ratio kept).
/// - EXIF orientation: applied. EXIF, XMP or IPTC present: re-encoded without them.
/// - Otherwise, and for every GIF (animation would be lost): the original bytes.
///
/// PNG stays PNG; JPEG becomes JPEG; WebP becomes PNG when it has alpha, JPEG otherwise.
pub fn normalize_image<'a>(
    sniffed_mime: &'static str,
    bytes: &'a [u8],
) -> Result<NormalizedImage<'a>, NormalizeError> {
    let format = format_of(sniffed_mime)
        .ok_or_else(|| NormalizeError::Unreadable(format!("unexpected type {sniffed_mime}")))?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(decode_limits());
    let mut decoder = match reader.into_decoder() {
        Ok(decoder) => decoder,
        Err(ImageError::Limits(_)) => return Err(NormalizeError::TooLarge),
        Err(err) => return Err(err.into()),
    };
    let (width, height) = decoder.dimensions();
    let untouched = NormalizedImage {
        mime: sniffed_mime,
        bytes: Cow::Borrowed(bytes),
    };
    if format == ImageFormat::Gif {
        validate_gif_animation(bytes)?;
        return Ok(untouched);
    }
    let orientation = decoder.orientation()?;
    let has_metadata = decoder.exif_metadata()?.is_some()
        || decoder.xmp_metadata()?.is_some()
        || decoder.iptc_metadata()?.is_some()
        || has_trailing_or_ancillary_payload(format, bytes);
    let oversized = width.max(height) > IMAGE_ATTACHMENT_MAX_EDGE_PX;
    if !oversized && !has_metadata && orientation == Orientation::NoTransforms {
        // Still decode: a valid header over corrupt pixels must not be stored.
        DynamicImage::from_decoder(decoder)?;
        return Ok(untouched);
    }

    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    if oversized {
        image = image.resize(
            IMAGE_ATTACHMENT_MAX_EDGE_PX,
            IMAGE_ATTACHMENT_MAX_EDGE_PX,
            FilterType::CatmullRom,
        );
    }
    let as_png = match format {
        ImageFormat::Png => true,
        ImageFormat::WebP => image.color().has_alpha(),
        _ => false,
    };
    let mut out = Vec::new();
    if as_png {
        image.write_with_encoder(PngEncoder::new(&mut out))?;
        Ok(NormalizedImage {
            mime: "image/png",
            bytes: Cow::Owned(out),
        })
    } else {
        DynamicImage::ImageRgb8(image.to_rgb8())
            .write_with_encoder(JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY))?;
        Ok(NormalizedImage {
            mime: "image/jpeg",
            bytes: Cow::Owned(out),
        })
    }
}

fn validate_gif_animation(bytes: &[u8]) -> Result<(), NormalizeError> {
    let mut decoder = match GifDecoder::new(Cursor::new(bytes)) {
        Ok(decoder) => decoder,
        Err(ImageError::Limits(_)) => return Err(NormalizeError::TooLarge),
        Err(err) => return Err(err.into()),
    };
    if let Err(err) = decoder.set_limits(decode_limits()) {
        return match err {
            ImageError::Limits(_) => Err(NormalizeError::TooLarge),
            other => Err(other.into()),
        };
    }
    let mut frames = 0usize;
    let mut cumulative_pixels = 0u64;
    for frame_res in decoder.into_frames() {
        let frame = match frame_res {
            Ok(frame) => frame,
            Err(ImageError::Limits(_)) => return Err(NormalizeError::TooLarge),
            Err(err) => return Err(err.into()),
        };
        frames += 1;
        if frames > MAX_GIF_FRAMES {
            return Err(NormalizeError::TooLarge);
        }
        let (w, h) = frame.buffer().dimensions();
        cumulative_pixels =
            cumulative_pixels.saturating_add(u64::from(w).saturating_mul(u64::from(h)));
        if cumulative_pixels > MAX_GIF_CUMULATIVE_PIXELS {
            return Err(NormalizeError::TooLarge);
        }
    }
    Ok(())
}

fn has_trailing_or_ancillary_payload(format: ImageFormat, bytes: &[u8]) -> bool {
    match format {
        ImageFormat::Png => !png_is_clean(bytes),
        ImageFormat::Jpeg => !jpeg_is_clean(bytes),
        _ => false,
    }
}

fn trailing_looks_like_polyglot(trailing: &[u8]) -> bool {
    !trailing.is_empty()
        && (trailing.contains(&b'<')
            || trailing
                .windows(4)
                .any(|w| w == b"PK\x03\x04" || w == b"%PDF"))
}

fn png_is_clean(bytes: &[u8]) -> bool {
    const SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if !bytes.starts_with(SIG) {
        return false;
    }
    let mut pos = SIG.len();
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let Some(next) = pos.checked_add(12).and_then(|v| v.checked_add(len)) else {
            return false;
        };
        if next > bytes.len() {
            return false;
        }
        match kind {
            b"IHDR" | b"PLTE" | b"IDAT" | b"tRNS" | b"gAMA" | b"cHRM" | b"sRGB" | b"pHYs"
            | b"bKGD" => {}
            b"IEND" => return !trailing_looks_like_polyglot(&bytes[next..]),
            _ => return false,
        }
        pos = next;
    }
    false
}

fn jpeg_is_clean(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return false;
    }
    let mut pos = 2usize;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            return false;
        }
        let marker = bytes[pos];
        pos += 1;
        match marker {
            0x00 | 0x01 | 0xD0..=0xD8 => continue,
            0xD9 => return !trailing_looks_like_polyglot(&bytes[pos..]),
            0xDA => {
                // Scan entropy-coded data until the next unescaped marker (excluding RST0..7).
                if pos + 2 > bytes.len() {
                    return false;
                }
                let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                if seg_len < 2 || pos + seg_len > bytes.len() {
                    return false;
                }
                pos += seg_len;
                while pos < bytes.len() {
                    if bytes[pos] != 0xFF {
                        pos += 1;
                        continue;
                    }
                    let mut ff_end = pos + 1;
                    while ff_end < bytes.len() && bytes[ff_end] == 0xFF {
                        ff_end += 1;
                    }
                    if ff_end >= bytes.len() {
                        return false;
                    }
                    let next_marker = bytes[ff_end];
                    if next_marker == 0x00 || (0xD0..=0xD7).contains(&next_marker) {
                        pos = ff_end + 1;
                    } else {
                        pos = ff_end - 1;
                        break;
                    }
                }
            }
            // Disallow COM (0xFE) and non-JFIF APP1..APP15 (0xE1..0xEF).
            0xFE | 0xE1..=0xEF => return false,
            _ => {
                if pos + 2 > bytes.len() {
                    return false;
                }
                let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                if seg_len < 2 || pos + seg_len > bytes.len() {
                    return false;
                }
                pos += seg_len;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{GenericImageView, ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage};

    fn gradient(width: u32, height: u32) -> RgbImage {
        RgbImage::from_fn(width, height, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        })
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(gradient(width, height))
            .write_with_encoder(PngEncoder::new(&mut out))
            .unwrap();
        out
    }

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(gradient(width, height))
            .write_with_encoder(JpegEncoder::new_with_quality(&mut out, 90))
            .unwrap();
        out
    }

    /// A JPEG carrying an EXIF APP1 segment with only the Orientation tag.
    fn jpeg_with_orientation(width: u32, height: u32, orientation: u8) -> Vec<u8> {
        let plain = jpeg(width, height);
        let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
        tiff.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, orientation, 0, 0]);
        tiff.extend_from_slice(&[0, 0, 0, 0]);
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(&tiff);
        let len = (payload.len() + 2) as u16;
        let mut out = plain[..2].to_vec();
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&payload);
        out.extend_from_slice(&plain[2..]);
        out
    }

    fn webp(width: u32, height: u32, alpha: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut out);
        if alpha {
            let img = RgbaImage::from_pixel(width, height, Rgba([10, 20, 30, 100]));
            encoder
                .write_image(img.as_raw(), width, height, image::ExtendedColorType::Rgba8)
                .unwrap();
        } else {
            let img = gradient(width, height);
            encoder
                .write_image(img.as_raw(), width, height, image::ExtendedColorType::Rgb8)
                .unwrap();
        }
        out
    }

    fn gif(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let img = RgbaImage::from_pixel(width, height, Rgba([200, 0, 0, 255]));
        image::codecs::gif::GifEncoder::new(&mut out)
            .encode(img.as_raw(), width, height, image::ExtendedColorType::Rgba8)
            .unwrap();
        out
    }

    fn decode(bytes: &[u8]) -> DynamicImage {
        image::load_from_memory(bytes).unwrap()
    }

    fn exif_of(bytes: &[u8], format: ImageFormat) -> Option<Vec<u8>> {
        ImageReader::with_format(Cursor::new(bytes), format)
            .into_decoder()
            .unwrap()
            .exif_metadata()
            .unwrap()
    }

    #[test]
    fn large_png_and_jpeg_are_bounded_to_the_max_edge_keeping_aspect_ratio() {
        for (mime, bytes) in [
            ("image/png", png(4000, 3000)),
            ("image/jpeg", jpeg(4000, 3000)),
        ] {
            let out = normalize_image(mime, &bytes).unwrap();
            assert_eq!(out.mime, mime);
            assert!(matches!(out.bytes, Cow::Owned(_)), "{mime}");
            assert_eq!(decode(&out.bytes).dimensions(), (1568, 1176), "{mime}");
        }
    }

    #[test]
    fn portrait_images_are_bounded_on_their_height() {
        let bytes = jpeg(3000, 4000);
        let out = normalize_image("image/jpeg", &bytes).unwrap();
        assert_eq!(decode(&out.bytes).dimensions(), (1176, 1568));
    }

    #[test]
    fn small_clean_images_are_kept_byte_for_byte() {
        for (mime, bytes) in [
            ("image/png", png(800, 600)),
            ("image/jpeg", jpeg(800, 600)),
            ("image/webp", webp(64, 48, false)),
            ("image/png", png(1568, 10)),
        ] {
            let out = normalize_image(mime, &bytes).unwrap();
            assert_eq!(out.mime, mime);
            assert_eq!(&*out.bytes, &bytes[..], "{mime}");
        }
    }

    #[test]
    fn gifs_are_kept_untouched_even_when_large() {
        let bytes = gif(2000, 20);
        let out = normalize_image("image/gif", &bytes).unwrap();
        assert_eq!(out.mime, "image/gif");
        assert_eq!(&*out.bytes, &bytes[..]);
    }

    #[test]
    fn exif_orientation_is_applied_and_the_exif_dropped() {
        let bytes = jpeg_with_orientation(600, 400, 6);
        assert!(
            exif_of(&bytes, ImageFormat::Jpeg).is_some(),
            "fixture has EXIF"
        );
        let out = normalize_image("image/jpeg", &bytes).unwrap();
        assert_eq!(out.mime, "image/jpeg");
        assert_eq!(decode(&out.bytes).dimensions(), (400, 600));
        assert_eq!(exif_of(&out.bytes, ImageFormat::Jpeg), None);
    }

    #[test]
    fn exif_without_rotation_is_still_dropped() {
        let bytes = jpeg_with_orientation(60, 40, 1);
        let out = normalize_image("image/jpeg", &bytes).unwrap();
        assert_eq!(decode(&out.bytes).dimensions(), (60, 40));
        assert_eq!(exif_of(&out.bytes, ImageFormat::Jpeg), None);
    }

    #[test]
    fn webp_becomes_png_with_alpha_and_jpeg_without() {
        let alpha = webp(2000, 100, true);
        let out = normalize_image("image/webp", &alpha).unwrap();
        assert_eq!(out.mime, "image/png");
        let decoded = decode(&out.bytes);
        assert_eq!(decoded.dimensions(), (1568, 78));
        assert!(decoded.color().has_alpha());

        let opaque = webp(2000, 100, false);
        let out = normalize_image("image/webp", &opaque).unwrap();
        assert_eq!(out.mime, "image/jpeg");
        assert_eq!(decode(&out.bytes).dimensions(), (1568, 78));
    }

    /// A PNG whose IHDR announces `width` x `height` and carries no pixels.
    fn png_header_only(width: u32, height: u32) -> Vec<u8> {
        let mut ihdr = b"IHDR".to_vec();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let crc = crc32(&ihdr);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&crc.to_be_bytes());
        out
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn decompression_bombs_are_refused_from_the_header() {
        let bytes = png_header_only(100_000, 100_000);
        assert!(
            matches!(
                normalize_image("image/png", &bytes),
                Err(NormalizeError::TooLarge)
            ),
            "a 100 000 px header must be refused before decoding"
        );
    }

    #[test]
    fn corrupt_pixels_behind_a_valid_header_are_unreadable() {
        let full = png(64, 64);
        for bytes in [png_header_only(64, 64), full[..full.len() / 2].to_vec()] {
            assert!(
                matches!(
                    normalize_image("image/png", &bytes),
                    Err(NormalizeError::Unreadable(_))
                ),
                "truncated PNG must be unreadable"
            );
        }
        let jpeg = jpeg(64, 64);
        assert!(matches!(
            normalize_image("image/jpeg", &jpeg[..40]),
            Err(NormalizeError::Unreadable(_))
        ));
    }

    #[test]
    fn polyglot_chunks_comments_and_trailing_bytes_are_stripped() {
        let mut clean_png = png(40, 40);
        // Append trailing HTML payload after IEND -> must re-encode cleanly without trailing bytes.
        clean_png.extend_from_slice(b"<script>alert(1)</script>");
        let out_png = normalize_image("image/png", &clean_png).unwrap();
        assert_eq!(out_png.mime, "image/png");
        assert_ne!(&*out_png.bytes, &clean_png[..]);
        assert!(png_is_clean(&out_png.bytes));

        let mut clean_jpeg = jpeg(40, 40);
        clean_jpeg.extend_from_slice(b"<html><script>alert(1)</script></html>");
        let out_jpeg = normalize_image("image/jpeg", &clean_jpeg).unwrap();
        assert_eq!(out_jpeg.mime, "image/jpeg");
        assert!(jpeg_is_clean(&out_jpeg.bytes));

        // Inject a JPEG COM (0xFF 0xFE) segment immediately after SOI (0xFF 0xD8).
        let base_jpeg = jpeg(40, 40);
        let mut with_com = base_jpeg[..2].to_vec();
        with_com.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x06, b't', b'e', b's', b't']);
        with_com.extend_from_slice(&base_jpeg[2..]);
        let out_com = normalize_image("image/jpeg", &with_com).unwrap();
        assert!(jpeg_is_clean(&out_com.bytes));
    }

    #[test]
    fn gif_frame_count_cap_rejects_oversized_animations() {
        use image::Frame;
        use image::codecs::gif::GifEncoder;
        let mut out = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut out);
            let frame_img = RgbaImage::from_pixel(4, 4, Rgba([1, 2, 3, 255]));
            for _ in 0..(MAX_GIF_FRAMES + 1) {
                encoder.encode_frame(Frame::new(frame_img.clone())).unwrap();
            }
        }
        assert!(matches!(
            normalize_image("image/gif", &out),
            Err(NormalizeError::TooLarge)
        ));
    }
}
