//! Shell policies are independent of the permission prompt. Never fall back
//! to a bare shell when the platform launcher fails.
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

pub(crate) fn shell(grants: &[PathBuf], scratch: &Path) -> Result<Command> {
    for path in grants {
        ensure!(
            path.canonicalize()? == *path && path.parent().is_some(),
            "workspace root moved or too broad"
        );
    }
    let mut cmd = platform(grants, scratch)?;
    cmd.env_clear()
        .env(
            "PATH",
            "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin",
        )
        .env("LANG", "en_US.UTF-8")
        .env("TMPDIR", scratch)
        .env("HOME", scratch)
        .current_dir(&grants[0])
        .args(["--noprofile", "--norc", "-c"]);
    Ok(cmd)
}

#[cfg(target_os = "macos")]
fn platform(grants: &[PathBuf], scratch: &Path) -> Result<Command> {
    // Paths are parameters, never interpolated into the Seatbelt language.
    let mut profile = String::from(
        r#"(version 1)
(deny default)
(allow process-exec process-fork file-map-executable)
(allow signal (target self))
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
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    for (i, path) in grants
        .iter()
        .map(PathBuf::as_path)
        .chain([scratch])
        .enumerate()
    {
        let mut arg = std::ffi::OsString::from(format!("ROOT{i}="));
        arg.push(path);
        cmd.arg("-D").arg(arg);
        profile.push_str(&format!(
            "(allow file-read* file-write* (subpath (param \"ROOT{i}\")))\n"
        ));
    }
    cmd.arg("-p").arg(profile).arg("/bin/bash");
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn platform(grants: &[PathBuf], scratch: &Path) -> Result<Command> {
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
    for path in grants.iter().map(PathBuf::as_path).chain([scratch]) {
        cmd.arg("--bind").arg(path).arg(path);
    }
    cmd.arg("--chdir").arg(&grants[0]).args(["--", "/bin/bash"]);
    Ok(cmd)
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform(_: &[PathBuf], _: &Path) -> Result<Command> {
    anyhow::bail!("no supported shell sandbox on this platform")
}
