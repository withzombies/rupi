//! Inputs shared by print mode, the terminal editor and queued turns.
use anyhow::{Context, Result, bail, ensure};
use image::ImageDecoder;
use image::{DynamicImage, ImageFormat, ImageReader, Limits, RgbaImage};
use rupi::{Image, discovery::Choice};
use std::{
    fs::File,
    io::{Cursor, Read},
    path::Path,
};

pub const MAX_IMAGES: usize = 4;
const MAX_FILE: u64 = 20 * 1024 * 1024;
fn dimensions(w: u32, h: u32) -> Result<()> {
    ensure!(
        w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 32_000_000 && w.max(h) <= 16384,
        "image too large (32 MP limit)"
    );
    Ok(())
}
fn encode(mut image: DynamicImage) -> Result<Image> {
    dimensions(image.width(), image.height())?;
    if image.width().max(image.height()) > 2048 {
        image = image.thumbnail(2048, 2048)
    }
    let mut buf = Cursor::new(Vec::new());
    image.write_to(&mut buf, ImageFormat::Png)?;
    if buf.get_ref().len() <= Image::MAX_BYTES {
        return Image::new("image/png", buf.get_ref());
    }
    let mut jpg = vec![];
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 88)
        .encode_image(&image.to_rgb8())?;
    Image::new("image/jpeg", &jpg)
}
pub fn read_image(path: &Path) -> Result<Image> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = File::options()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW)
        .open(path)
        .context("open a regular image file, not a symlink")?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= MAX_FILE,
        "expected an image file up to 20 MiB"
    );
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_FILE, "image too large");
    let reader = || ImageReader::new(Cursor::new(&bytes)).with_guessed_format();
    let (w, h) = reader()?.into_dimensions()?;
    dimensions(w, h)?;
    let mut r = reader()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(160 * 1024 * 1024);
    r.limits(limits);
    let mut decoded = r.into_decoder()?;
    let orientation = decoded.orientation()?;
    let mut image = DynamicImage::from_decoder(decoded)?;
    image.apply_orientation(orientation);
    encode(image)
}

pub fn pixels(width: u32, height: u32, rgba: Vec<u8>) -> Result<Image> {
    dimensions(width, height)?;
    let pixels = RgbaImage::from_raw(width, height, rgba).context("invalid clipboard pixels")?;
    encode(DynamicImage::ImageRgba8(pixels))
}

pub fn validate(choice: Option<&Choice>, count: usize) -> Result<()> {
    if count == 0 {
        return Ok(());
    }
    ensure!(count <= MAX_IMAGES, "Up to four images per prompt");
    match choice.context("Select a model first")?.vision {
        Some(true) => Ok(()),
        Some(false) => bail!("Text-only model · select a vision model"),
        None => bail!("Vision unknown · use /vision on or --vision to confirm"),
    }
}

/// A caption can contain indentation or a final newline. Only replace a
/// completely blank message with an image attached.
pub fn caption(text: &str, count: usize) -> &str {
    if count > 0 && text.trim().is_empty() {
        "Describe the attached images."
    } else {
        text
    }
}

#[cfg(test)]
mod tests;
