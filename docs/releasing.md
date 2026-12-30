# Releasing Rupi

[CI](../.github/workflows/ci.yml) runs on pushes to main and on pull requests. [Release](../.github/workflows/release.yml) runs only when a version tag is pushed.

1. Set the package version in Cargo.toml and update Cargo.lock. Commit on main.
2. Push main and check that both CI jobs passed for the commit you intend to tag.
3. Create an annotated tag matching the package version and push that tag. For example, for the first release run

   ```sh
   git tag -a v0.1.0 -m "Rupi 0.1.0"
   git push origin refs/tags/v0.1.0
   ```

Four native jobs build Linux and macOS archives for ARM64 and x86-64. Each runs [scripts/package](../scripts/package), which checks the binary version, packages the executable with the README and license, then extracts it and runs its help command. Linux builds target glibc. The macOS builds are not notarized.

Only the publish job gets write access. It requires all four builds, generates SHA256SUMS and creates a GitHub Release for the existing tag. For a transient build failure, rerun the failed jobs. For a source fix, use a new version.

To check a download, put SHA256SUMS and the archive in the same directory. Substitute the filename for your platform.

```sh
shasum -a 256 rupi-v0.1.0-macos-arm64.tar.gz
grep 'rupi-v0.1.0-macos-arm64.tar.gz$' SHA256SUMS
```

Compare the two digests before extracting the archive.
