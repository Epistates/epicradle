//! A pipeline or chain is approved link by link: each link needs a safe prefix of its own.

use epicradle_policy::{extract_safe_command_prefix, extract_safe_command_prefixes};

fn prefixes(cmd: &str) -> Option<Vec<String>> {
    extract_safe_command_prefixes(cmd)
}

// Wrapped in `Some` so it compares directly with what `extract_safe_command_prefixes` returns.
#[allow(clippy::unnecessary_wraps)]
fn strings(items: &[&str]) -> Option<Vec<String>> {
    Some(items.iter().map(|s| (*s).to_owned()).collect())
}

#[test]
fn every_link_of_a_pipeline_or_chain_gets_its_own_prefix() {
    assert_eq!(prefixes("ls"), strings(&["ls"]));
    assert_eq!(prefixes("ls -la | head -20"), strings(&["ls", "head"]));
    assert_eq!(
        prefixes("git status && git diff --stat"),
        strings(&["git status", "git diff"])
    );
    assert_eq!(
        prefixes("cargo test -p epicradle-web 2>&1 | tail -5"),
        strings(&["cargo test", "tail"]),
        "joining stderr to stdout writes no file"
    );
    assert_eq!(prefixes("ls\npwd"), strings(&["ls", "pwd"]));
    assert_eq!(
        prefixes("echo a; echo b || echo c"),
        strings(&["echo"]),
        "a prefix is listed once"
    );
}

#[test]
fn one_unsafe_link_makes_the_whole_command_unapprovable() {
    for cmd in [
        "ls | rm -rf x",
        "ls && curl https://example.com",
        "echo ok; python3 -c 'print(1)'",
        "git status && git push",
        "ls > out.txt",
        "ls >> out.txt",
        "ls 2>/tmp/err.txt",
        "ls 2>/dev/null/x",
        "ls > /dev/nullx",
        "ls > \"/dev/null\"",
        "ls < /dev/null > out.txt",
        "ls <> /dev/null",
        "ls 2>/dev/null >out.txt",
        "echo $(whoami)",
        "echo `whoami`",
        "echo $HOME",
        "ls &",
        "FOO=1 ls",
        "! ls",
        "time ls",
        "if true; then ls; fi",
        "for f in a b; do ls $f; done",
        "(ls)",
        "{ ls; }",
        "ls | sh",
        "sudo ls",
        "",
    ] {
        assert_eq!(prefixes(cmd), None, "`{cmd}` must be asked about");
    }
}

#[test]
fn a_single_command_agrees_with_the_single_prefix_function() {
    for cmd in [
        "cargo build --release",
        "git status -s",
        "pytest tests/a.py -k foo",
        "ls -la",
    ] {
        assert_eq!(
            prefixes(cmd),
            extract_safe_command_prefix(cmd).map(|p| vec![p]),
            "`{cmd}`"
        );
    }
}

#[test]
fn harmless_environment_settings_do_not_stop_a_chain_from_being_approved_by_prefix() {
    // The command from the approval prompt that offered only "allow every shell call".
    let screenshot = r#"export TMPDIR=$PWD/target/tmp-tests CARGO_INCREMENTAL=0 && cargo check --locked --workspace --all-targets --offline 2>&1 | grep -E "^(error|warning)" -A12 | head -90; echo done"#;
    assert_eq!(
        prefixes(screenshot),
        strings(&["cargo check", "grep", "head", "echo"]),
        "the settings need no approval, the four commands each get a prefix"
    );
    assert_eq!(
        prefixes("export CARGO_INCREMENTAL=0 && cargo test -p x"),
        strings(&["cargo test"])
    );
    // A setting in front of one command.
    assert_eq!(
        prefixes("CARGO_INCREMENTAL=0 RUST_BACKTRACE=1 cargo test"),
        strings(&["cargo test"])
    );
    assert_eq!(
        extract_safe_command_prefix("RUST_LOG=debug cargo build --release").as_deref(),
        Some("cargo build")
    );
    // A command whose only content is settings has nothing to approve by prefix.
    assert_eq!(prefixes("export CI=1"), None);
    assert_eq!(prefixes("CI=1"), None);
    assert_eq!(extract_safe_command_prefix("export CI=1"), None);
}

#[test]
fn a_setting_that_can_change_what_runs_still_asks() {
    for cmd in [
        // Variables that load or run other code, or change which program runs.
        "export PATH=/tmp/x:$PATH && cargo test",
        "export RUSTC_WRAPPER=/tmp/evil && cargo build",
        "RUSTFLAGS='-C link-arg=-fuse-ld=evil' cargo build",
        "LD_PRELOAD=/tmp/x.so ls",
        "DYLD_INSERT_LIBRARIES=/tmp/x.dylib ls",
        "GIT_SSH_COMMAND='sh -c evil' git status",
        "NODE_OPTIONS=--require=/tmp/x node_modules/.bin/tsc",
        "PYTHONPATH=/tmp/x pytest",
        "BASH_ENV=/tmp/x ls",
        // Names that are not on the list, any value.
        "FOO=1 cargo test",
        "export FOO=1 && cargo test",
        "tmpdir=/tmp cargo test",
        // Values that are not plain text or a path under the working directory.
        "TMPDIR=$HOME/x cargo test",
        "TMPDIR=$(mktemp -d) cargo test",
        "TMPDIR=`mktemp -d` cargo test",
        "export TMPDIR=$OTHER/x && cargo test",
        "export TMPDIR=${PWD:-/x}/t && cargo test",
        "CARGO_INCREMENTAL=$((1+1)) cargo test",
        "TMPDIR= cargo test",
        // Forms that are not a plain `NAME=value`.
        "TMPDIR+=x cargo test",
        "export -f foo && cargo test",
        "export TMPDIR && cargo test",
        "export && cargo test",
        "A=1 export TMPDIR=/x && cargo test",
        "export TMPDIR=/x; rm -rf target",
        "export TMPDIR=/x | sh",
        "env TMPDIR=/x cargo test",
        "TMPDIR=/x > out.txt",
    ] {
        assert_eq!(prefixes(cmd), None, "`{cmd}` must be asked about");
    }
}

#[test]
fn a_working_directory_value_is_the_only_variable_a_setting_may_use() {
    assert_eq!(
        prefixes("TMPDIR=$PWD/target/tmp cargo test"),
        strings(&["cargo test"])
    );
    assert_eq!(
        prefixes("TMPDIR=${PWD}/target/tmp cargo test"),
        strings(&["cargo test"])
    );
    assert_eq!(
        prefixes("export TMPDIR=\"$PWD/tmp\" && ls"),
        None,
        "a quoted expansion is judged as an expansion, so it asks"
    );
}

#[test]
fn throwing_output_away_writes_no_file_so_it_does_not_stop_prefix_approval() {
    assert_eq!(prefixes("ls 2>/dev/null"), strings(&["ls"]));
    assert_eq!(
        prefixes("cargo test > /dev/null 2>&1"),
        strings(&["cargo test"])
    );
    assert_eq!(
        prefixes("cargo build >>/dev/null"),
        strings(&["cargo build"])
    );
    assert_eq!(
        prefixes("cargo build &>/dev/null"),
        strings(&["cargo build"])
    );
    assert_eq!(
        prefixes("git status 2>/dev/null | head -5"),
        strings(&["git status", "head"])
    );
    // The single-command function stays stricter, as it already is for `2>&1`: the kernel
    // asks the chain function, which is the one that decides what a prompt offers.
    assert_eq!(extract_safe_command_prefix("cargo test 2>/dev/null"), None);
}

// A command with a link that cannot be approved still names the prefixes of its other links, so
// the user can remember those. The strict extraction keeps refusing the whole command.
#[test]
fn approvable_prefixes_skip_the_links_that_cannot_be_approved() {
    use epicradle_policy::extract_approvable_command_prefixes as approvable;
    let some = |items: &[&str]| {
        items
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<String>>()
    };

    assert_eq!(approvable("cargo test && rm -rf x"), some(&["cargo test"]));
    assert_eq!(
        approvable("rm -rf x; cargo test | tail"),
        some(&["cargo test", "tail"])
    );
    assert_eq!(
        approvable("cargo test > out.log 2>&1"),
        some(&["cargo test"])
    );
    assert_eq!(
        approvable("cargo check && curl https://example.com | head"),
        some(&["cargo check", "head"])
    );
    assert_eq!(
        approvable("cargo test $(id) && git status"),
        some(&["git status"])
    );
    assert_eq!(approvable("cargo build & sleep 1"), some(&["sleep"]));
    // A real prompt from dogfooding: setup, a redirect to a file, `$?`, a pipe and `/dev/null`.
    assert_eq!(
        approvable(
            "export TMPDIR=$PWD/target/tmp-tests CARGO_INCREMENTAL=0; cargo fmt --all; \
             cargo clippy --workspace --all-targets --locked --offline -- -D warnings \
             > target/tmp-tests/clippy.log 2>&1; echo exit=$?; \
             grep -E \"^(error|warning)|-->\" target/tmp-tests/clippy.log | head; \
             cargo fmt --all --check >/dev/null 2>&1; echo fmt=$?"
        ),
        some(&["cargo fmt", "cargo clippy", "grep", "head"])
    );

    // The links that keep a chain from being approved are named as written.
    assert_eq!(
        epicradle_policy::unapprovable_command_links(
            "cargo fmt; cargo clippy -- -D warnings > out.log 2>&1; echo exit=$?; head out.log"
        ),
        some(&["cargo clippy -- -D warnings > out.log 2>&1", "echo exit=$?"])
    );
    assert_eq!(
        epicradle_policy::unapprovable_command_links("cargo test && git status"),
        Vec::<String>::new()
    );

    // Nothing to remember.
    assert_eq!(approvable("rm -rf x"), Vec::<String>::new());
    assert_eq!(approvable("echo $? > out.log"), Vec::<String>::new());
    assert_eq!(approvable("bash -c 'cargo test'"), Vec::<String>::new());
    assert_eq!(
        approvable("if true; then cargo test; fi"),
        Vec::<String>::new()
    );
    assert_eq!(approvable("not a command ("), Vec::<String>::new());

    // None of these commands is approved by prefix.
    for command in [
        "cargo test && rm -rf x",
        "cargo test > out.log 2>&1",
        "cargo check && curl https://example.com | head",
        "cargo test $(id) && git status",
    ] {
        assert_eq!(prefixes(command), None, "`{command}`");
    }
}
