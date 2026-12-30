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
    const SETUP: &str = r#"if [[ -n "$DEVELOPER_DIR" && -r /Library/Preferences/com.apple.dt.Xcode.plist && -d "$DEVELOPER_DIR/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk" ]]; then
    export PATH="$DEVELOPER_DIR/usr/bin:$DEVELOPER_DIR/Toolchains/XcodeDefault.xctoolchain/usr/bin:$PATH"
    export SDKROOT="$DEVELOPER_DIR/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"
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
    cmd.env("PATH", std::env::join_paths(tool_bins.chain(defaults))?)
        .env("LANG", "en_US.UTF-8")
        .env("TMPDIR", scratch)
        .env("HOME", scratch)
        .current_dir(workspace.root())
        .args(["--noprofile", "--norc", "-c"]);
    Ok(cmd)
}

fn launcher(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear();
    cmd
}

#[cfg(target_os = "macos")]
fn xcode_bundle(developer: &Path) -> Option<&Path> {
    let bundle = developer.parent()?.parent()?;
    if !developer.ends_with("Contents/Developer") || bundle.parent()? != Path::new("/Applications")
    {
        return None;
    }
    let name = bundle.file_name()?.to_str()?;
    if name != "Xcode.app" {
        let version = name.strip_prefix("Xcode_")?.strip_suffix(".app")?;
        if !version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
    }
    Some(bundle)
}

// Resolve the system selection before applying Seatbelt. In particular, a
// hosted runner's Xcode.app may point to a versioned bundle. Ignore caller
// environment overrides and validate the resolved path before granting reads.
#[cfg(target_os = "macos")]
fn selected_xcode() -> Option<PathBuf> {
    let selection = std::process::Command::new("/usr/bin/xcode-select")
        .env_clear()
        .arg("-p")
        .output()
        .ok()?;
    if !selection.status.success() {
        return None;
    }
    let developer = Path::new(std::str::from_utf8(&selection.stdout).ok()?.trim())
        .canonicalize()
        .ok()?;
    xcode_bundle(&developer).map(Path::to_owned)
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
    (subpath "/private/etc")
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
    let mut cmd = launcher("/usr/bin/sandbox-exec");
    if let Some(bundle) = selected_xcode() {
        cmd.arg("-D")
            .arg(format!("XCODE={}", bundle.display()))
            .env("DEVELOPER_DIR", bundle.join("Contents/Developer"));
        profile.push_str(r#"(allow file-read* (subpath (param "XCODE")))"#);
        profile.push('\n');
    }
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
    let mut cmd = launcher("/usr/bin/bwrap");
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

#[cfg(all(test, target_os = "macos"))]
#[test]
fn only_standard_or_versioned_xcode_bundles_can_supply_sandbox_tools() {
    for name in ["Xcode.app", "Xcode_16.4.app", "Xcode_26.1.1.app"] {
        let bundle = Path::new("/Applications").join(name);
        let developer = bundle.join("Contents/Developer");
        assert_eq!(xcode_bundle(&developer), Some(bundle.as_path()));
    }
    for path in [
        "/tmp/Xcode_16.4.app/Contents/Developer",
        "/Applications/Other.app/Contents/Developer",
        "/Applications/Xcode_16.4.app/Other/Contents/Developer",
        "/Applications/Xcode_16.foo.app/Contents/Developer",
        "/Applications/Xcode_.app/Contents/Developer",
        "/Library/Developer/CommandLineTools",
    ] {
        assert_eq!(xcode_bundle(Path::new(path)), None, "{path}");
    }
}
