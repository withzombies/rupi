//! Steer common attempts to author files back to the scoped file tools before
//! requesting approval. This is a workflow check. The OS sandbox applies to
//! every command, including programs whose file effects we cannot predict.
use anyhow::{Result, ensure};
use shuck_ast::{Command, CompoundCommand, RedirectKind, Stmt, static_word_text};
use shuck_parser::parser::Parser;

pub(super) fn check(script: &str) -> Result<()> {
    let parsed = Parser::new(script).parse();
    ensure!(
        !parsed
            .file
            .body
            .iter()
            .any(|stmt| authors_file(stmt, script)),
        "Command skipped. Use write to create files or edit to change them. For a temporary test use write with path $TMPDIR/test.cpp, then compile and run it under \"$TMPDIR\" with bash. Avoid /tmp."
    );
    Ok(())
}

fn authors_file(stmt: &Stmt, script: &str) -> bool {
    let redirected = stmt.redirects.iter().any(|r| {
        r.fd.unwrap_or(1) == 1
            && matches!(
                r.kind,
                RedirectKind::Output
                    | RedirectKind::Clobber
                    | RedirectKind::Append
                    | RedirectKind::OutputBoth
            )
            && !matches!(
                r.word_target()
                    .and_then(|w| static_word_text(w, script))
                    .as_deref(),
                Some("/dev/null" | "/dev/stdout" | "/dev/stderr")
            )
    });
    match &stmt.command {
        Command::Binary(pair) => {
            authors_file(&pair.left, script) || authors_file(&pair.right, script)
        }
        Command::Compound(CompoundCommand::Subshell(body) | CompoundCommand::BraceGroup(body)) => {
            body.iter().any(|s| authors_file(s, script))
        }
        Command::Simple(cmd) => {
            let Some(program) = static_word_text(&cmd.name, script) else {
                return false;
            };
            let mut args = cmd.args.iter().map(|word| static_word_text(word, script));
            match program.rsplit('/').next().unwrap_or_default() {
                "cat" | "printf" | "echo" => redirected,
                "tee" => {
                    args.any(|arg| arg.is_none_or(|a| !a.starts_with('-') && a != "/dev/null"))
                }
                "sed" | "gsed" | "perl" => args
                    .flatten()
                    .any(|a| a.starts_with("-i") || a.starts_with("--in-place")),
                _ => false,
            }
        }
        _ => false,
    }
}

#[test]
fn distinguishes_writing_code_from_compiling_or_inspecting_it() {
    for script in [
        "cat >/tmp/kq_signal_test.cpp <<'EOF'\nint main(){}\nEOF\nc++ /tmp/kq_signal_test.cpp",
        "cd src && cat <<'END' > main.c\nhello\nEND",
        "printf '%s' x >> 'new file'",
        "echo body | tee -a file >/dev/null",
        "sed -i '' 's/bad/good/' file",
        "(echo 'new' > file)",
    ] {
        assert!(check(script).is_err(), "{script}");
    }
    for script in [
        "cat hello.cpp | grep 'x > 1'",
        "git status && printf '\\nBuild > test\\n' && make >build.log 2>&1",
        "cat ignored >/dev/null 2>&1",
        "c++ \"$TMPDIR/probe.cpp\" -o \"$TMPDIR/probe\" && \"$TMPDIR/probe\"",
        "echo 'cat >src.c' # literal",
        "python3 - <<'PY'\nprint(1 > 2)\nPY",
    ] {
        assert!(check(script).is_ok(), "{script}");
    }
}
