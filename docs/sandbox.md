# Running builds inside rupi

The CLI runs Bash directly on your host by default. Commands have your normal filesystem access, environment variables, Git configuration and network access. This includes credentials available to processes you run. In `/yolo`, a model can use these without an approval prompt.

Rupi asks the lead and workers to search the workspace and granted paths. It tells them to leave shell history, private session logs and unrelated projects alone unless you explicitly request them. If files appear in the Git index during a run, the agent should preserve them and report the change. Git status alone cannot establish who staged a file. These instructions leave host permissions unchanged.

Use `rupi --sandbox` to isolate Bash, or toggle `/sandbox on` and `/sandbox off` between turns. The choice applies to the lead, all workers and commands you type with `!` or `!!`. File tools stay scoped to their grants in either mode. Library workspaces start isolated unless the caller uses `set_shell_sandbox(false)`.

## Check the optional sandbox

`--sandbox-check` always uses isolation. Start in the smallest project directory that contains the work. Run the diagnostic from that directory with the same grants you plan to use.

```sh
rupi --sandbox-check
rupi --sandbox-check --toolchain "$(rustc --print sysroot)"
```

This uses the real shell launcher, writes probes to a private temporary home and checks the available tools. It runs Git and compiles and executes tiny C++ and Rust programs when those tools are present. It works without a model, network request or session log.

## Choose what to grant

| Need | At startup | Between turns |
| --- | --- | --- |
| See current permissions | | `/sandbox` |
| Write a second project | `--add-dir /work/client` | `/sandbox add /work/client` |
| Read one file | `--read-file ~/.gitignore_global` | `/sandbox read ~/.gitignore_global` |
| Read headers or fixtures | `--read-dir /work/sdk` | `/sandbox read /work/sdk` |
| Use a trusted compiler tree | `--toolchain /work/rust` | `/sandbox toolchain /work/rust` |
| Test a local server on macOS | `--allow-loopback` | `/sandbox loopback on` |
| Revoke extra grants | Restart without the flags | `/sandbox reset` |

Both forms resolve relative paths from the active checkout. A leading `~/` refers to your home directory. In the terminal, type paths with spaces directly after the grant name.

Repeat directory flags as needed. Use absolute paths to address files outside the main project. A toolchain grants read access to the tree and adds its `bin` to the command search path. Only grant toolchains you trust. Read-only and writable roots must be disjoint. Reset keeps the starting directory, clears extra grants and turns off host loopback. Grants apply to new work and stay out of saved conversations.

### Git and other dotfiles

Host Bash uses the existing Git config and inherits any SSH agent connection. Sandboxed Bash gets a temporary home. To share specific settings in that mode, grant individual files that exist on your machine. For example, run `rupi --sandbox --read-file ~/.gitconfig`. Add `--read-file ~/.config/git/config` if needed. A grant exposes the entire file to the agent, so check it for credentials first. Granted dotfiles appear at their usual locations under the temporary home. For the read tool, use the absolute path shown in `/sandbox`. Reset revokes these grants.

**Approvals and containment are separate.** `/yolo` skips prompts while keeping the same directory and network rules. `/ask` shows the actual command, working directory and deadline, or a diff for an edit. A file modified during approval must be reviewed again. `/auto` permits file edits and hides Bash from the agent. Plan mode prevents the agent from doing either. Web search is a separate opt-in capability.

Rupi encourages the model to use `write` and `edit`. An authorized Bash command runs as submitted, including redirections, heredocs and in-place edits. Bash can change files without a separate diff or a worker reservation.

Commands you submit in the [interactive editor](guide.md#run-your-own-commands) run directly. Use `!cmd` to share the result with your next message and `!!cmd` to keep it in the terminal. Private output can remain in terminal scrollback. Both forms use the current sandbox policy, independently of model permissions.

## Commands and deadlines

The lead and every worker start in the active project. Use project-relative paths for source files, scripts, reproductions and regression tests. For example, add a shutdown regression to the existing test suite so the lead can run it and you can inspect it after the worker finishes. Extra file and directory grants still apply.

Each assignment has a private shell `TMPDIR` for compiler intermediates and other generated files. Rupi rejects file tool calls targeting this directory, including absolute paths copied from Bash, before asking for approval. The model gets a request to retry in the project. This check does not filter Bash commands. In sandbox mode, each invocation also has a cleared environment, standard system paths and a fresh `HOME`.

| Control | Effect |
| --- | --- |
| `bash` tool's optional `timeout` | Omit it or pass zero to use the workspace setting. Commands normally have no deadline. Explicit requests are in seconds, rounded up and capped at 86,400 or your lower limit. |
| `--bash-timeout 45` or `/timeout 45` | Make 45 seconds both the default and ceiling for future commands, across the team. A model can request a shorter time. |
| `/timeout default` or `/timeout off` | Remove the workspace deadline for future commands. |
| `/timeout` | Show current limits and active command timers. |
| `/timeout tests 300` | Give the running command owned by `tests` 300 seconds from now. Use `lead` for the coordinator or `you` for your own Bash process. |
| `/timeout tests off` | Remove the deadline for a running shell. Use `#1` for a background job. |
| `/kill` or `/kill tests` | Stop one command. Include the name if several are running. |
| `/stop` | Cancel the agent turn, including workers and foreground agent commands. Use `/kill you` for your own foreground command. |
| `/bg COMMAND` | Start a [background shell](guide.md#background-shells) under the current settings. A later change to sandbox settings does not affect that process. |
| `/jobs #1`, `/timeout #1 300`, `/kill #1` | Inspect, adjust or stop a background shell. Jobs that you or the lead start in the background survive `/stop` until their deadline or the end of the conversation. Slow commands that moved there by themselves and workers' jobs do not. |

With no deadline a command can wait indefinitely. Set a limit for unattended runs and give fuzzers a finite work budget. User-set deadlines accept 1–86,400 seconds. A command approved with a displayed deadline starts with that deadline. The footer shows the command closest to expiry. Open `/agents` for the others. In print mode `-v` reports progress on stderr every ten seconds during a long command.

Rupi stops remaining processes in the command's group when the shell exits, times out or is cancelled. To keep a server running across commands, use `/bg` with the server in the foreground on the host or with macOS sandbox loopback enabled. In the Linux sandbox, run the server and clients together in one command because each command has its own network namespace.

A background helper holding a pipe open won't keep the shell tool waiting after a successful build. On a timeout or individual stop the model receives the reason and partial output. Verbose commands keep the beginning and end of the output so the final diagnostic survives. Completed changes stay on disk.

When the most recent event in an unfinished turn is a foreground shell launch, `--show-session latest --verbose` shows the timer at launch. Use `/timeout` in the running terminal for the current timer, including any subsequent adjustments.

If a worker’s foreground shell times out or you stop it, Rupi adds an interruption count and the most recent reason and elapsed time to its report for the lead. A later successful command leaves that note intact. The note excludes command text and output. Check that the final run covered the same tests after the last source change.

### Parallel Cargo tests

For a Rust workspace using rustup, start rupi with `--sandbox --toolchain "$(rustc --print sysroot)"`. Make sure the lockfile is current and any dependencies are available offline. For example, use a project with vendored dependencies. The sandbox's private home starts without a Cargo cache.

Give each worker a package to check. Ask it to run the following inside the Bash tool, substituting its package name.

```sh
cargo test --locked --offline --target-dir "$TMPDIR/target" -p my_package
```

Each worker gets a different `$TMPDIR`. This avoids waiting on the same target directory lock. It also means each worker compiles its own copy of shared dependencies. For a large dependency tree, consider one build by the lead after edits finish. To check the whole workspace, the lead can replace `-p my_package` with `--workspace`.

## What the OS enforces

These shell restrictions apply with `--sandbox`.

- **macOS** uses Seatbelt through `/usr/bin/sandbox-exec`. The policy denies by default and adds project paths, scratch directories, system runtimes, standard developer tools and Homebrew. File metadata can remain visible outside grants. Network access is off by default. Signals to processes in the same sandbox let test runners stop their own children.
- **Linux** uses [Bubblewrap](https://github.com/containers/bubblewrap) at `/usr/bin/bwrap`. The command runs in new namespaces with capabilities dropped, read-only system paths, private `/tmp`, and explicit mounts. Each command has its own network namespace. Start a test server and client **in the same command**. Host services stay outside that namespace, including with `--allow-loopback`.
- **File tools** are scoped separately with `cap-std` directory handles. They reject parent traversal and use atomic file replacement. A shell launcher failure is an error. Rupi never retries the command in an unrestricted shell.

On macOS, enabling loopback lets commands bind and connect on localhost. This includes **other services on the Mac**, potentially databases and local inference APIs. Prefer numeric `127.0.0.1`, choose temporary ports, and turn it off with `/sandbox loopback off` when done. This setting grants no general outbound network access.

This is a local development sandbox. A writable project includes its secrets, build scripts, repository metadata and untracked files. Programs can modify or delete them. Shell programs can write directly within grants and do not participate in the file tools' worker ownership checks. System software trees are readable. Rupi does not provide resource quotas or VM isolation. Use a disposable checkout or a stronger external sandbox for untrusted code.

The inference client and optional Exa search run in rupi itself. Model prompts can include source and tool output. Search queries leave the machine when enabled. Application-defined SDK tools run with the permissions of your own code.

## When a build fails

- **Xcode license already accepted** — Run `rupi --sandbox-check`. Apple's shims need read access to the system license receipt and supporting frameworks even with a temporary home. Rupi allows these and uses the standard Xcode tools and SDK directly when selected. It never accepts a license or changes the selected toolchain. If the check fails, compare the same compiler and Git versions outside the sandbox.
- **Rust installed via rustup** — Pass `--toolchain "$(rustc --print sysroot)"`. This exposes the selected toolchain without granting your home directory. Prepare vendored dependencies for offline builds. A private home has no personal Cargo registry, package cache or credentials.
- **Linux launcher unavailable** — Install Bubblewrap and check that the host permits user namespaces. Containers and distribution policies can restrict them. Rupi can still read and edit files.
- **Missing dependencies** — Grant a specific external tree read-only, or prepare dependencies before starting. Use a separate writable directory for build products. Packages requiring network downloads may fail.

### Debugging a crash

A debugger may be unable to attach inside the sandbox. During a macOS server build, LLDB couldn't attach and a sanitizer run located the failing operation. For C++ with Clang, try [AddressSanitizer](https://clang.llvm.org/docs/AddressSanitizer.html) and [UndefinedBehaviorSanitizer](https://clang.llvm.org/docs/UndefinedBehaviorSanitizer.html) when the toolchain includes their runtimes. For example, adapt these commands to your sources and run them together in one Bash call.

```sh
c++ -std=c++17 -g -O1 -fsanitize=address,undefined -fno-omit-frame-pointer \
  -Isrc src/example.cpp tests/example_test.cpp -o "$TMPDIR/test" &&
  UBSAN_OPTIONS=halt_on_error=1 "$TMPDIR/test"
```

## Design references

[OpenShell](https://docs.nvidia.com/openshell/latest/) separates filesystem, network and process permissions. Rupi uses that distinction for local commands. [Anthropic's sandbox design](https://www.anthropic.com/engineering/claude-code-sandboxing) describes the Seatbelt and Bubblewrap approach. [Codex's Seatbelt policy](https://github.com/openai/codex/blob/main/codex-rs/sandboxing/src/seatbelt_base_policy.sbpl) is a useful comparison for platform services and process scope.

Rupi follows [Pi’s Bash tool](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/src/core/tools/bash.ts) in running without a timer when the agent omits the optional timeout. Rupi also supports a user-set default and ceiling. [Ajent](https://github.com/jentfoo/ajent/blob/main/pkg/tools/bash.go) uses a two-minute default and a ten-minute ceiling for model-issued foreground commands. [Codex's unified execution implementation](https://github.com/openai/codex/blob/main/codex-rs/core/src/unified_exec/mod.rs) informed the distinction between observing live output and ending a command.

See [the platform policies](../src/sandbox.rs), [process control](../src/tools/shell.rs) and [sandbox regression tests](../tests/tools.rs).
