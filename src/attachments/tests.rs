use super::*;

#[test]
fn image_validation() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.png");
    std::fs::write(&p, b"fake").unwrap();
    assert!(read_image(&p).is_err());
    RgbaImage::new(12, 7).save(&p).unwrap();
    let image = read_image(&p).unwrap();
    assert_eq!(image.media_type(), "image/png");
    assert!(dimensions(9999, 9999).is_err());
}

#[test]
fn uploaded_files_must_be_regular_images_within_the_read_limit() -> Result<()> {
    let d = tempfile::tempdir()?;
    let image = d.path().join("photo.png");
    let link = d.path().join("link.png");
    RgbaImage::new(1, 2).save(&image)?;
    std::os::unix::fs::symlink(&image, &link)?;
    assert!(read_image(&link).is_err());
    assert!(read_image(d.path()).is_err());
    std::fs::OpenOptions::new()
        .write(true)
        .open(&image)?
        .set_len(MAX_FILE + 1)?;
    assert!(
        read_image(&image)
            .unwrap_err()
            .to_string()
            .contains("20 MiB")
    );
    Ok(())
}

#[test]
fn pasted_pixels_are_checked_before_encoding_and_resized_proportionally() -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    assert!(pixels(0, 2, vec![]).is_err());
    assert!(pixels(3, 1, vec![0; 11]).is_err());
    assert!(pixels(16385, 1, vec![]).is_err());
    let picture = pixels(4096, 8, vec![0; 4096 * 8 * 4])?;
    let bytes = STANDARD.decode(picture.base64())?;
    let size = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .into_dimensions()?;
    assert_eq!(size, (2048, 4));
    Ok(())
}
