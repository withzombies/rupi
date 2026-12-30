//! Clipboard access is always initiated by a user action. Never query a remote clipboard.
use super::*;
use crate::attachments::{self, MAX_IMAGES};
use anyhow::Context;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{io::Write, path::Path};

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
            return Ok(Content::Picture(attachments::pixels(
                w,
                h,
                pic.bytes.into_owned(),
            )?));
        }
        Ok(Content::Text(
            c.get_text().context("no text or image on clipboard")?,
        ))
    }
}

#[cfg(test)]
mod tests;
