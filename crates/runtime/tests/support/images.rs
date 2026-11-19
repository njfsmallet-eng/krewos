//! Real, decodable image fixtures encoded in memory (uploads are decoded since normalization).
//!
//! Each is small and metadata-free, so the server stores it byte for byte.

#![allow(dead_code)]

use std::io::Cursor;
use std::sync::LazyLock;

use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{DynamicImage, ExtendedColorType, ImageEncoder, Rgb, RgbImage};

fn gradient(width: u32, height: u32) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        Rgb([(x % 256) as u8, (y % 256) as u8, 128])
    })
}

pub fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(gradient(width, height))
        .write_with_encoder(PngEncoder::new(&mut out))
        .unwrap();
    out
}

pub fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    DynamicImage::ImageRgb8(gradient(width, height))
        .write_with_encoder(JpegEncoder::new_with_quality(&mut out, 90))
        .unwrap();
    out
}

pub fn webp(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .write_image(
            gradient(width, height).as_raw(),
            width,
            height,
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

pub fn gif(width: u32, height: u32) -> Vec<u8> {
    let rgba = DynamicImage::ImageRgb8(gradient(width, height)).to_rgba8();
    let mut out = Vec::new();
    GifEncoder::new(&mut out)
        .encode(rgba.as_raw(), width, height, ExtendedColorType::Rgba8)
        .unwrap();
    out
}

/// A decodable PNG of exactly `len` bytes: a 1x1 image followed by bytes after `IEND`.
pub fn png_of_len(len: usize) -> Vec<u8> {
    let mut bytes = png(1, 1);
    assert!(len >= bytes.len());
    bytes.resize(len, 0x42);
    bytes
}

/// Width and height of encoded image bytes.
pub fn dimensions(bytes: &[u8]) -> (u32, u32) {
    image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .unwrap()
        .into_dimensions()
        .unwrap()
}

pub static PNG: LazyLock<Vec<u8>> = LazyLock::new(|| png(2, 2));
pub static JPEG: LazyLock<Vec<u8>> = LazyLock::new(|| jpeg(2, 2));
pub static WEBP: LazyLock<Vec<u8>> = LazyLock::new(|| webp(2, 2));
pub static GIF89: LazyLock<Vec<u8>> = LazyLock::new(|| gif(2, 2));
pub static GIF87: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut bytes = gif(2, 2);
    bytes[..6].copy_from_slice(b"GIF87a");
    bytes
});
pub static GIF: LazyLock<Vec<u8>> = LazyLock::new(|| GIF89.clone());
