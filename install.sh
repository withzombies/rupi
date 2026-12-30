#!/usr/bin/env bash
# Download one release archive, verify it and atomically replace the executable.
set -euo pipefail

fail() {
    echo "rupi: $*" >&2
    exit 1
}

download() {
    curl --fail --silent --show-error --location --proto '=https' --retry 3 "$1"
}

install_rupi() {
    case "$(uname -s)" in
        Linux) os=linux ;;
        Darwin) os=macos ;;
        *) fail "Unsupported OS. Use Linux or macOS." ;;
    esac
    case "$(uname -m)" in
        arm64|aarch64) arch=arm64 ;;
        x86_64|amd64) arch=x86_64 ;;
        *) fail "Unsupported CPU. Use arm64 or x86_64." ;;
    esac

    base=https://github.com/withzombies/rupi/releases
    dest=${RUPI_INSTALL_DIR:-"$HOME/.local/bin"}
    version=${RUPI_VERSION:-latest}
    manifest=$base/latest/download/SHA256SUMS
    if [[ $version != latest ]]; then
        [[ $version =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "Expected RUPI_VERSION=vX.Y.Z"
        manifest=$base/download/$version/SHA256SUMS
    fi

    mkdir -p "$dest"
    [[ ! -d "$dest/rupi" ]] || fail "$dest/rupi is a directory"
    tmp=$(mktemp -d "$dest/.rupi.XXXXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    download "$manifest" > "$tmp/SHA256SUMS"
    # Pin the archive URL to the version in the manifest even during a release.
    pattern="^rupi-(v[0-9]+[.][0-9]+[.][0-9]+)-$os-${arch}[.]tar[.]gz$"
    while read -r digest archive; do
        if [[ $archive =~ $pattern ]]; then
            tag=${BASH_REMATCH[1]}
            [[ $version == latest || $version == "$tag" ]] || fail "Unexpected release version"
            download "$base/download/$tag/$archive" > "$tmp/archive"
            if command -v sha256sum >/dev/null; then
                actual=$(sha256sum < "$tmp/archive")
            else
                actual=$(shasum -a 256 < "$tmp/archive")
            fi
            [[ ${actual%% *} == "$digest" ]] || fail "Checksum mismatch for $archive"
            tar -xOzf "$tmp/archive" "${archive%.tar.gz}/rupi" > "$tmp/rupi"
            chmod 755 "$tmp/rupi"
            [[ $("$tmp/rupi" --version) == "rupi ${tag#v}" ]] || fail "Cannot run $tag on this system"
            mv -f "$tmp/rupi" "$dest/rupi"
            echo "Installed Rupi $tag to $dest/rupi"
            if [[ :$PATH: != *:"$dest":* ]]; then
                printf "Add it to your shell path with\n  export PATH=%q:\$PATH\n" "$dest"
            fi
            return
        fi
    done < "$tmp/SHA256SUMS"
    fail "No release for $os-$arch"
}

install_rupi
