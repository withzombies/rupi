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
    let mut opening = None;
    let mut offset = 0;
    for line in s.split_inclusive('\n') {
        let text = line.trim();
        if let Some(mark @ ('~' | '`')) = text.chars().next() {
            let after = text.trim_start_matches(mark);
            let count = text.len() - after.len();
            match opening {
                Some((marker, length, start))
                    if mark == marker && count >= length && after.is_empty() =>
                {
                    return Some(&s[start..offset]);
                }
                None if count >= 3 => opening = Some((mark, count, offset + line.len())),
                _ => {}
            }
        }
        offset += line.len();
    }
    None
}

#[derive(Clone, Copy)]
enum Route {
    Local,
    Mirror,
    Remote,
}

impl Route {
    fn detect(present: impl Fn(&str) -> bool) -> Self {
        if ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY", "MOSH_CONNECTION"]
            .into_iter()
            .any(&present)
        {
            Self::Remote
        } else if ["REX_BLOCK", "REX_SESSION"].into_iter().any(present) {
            Self::Mirror
        } else {
            Self::Local
        }
    }

    fn copy(
        self,
        text: &str,
        native: impl FnOnce(&str) -> bool,
        terminal: impl FnOnce(&str) -> Result<()>,
    ) -> Result<&'static str> {
        ensure!(!text.is_empty(), "nothing to copy");
        if matches!(self, Self::Remote) || !native(text) {
            terminal(text)?;
            return Ok("Sent to terminal clipboard");
        }
        // A local Rex block can have both a native pasteboard and a
        // connected mobile client. Make partial success explicit.
        if matches!(self, Self::Mirror) && terminal(text).is_err() {
            return Ok("Copied locally · terminal copy failed");
        }
        Ok("Copied")
    }

    fn paste(self, native: impl FnOnce() -> Result<Content>) -> Result<Content> {
        ensure!(
            !matches!(self, Self::Remote),
            "Use the terminal Paste key or composer"
        );
        native()
    }
}

fn osc52(s: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(s))
}
fn terminal_copy(s: &str, is_terminal: bool, mut out: impl Write) -> Result<()> {
    ensure!(is_terminal, "no terminal clipboard");
    ensure!(
        s.len().div_ceil(3) * 4 <= 100_000,
        "too long for terminal copy"
    );
    out.write_all(osc52(s).as_bytes())?;
    out.flush()?;
    Ok(())
}
pub trait Clipboard {
    fn copy(&mut self, text: &str) -> Result<&'static str>;
    fn paste(&mut self) -> Result<Content>;
}
pub struct SystemClipboard {
    native: Option<arboard::Clipboard>,
    route: Route,
}
impl Default for SystemClipboard {
    fn default() -> Self {
        Self {
            native: None,
            route: Route::detect(|k| env::var_os(k).is_some()),
        }
    }
}
#[derive(Clone)]
pub enum Content {
    Text(String),
    Picture(Image),
}
impl SystemClipboard {
    fn local(&mut self) -> Result<&mut arboard::Clipboard> {
        match &mut self.native {
            Some(c) => Ok(c),
            slot @ None => Ok(slot.insert(arboard::Clipboard::new()?)),
        }
    }
}
impl Clipboard for SystemClipboard {
    fn copy(&mut self, s: &str) -> Result<&'static str> {
        self.route.copy(
            s,
            |s| self.local().is_ok_and(|c| c.set_text(s).is_ok()),
            |s| {
                let stdout = io::stdout();
                terminal_copy(s, stdout.is_terminal(), stdout.lock())
            },
        )
    }
    fn paste(&mut self) -> Result<Content> {
        self.route.paste(|| {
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
        })
    }
}

#[cfg(test)]
mod tests;
