//! Apply launch options and interactive grants to the active checkout.
//! File access checks and shell isolation stay in tools::Workspace.
use crate::{Cli, Workspace};
use anyhow::{Context, Result, bail, ensure};
use std::{env, path::Path};

#[derive(Clone, Copy)]
enum Grant {
    Writable,
    Read,
    File,
    Toolchain,
}

impl Grant {
    fn apply(self, ws: &mut Workspace, path: &Path) -> Result<()> {
        let path = match path.strip_prefix("~") {
            Ok(relative) => env::home_dir().context("no home directory")?.join(relative),
            Err(_) => ws.root().join(path),
        };
        match self {
            Self::Writable => ws.grant(path),
            Self::Read => ws.grant_read(path),
            Self::File => ws.grant_read_file(path),
            Self::Toolchain => ws.grant_toolchain(path),
        }
    }
}

impl Cli {
    pub(super) fn workspace(&self) -> Result<Workspace> {
        let mut ws = Workspace::new(env::current_dir()?)?;
        ws.set_shell_sandbox(self.sandbox || self.sandbox_check);
        ws.set_bash_timeout(self.bash_timeout)?;
        if self.repo_scope {
            ws.repository_scope("repo")?;
        }
        ws.allow_loopback(self.allow_loopback);
        for (kind, paths) in [
            (Grant::Writable, &self.add_dir),
            (Grant::Read, &self.read_dir),
            (Grant::Toolchain, &self.toolchain),
            (Grant::File, &self.read_file),
        ] {
            for path in paths {
                kind.apply(&mut ws, path)?;
            }
        }
        Ok(ws)
    }
}

pub(super) fn sandbox_command(ws: &mut Workspace, arg: &str) -> Result<()> {
    let (verb, rest) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
    match (verb, rest.trim()) {
        ("", "") => (),
        ("reset", "") => ws.reset_grants(),
        ("on" | "off", "") => ws.set_shell_sandbox(verb == "on"),
        ("loopback", value @ ("on" | "off")) => ws.allow_loopback(value == "on"),
        (name, path) => {
            let grant = match name {
                "add" => Grant::Writable,
                "read" => Grant::Read,
                "toolchain" => Grant::Toolchain,
                _ => bail!(
                    "Use /sandbox on|off, add|toolchain DIR, read PATH, loopback on|off, or reset"
                ),
            };
            ensure!(!path.is_empty(), "Expected a path after /sandbox {name}");
            grant.apply(ws, Path::new(path))?;
        }
    }
    Ok(())
}
