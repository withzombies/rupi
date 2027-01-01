# Rupi

[![CI](https://github.com/withzombies/rupi/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/withzombies/rupi/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/withzombies/rupi?color=4dc9a9)](https://github.com/withzombies/rupi/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-7889a3)](LICENSE)

**A terminal coding agent for local models, written in Rust.** Ask Rupi to trace a bug, review a plan before it edits anything, or split a feature across workers. You can keep typing while they work.

[Install](#install) · [Quick start](#quick-start) · [User guide](docs/guide.md) · [Swarm coordination](docs/swarms.md) · [Rust library](docs/guide.md#embed-rupi) · [Harness review](docs/harness-roadmap.md)

![Rupi’s Activity view showing two workers and a live diff for port validation](docs/activity.png)

*Rupi running in a terminal with a scripted local model and a sample project.*

## Install

On Linux or macOS, install the latest release without sudo.

```sh
curl -fsSL https://raw.githubusercontent.com/withzombies/rupi/main/install.sh | bash
```

The [installer](install.sh) detects your CPU, verifies the archive against the release’s SHA-256 checksum and installs `rupi` in `~/.local/bin`. Run it again to upgrade. If your shell can’t find `rupi`, add `export PATH="$HOME/.local/bin:$PATH"` to your shell profile.

<details>
<summary>Pin a version, download manually or build from source</summary>

To choose a version and destination, run

```sh
curl -fsSL https://raw.githubusercontent.com/withzombies/rupi/v1.1.0/install.sh | RUPI_VERSION=v1.1.0 RUPI_INSTALL_DIR="$HOME/bin" bash
```

[Download a release](https://github.com/withzombies/rupi/releases/latest) for Linux or macOS. Choose `arm64` for Apple silicon or ARM Linux, and `x86_64` for Intel Macs or 64-bit Intel and AMD Linux systems. Compare the archive’s SHA-256 digest with `SHA256SUMS`, extract it and put `rupi` on your PATH. The macOS builds are not notarized.

To build from source with [Rust](https://rustup.rs/), run

```sh
cargo install --locked --git https://github.com/withzombies/rupi.git rupi
rupi --version
```

</details>

## Quick start

Start a model server with a tool-capable model, then run these commands from the project you want Rupi to work on.

```sh
rupi --models
rupi
```

Rupi checks local servers on ports 8080, 8000 and 11434. To choose a server explicitly, use `rupi --provider ollama` or `rupi --base-url http://127.0.0.1:8080/v1`. The [model guide](docs/guide.md#connect-a-model) also covers Superalloy, OpenAI and Anthropic.

Start with a read-only plan in the terminal.

```text
/plan Trace how the CLI handles a missing config file. Propose a fix and a regression test.
```

When **Plan ready** appears, press **Enter** to implement in Chat, or use **←/→** to choose **Swarm** or **Persistent Swarm** before pressing **Enter**. Type feedback to revise the plan. After the turn, use `/changes` to inspect the diff or `/review` for a read-only review. Put project conventions and test commands in [AGENTS.md](docs/guide.md#project-instructions).

> [!IMPORTANT]
> Interactive sessions ask before editing files or running commands. **Approved Bash commands run on your host by default**, with your files, environment and network access. Start with `rupi --sandbox` for [shell isolation](docs/sandbox.md). Rupi sends model context to the provider you select and stores [session logs](docs/guide.md#saved-conversations) locally in plaintext. Use `--no-log` to disable them.

## Working with Rupi

| To do this | Use |
| --- | --- |
| Steer the current task at the next model step | Type a message and press **Enter** |
| Save a follow-up until the current task finishes | Type it and press **Tab** |
| Inspect agents, shell jobs and swarm messages | **Ctrl-O** or `/activity`, then **1**, **2** or **3** |
| Run a command and share its result with the next prompt | `!cargo test` |
| Keep command output in your terminal | `!!git status` |
| Run a long check in the background | `/bg cargo test`, then `/jobs` |
| Resume the last session in this workspace | `rupi -c` from your shell |
| Inspect saved reasoning and reported token counts | `rupi --show-session latest --show-reasoning` |
| [Replay recorded model requests](docs/guide.md#replaying-model-requests) offline | `rupi --replay-session latest > trace.jsonl` |

For work with a clear finish line, use `/goal`. For independent changes, use `/swarm` and give each worker a distinct area to own.

```text
/goal Fix the config error and verify the CLI exits with status 2.
/swarm Split the work between the parser and CLI tests. Agree on the error type first.
```

The lead sees every board post. Workers can share findings directly, and you can reach one with `/post @tests Include an empty file`. [How workers coordinate](docs/swarms.md)

## Scripting

Use `-p` for a single read-only request. Add `--json` for [structured results and exit codes](docs/guide.md#script-outcomes).

```sh
rupi -p "Summarize the staged changes and identify missing tests."
```

To embed Rupi in a Rust program, see the [minimal SDK example](examples/research.rs) and the [coding agent example](examples/plan.rs).

## Development

```sh
git clone https://github.com/withzombies/rupi.git
cd rupi
cargo build --locked
scripts/check
```

CI runs formatting, Clippy and tests on Linux and macOS for the CLI, standalone SDK and coding library. The suite uses scripted models and local HTTP fixtures. Sandbox tests require Bubblewrap and user namespaces on Linux or `sandbox-exec` on macOS.

[Testing guide](docs/testing.md) · [Live model evaluation](docs/evaluation.md) · [Release process](docs/releasing.md)

## License

[Apache License 2.0](LICENSE)
