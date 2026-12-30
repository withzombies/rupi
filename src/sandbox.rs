//! Shell policies are independent of the permission prompt. Never fall back
//! to a bare shell when the platform launcher fails.
use crate::tools::Workspace;
use anyhow::{Result, ensure};
use std::path::{Path, PathBuf};
use tokio::process::Command;

/// The platform setup runs *inside* the sandbox with the same cleared
/// environment as the command. Only use the selected, standard Xcode tree.
/// Calling the Apple shims for every command launches xcodebuild in a fresh
/// HOME and emits cache/file watcher warnings even for a simple git status.
pub(crate) fn script(command: &str) -> String {
    #[cfg(target_os = "macos")]
    const SETUP: &str = r#"if [[ -r /Library/Preferences/com.apple.dt.Xcode.plist && -d /Applications/Xcode.app/Contents/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk && $(/usr/bin/xcode-select -p 2>/dev/null) == /Applications/Xcode.app/Contents/Developer ]]; then
    export PATH="/Applications/Xcode.app/Contents/Developer/usr/bin:/Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/bin:$PATH"
    export SDKROOT="/Applications/Xcode.app/Contents/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"
fi
"#;
    #[cfg(not(target_os = "macos"))]
    const SETUP: &str = "";
    format!("exec 2>&1\n{SETUP}{command}")
}

pub(crate) fn shell(workspace: &Workspace, scratch: &Path) -> Result<Command> {
    for path in workspace.roots() {
        ensure!(
            path.canonicalize()? == *path && path.parent().is_some(),
            "workspace root moved or too broad"
        );
    }
    for file in workspace.read_files() {
        ensure!(
            file.is_file() && file.canonicalize()? == *file,
            "read grant moved: {}",
            file.display()
        );
    }
    // Mirror granted dotfiles under the temporary HOME, including dotfiles
    // symlinked into a separate configuration repository.
    #[cfg(unix)]
    for (relative, file) in &workspace.home_links {
        let link = scratch.join(relative);
        std::fs::create_dir_all(link.parent().unwrap())?;
        std::os::unix::fs::symlink(file, link)?;
    }
    let mut cmd = platform(workspace, scratch)?;
    let defaults =
        std::env::split_paths("/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin");
    let tool_bins = workspace.toolchains().iter().map(|p| p.join("bin"));
    cmd.env_clear()
        .env("PATH", std::env::join_paths(tool_bins.chain(defaults))?)
        .env("LANG", "en_US.UTF-8")
        .env("TMPDIR", scratch)
        .env("HOME", scratch)
        .current_dir(workspace.root())
        .args(["--noprofile", "--norc", "-c"]);
    Ok(cmd)
}

#[cfg(target_os = "macos")]
fn platform(workspace: &Workspace, scratch: &Path) -> Result<Command> {
    // Paths are parameters, never interpolated into the Seatbelt language.
    let mut profile = String::from(
        r#"(version 1)
(deny default)
(allow process-exec process-fork file-map-executable)
; Let test runners stop children of this invocation. Each shell has
; its own sandbox, even for two commands in the same workspace.
(allow signal (target self) (target same-sandbox))
(allow sysctl-read)
(allow file-read-metadata)
(allow file-read* (literal "/"))
; Apple tool shims consult the system-wide license receipt, then load
; Xcode frameworks whose /System paths resolve into /Library/Apple.
(allow file-read-data
    (literal "/Library/Preferences/com.apple.dt.Xcode.plist")
    (subpath "/Library/Apple/System/Library/PrivateFrameworks"))
(allow file-read*
    (subpath "/System") (subpath "/usr") (subpath "/bin") (subpath "/sbin")
    (subpath "/opt/homebrew") (subpath "/Library/Developer")
    (subpath "/Applications/Xcode.app") (subpath "/private/etc")
    (subpath "/private/var/db/timezone")
    (literal "/dev/null") (literal "/dev/zero") (literal "/dev/random")
    (literal "/dev/urandom") (subpath "/dev/fd"))
(allow file-write* (literal "/dev/null"))
"#,
    );
    if workspace.loopback() {
        profile.push_str(
            r#"
(allow network-bind (local ip "localhost:*"))
(allow network-inbound (local ip "localhost:*"))
(allow network-outbound (remote ip "localhost:*"))
"#,
        );
    }
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    for (i, path) in workspace
        .roots()
        .iter()
        .map(PathBuf::as_path)
        .chain([scratch])
        .enumerate()
    {
        let mut arg = std::ffi::OsString::from(format!("ROOT{i}="));
        arg.push(path);
        cmd.arg("-D").arg(arg);
        let access = if workspace.is_read_only(path) {
            "file-read*"
        } else {
            "file-read* file-write*"
        };
        profile.push_str(&format!("(allow {access} (subpath (param \"ROOT{i}\")))\n"));
    }
    for (i, file) in workspace.read_files().enumerate() {
        let mut arg = std::ffi::OsString::from(format!("FILE{i}="));
        arg.push(file);
        cmd.arg("-D").arg(arg);
        profile.push_str(&format!(
            "(allow file-read* (literal (param \"FILE{i}\")))\n"
        ));
    }
    cmd.arg("-p").arg(profile).arg("/bin/bash");
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn platform(workspace: &Workspace, scratch: &Path) -> Result<Command> {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.args([
        "--die-with-parent",
        "--unshare-all",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/tmp",
    ]);
    for path in [
        "/usr",
        "/bin",
        "/lib",
        "/lib64",
        "/sbin",
        "/etc/ld.so.cache",
        "/etc/alternatives",
    ] {
        cmd.args(["--ro-bind-try", path, path]);
    }
    for path in workspace
        .roots()
        .iter()
        .map(PathBuf::as_path)
        .chain([scratch])
    {
        let bind = if workspace.is_read_only(path) {
            "--ro-bind"
        } else {
            "--bind"
        };
        cmd.arg(bind).arg(path).arg(path);
    }
    for file in workspace.read_files() {
        cmd.arg("--ro-bind").arg(file).arg(file);
    }
    cmd.arg("--chdir")
        .arg(workspace.root())
        .args(["--", "/bin/bash"]);
    Ok(cmd)
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform(_: &Workspace, _: &Path) -> Result<Command> {
    anyhow::bail!("no supported shell sandbox on this platform")
}
