//! Clipboard access is always initiated by a user action. Never query a remote clipboard.
use super::*;
use anyhow::Context;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::ImageDecoder;
use image::{DynamicImage, ImageFormat, ImageReader, Limits, RgbaImage};
use std::{
    fs::File,
    io::{Cursor, Write},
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
    if buf.get_ref().len() <= 5_000_000 {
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
fn image_path(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|e| {
        matches!(
            e.to_string_lossy().to_ascii_lowercase().as_str(),
            "jpg" | "jpeg" | "png" | "webp" | "gif"
        )
    })
}
/// Rex sends shell-quoted upload paths followed by arbitrary prose. Parse only
/// the leading paths, preserving the rest (including unmatched quotes) verbatim.
pub fn uploads(mut input: &str) -> (Vec<PathBuf>, &str) {
    let mut paths = vec![];
    loop {
        let s = input.trim_start();
        let mut quote = None;
        let mut escaped = false;
        let mut end = s.len();
        for (i, c) in s.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if c == '\\' && quote != Some('\'') {
                escaped = true;
                continue;
            }
            if let Some(q) = quote {
                if c == q {
                    quote = None
                }
            } else if c == '\'' || c == '"' {
                quote = Some(c)
            } else if c.is_whitespace() {
                end = i;
                break;
            }
        }
        let Some(tokens) = shlex::split(&s[..end]) else {
            break;
        };
        let [p] = tokens.as_slice() else { break };
        let p = p.strip_prefix("file://").unwrap_or(p);
        if !Path::new(p).is_absolute() || !image_path(p) {
            break;
        }
        paths.push(PathBuf::from(p));
        input = &s[end..];
        if paths.len() > MAX_IMAGES {
            break;
        }
    }
    (paths, input.trim_start())
}
pub fn normalize(s: &str) -> String {
    clean(&s.replace("\r\n", "\n").replace('\r', "\n"))
}
pub fn code_block(s: &str) -> Option<&str> {
    let mut start = None;
    let mut offset = 0;
    for line in s.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            if let Some(start) = start {
                return Some(&s[start..offset]);
            }
            start = Some(offset + line.len());
        }
        offset += line.len();
    }
    None
}
fn rex() -> bool {
    ["REX_BLOCK", "REX_SESSION"]
        .iter()
        .any(|k| env::var_os(k).is_some())
}
fn remote() -> bool {
    ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY", "MOSH_CONNECTION"]
        .iter()
        .any(|k| env::var_os(k).is_some())
}
fn osc52(s: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(s))
}
fn terminal_copy(s: &str) -> Result<()> {
    ensure!(io::stdout().is_terminal(), "no terminal clipboard");
    ensure!(
        s.len().div_ceil(3) * 4 <= 100_000,
        "too long for terminal copy"
    );
    let mut out = io::stdout().lock();
    out.write_all(osc52(s).as_bytes())?;
    out.flush()?;
    Ok(())
}
pub trait Clipboard {
    fn copy(&mut self, text: &str) -> Result<&'static str>;
    fn paste(&mut self) -> Result<Content>;
}
#[derive(Default)]
pub struct SystemClipboard(Option<arboard::Clipboard>);
#[derive(Clone)]
pub enum Content {
    Text(String),
    Picture(Image),
}
impl SystemClipboard {
    fn local(&mut self) -> Result<&mut arboard::Clipboard> {
        if self.0.is_none() {
            self.0 = Some(arboard::Clipboard::new()?)
        }
        Ok(self.0.as_mut().unwrap())
    }
}
impl Clipboard for SystemClipboard {
    fn copy(&mut self, s: &str) -> Result<&'static str> {
        ensure!(!s.is_empty(), "nothing to copy");
        // A local Rex block can have both a Mac pasteboard and a connected
        // mobile client. Send to both. Never touch a remote host's clipboard.
        let native = !remote() && self.local().is_ok_and(|c| c.set_text(s).is_ok());
        if !native || rex() {
            let terminal = terminal_copy(s);
            if !native {
                terminal?;
                return Ok("Sent to terminal clipboard");
            }
        }
        Ok("Copied")
    }
    fn paste(&mut self) -> Result<Content> {
        ensure!(!remote(), "Use the terminal Paste key or composer");
        let c = self.local()?;
        if let Ok(pic) = c.get_image() {
            let (w, h) = (pic.width.try_into()?, pic.height.try_into()?);
            dimensions(w, h)?;
            let pixels = RgbaImage::from_raw(w, h, pic.bytes.into_owned())
                .context("invalid clipboard pixels")?;
            return Ok(Content::Picture(encode(DynamicImage::ImageRgba8(pixels))?));
        }
        Ok(Content::Text(
            c.get_text().context("no text or image on clipboard")?,
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rex_composer_paths_and_punctuation() {
        let (p, text) = uploads("'/tmp/one two.png' /tmp/my\\ pic.WeBp\nWhat's this?\nNext line");
        assert_eq!(
            p,
            [
                PathBuf::from("/tmp/one two.png"),
                PathBuf::from("/tmp/my pic.WeBp")
            ]
        );
        assert_eq!(text, "What's this?\nNext line");
        assert!(uploads("read /tmp/test.png").0.is_empty());
        assert!(uploads("/tmp/file.txt").0.is_empty());
    }
    #[test]
    fn exact_clipboard_text() {
        assert_eq!(normalize("a\r\nb\rc\t\x1b"), "a\nb\nc\t");
        assert_eq!(osc52("abc"), "\x1b]52;c;YWJj\x07");
        assert_eq!(
            code_block("hello\n```rs\n  layout\n```"),
            Some("  layout\n")
        );
    }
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
}
