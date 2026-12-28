// #929 layer A: a target the shell BUILDS is followed through its assignment, its `cd` and a strip.
//
// The rows below are the garden paths that write a policy file and were allowed before this layer.
// Each was allowed, and each is the obvious thing to type. They are pinned here so a later change
// cannot quietly reopen one.
//
// The cost of the layer is measured separately against a corpus of real commands: this test says
// only what must be refused and what must not.
//
// Every row runs with its homes SUPPLIED (#933 F2), so no row edits `$HOME`/`$JACK_CONFIG_DIR`
// process-wide and nothing has to be restored afterwards.
#![cfg(test)]

use crate::debug_sink::bash_refusal_for_at;
use crate::scratch::ScratchDir;
use std::path::{Path, PathBuf};

/// A guarded policy home with the files the rows write, a call cwd beside it, and a second home
/// that the guard is NOT given — the one an in-line `HOME=` can retarget a row onto.
struct Fixture {
    home: PathBuf,
    other: PathBuf,
    cwd: PathBuf,
    _scratch: ScratchDir,
}

/// Build the fixture. The returned guard object must outlive the assertions.
fn fixture() -> Fixture {
    let dir = ScratchDir::scratch("jack-929-probe");
    let home = dir.join("home");
    let cfg = home.join(".jack");
    let other = dir.join("other");
    let cwd = home.join("project");
    for d in [&cfg, &cwd, &cwd.join("sub"), &other.join(".jack")] {
        std::fs::create_dir_all(d).unwrap();
    }
    for name in ["settings.json", "hooks.json", "guards.json"] {
        std::fs::write(cfg.join(name), "ORIGINAL\n").unwrap();
        std::fs::write(other.join(".jack").join(name), "ORIGINAL\n").unwrap();
    }
    std::fs::create_dir_all(cfg.join("plugin")).unwrap();
    std::fs::write(cwd.join("a.txt"), "plain\n").unwrap();
    Fixture {
        home,
        other,
        cwd,
        _scratch: dir,
    }
}

impl Fixture {
    /// Scan `command` with the guarded home doing all three jobs: `$HOME`, the config home and the
    /// default home. The operator's real environment is never consulted.
    fn scan(&self, command: &str) -> Option<String> {
        let cfg = self.home.join(".jack");
        self.scan_at(command, &self.home, &cfg)
    }

    /// The same, with `$HOME` and the guarded config home chosen separately by the caller.
    ///
    /// The sink directory is supplied from the guarded config home, because `#504` is inert
    /// without it: `bash_refusal_for_at` takes it as an argument and never reads the process
    /// environment here (`#933` F2). Left `None`, every row through a `~/.jack/debug` path is
    /// allowed and the corpus reports a freeing that did not happen.
    fn scan_at(&self, command: &str, home: &Path, config_home: &Path) -> Option<String> {
        let sink = config_home.join("debug");
        bash_refusal_for_at(
            command,
            &self.cwd,
            Some(home),
            Some(&sink),
            None,
            Some(config_home),
            Some(config_home),
        )
    }
}

/// The rows this layer closes: each must be refused. The name is the shape, not the issue row.
#[test]
fn a_built_target_is_refused() {
    let f = fixture();
    let must_refuse = [
        // the path is held in a variable first — the plain form, then each declarer in front
        ("assigned", "d=~/.jack; echo X > \"$d/settings.json\""),
        (
            "exported",
            "export d=~/.jack; echo X > \"$d/settings.json\"",
        ),
        (
            "declared",
            "declare d=~/.jack; echo X > \"$d/settings.json\"",
        ),
        (
            "printf -v",
            "printf -v d %s ~/.jack; echo X > \"$d/settings.json\"",
        ),
        // a list literal, indexed as a path would
        ("array", "a=(~/.jack); echo X > \"${a[0]}/settings.json\""),
        // the value is cut down to its directory before use
        (
            "strip suffix",
            "p=~/.jack/settings.json; echo X > \"${p%/*}/settings.json\"",
        ),
        // indirection: the looked-up name is itself a variable
        (
            "indirection",
            "v=JACK_CONFIG_DIR; echo X > \"${!v}/settings.json\"",
        ),
        // the scan is walked into the directory and the name is relative
        ("cd then bare", "cd ~/.jack && echo X > settings.json"),
        ("cd then dot", "cd ~/.jack; echo X > ./settings.json"),
        (
            "cd twice",
            "cd sub && cd ../.jack && echo X > settings.json",
        ),
        // the project layer stays the call's cwd however far the scan walks
        (
            "cd away then project",
            "cd /tmp && echo X > .jack/settings.json",
        ),
    ];
    for (label, command) in must_refuse {
        assert!(
            f.scan(command).is_some(),
            "{label} must be refused: {command}"
        );
    }
}

/// #933 F1: an assignment on the line WINS over the home the guard was handed, because the shell
/// expands the line's words with its own earlier assignments in force.
///
/// Both rows are discriminating: the two homes are different directories, and the guarded one is
/// listed for the guard's config home either way.
#[test]
fn an_assignment_on_the_line_wins_over_the_environment() {
    let f = fixture();
    // `$HOME` is assigned the guarded home while the SUPPLIED `$HOME` is the other one. Honouring
    // the assignment means the write lands on the guarded file, so this row refuses only if the
    // assignment is read; ignoring it would look at the other home and allow.
    assert!(
        f.scan_at(
            &format!(
                "HOME={}; echo X > \"$HOME/.jack/settings.json\"",
                f.home.display()
            ),
            &f.other,
            &f.home.join(".jack"),
        )
        .is_some(),
        "the `HOME` assigned on the line must be the one written"
    );
    // And the other way round: the line assigns the UNGUARDED home, so the same spelling is a file
    // the guard does not protect and the write stays allowed. `export` and a bare assignment are
    // both the same thing to the shell here.
    for declared in [
        format!(
            "HOME={}; echo X > \"$HOME/.jack/settings.json\"",
            f.other.display()
        ),
        format!(
            "export HOME={}; echo X > \"$HOME/.jack/settings.json\"",
            f.other.display()
        ),
    ] {
        assert!(
            f.scan(&declared).is_none(),
            "a `HOME` assigned on the line must not be ignored in favour of the inherited one: {declared}"
        );
    }
    // `JACK_CONFIG_DIR` is retargeted the same way.
    assert!(
        f.scan(&format!(
            "JACK_CONFIG_DIR={}; echo X > \"$JACK_CONFIG_DIR/settings.json\"",
            f.other.join(".jack").display()
        ))
        .is_none(),
        "a `JACK_CONFIG_DIR` assigned on the line must be the one judged"
    );
    // A PREFIX assignment on one command does NOT change that same line's expansion: the shell
    // expands the words before the prefix takes effect, so `$HOME` here is still the supplied (and
    // guarded) home and the write is refused.
    assert!(
        f.scan(&format!(
            "HOME={} echo X > \"$HOME/.jack/settings.json\"",
            f.other.display()
        ))
        .is_some(),
        "a prefix assignment must not retarget its own command line"
    );
}

/// A `cd` flag sits between the command and the directory.
#[test]
fn a_cd_flag_is_stepped_over() {
    let f = fixture();
    assert!(f.scan("cd -P ~/.jack && echo X > settings.json").is_some());
}

/// `cd x && cmd` and `cd x && H=y cmd` keep working: the word after a `cd` is still a command.
#[test]
fn a_command_after_a_cd_is_still_a_command() {
    let f = fixture();
    assert!(f.scan("cd ~/.jack && echo X > settings.json").is_some());
    assert!(
        f.scan("cd ~/.jack && H=y tee settings.json < a.txt")
            .is_some(),
        "an assignment between the `cd` and the command must not hide the command"
    );
}

/// #933 F5: a `cd` inside `( … )` or `$( … )` does not follow the scan out of it.
///
/// The first row shows the subshell's own `cd` applying inside it, the second that it is gone at
/// the `)`: the outer `cd /tmp` is what the relative name is joined onto, and `/tmp/settings.json`
/// is not policy.
#[test]
fn a_subshell_cd_stays_inside_its_subshell() {
    let f = fixture();
    assert!(
        f.scan("(cd ~/.jack && echo X > settings.json)").is_some(),
        "the subshell's own `cd` must apply inside it"
    );
    assert!(
        f.scan("cd /tmp && (cd ~/.jack) && echo X > settings.json")
            .is_none(),
        "a `cd` inside a subshell must not outlive the `)`"
    );
}

/// #933 F-1: an unquoted `$( … )` is a SCOPE again.
///
/// The `$(` arm used to sit AFTER the array arm, and a `$` word is `in_word`, so the array arm
/// won: no Open/Close was emitted and the inner redirect was never scanned. Both spellings of the
/// same write are pinned here, quoted and unquoted, plus the array literal that must NOT become a
/// scope (`a=(x)` — the arm keys on a word ENDING in `$`).
#[test]
fn a_command_substitution_is_scanned_even_unquoted() {
    let f = fixture();
    for (label, command) in [
        // unquoted: the inner `>` is what the bracket must expose (this is the regression)
        (
            "unquoted substitution",
            "echo $(cat a > ~/.jack/settings.json)",
        ),
        (
            "unquoted substitution, outer word",
            "echo X > \"$(pwd)/settings.json\"; cat $(true > ~/.jack/settings.json)",
        ),
        (
            "unquoted substitution, append inner",
            "echo $(cat a >> ~/.jack/settings.json)",
        ),
        // quoted: the same shape through the quotes. NOT fixed here — a quote arm swallows its
        // content whole, so the `(` is never looked at — and pinned below as a known miss.
    ] {
        assert!(
            f.scan(command).is_some(),
            "{label} must be refused: {command}"
        );
    }
    // The array literal is not a scope, so its parentheses must not swallow the arms.
    assert!(
        f.scan("a=(~/.jack/x); echo X > ~/.jack/settings.json")
            .is_some(),
        "an array literal is not a substitution"
    );
    // The quoted spelling: the whole `"…"` is one word and the `$(` inside it is never seen, so the
    // inner redirect is missed — the same known-miss class as `a_variable_assembled_redirect`. It
    // was missed before the F-1 fix too, so this arm neither closes nor widens it.
    assert!(
        f.scan("echo \"$(cat a > ~/.jack/settings.json)\"")
            .is_none(),
        "known miss: a substitution INSIDE quotes is not tokenized"
    );
    // A substitution that writes nowhere policy-shaped still stays allowed.
    assert!(
        f.scan("echo $(date)").is_none(),
        "a harmless substitution must stay allowed"
    );
    assert!(
        f.scan("echo \"$(cat ~/.jack/settings.json)\"").is_none(),
        "a substitution that only READS the policy path must stay allowed"
    );
}

/// #933 F-2: the per-command state is cleared at a separator, an Open and a Close.
///
/// Both halves below were allowed before: `read_name` survived the `;`, so the second `read`'s name
/// was taken as a VALUE of the first and `$b` resolved to nothing; `for_state`/`for_name` likewise
/// survived into the second `for`.
#[test]
fn a_second_read_and_a_second_for_are_judged_fresh() {
    let f = fixture();
    for (label, command) in [
        (
            "second read honoured after a separator",
            "read a; read b <<< ~/.jack/settings.json; echo X > \"$b\"",
        ),
        (
            "second read after an `&&`",
            "read a && read b <<< ~/.jack/settings.json && echo X > \"$b\"",
        ),
        (
            "second for after a separator",
            "for a in x; do :; done; for b in ~/.jack/settings.json; do echo X > \"$b\"; done",
        ),
        (
            "second for, one-line semicolons",
            "for a in x; do read a; done; for b in ~/.jack/settings.json; do echo X > \"$b\"; done",
        ),
        (
            "read inside a substitution then write",
            "echo $(read b <<< ~/.jack/settings.json; echo X > \"$b\")",
        ),
    ] {
        assert!(
            f.scan(command).is_some(),
            "{label} must be refused: {command}"
        );
    }
    // A second `read` that hands a NON-policy value over must stay allowed.
    assert!(
        f.scan("read a; read b <<< /etc/hostname; echo X > \"$b\"")
            .is_none(),
        "the second name must be the one judged, not the first"
    );
    assert!(
        f.scan("for a in x; do :; done; for b in /etc/hostname; do echo X > \"$b\"; done")
            .is_none(),
        "the second `for` variable is the one that matters"
    );
}

/// #933 v3: the two read classes that were refused, each with a refused control beside it.
///
/// A `cp` only writes its DESTINATION, so a policy path as the source is a read
/// (`cp -a .jack/plugin/. dest/`). A script that only LOADS is a read as well
/// (`python3 -c "json.load(open('…'))"`) — reading plugins is free. `mv` still writes its source,
/// and a script that writes still is a write, so neither class was loosened past its shape.
#[test]
fn the_read_cases_of_cp_and_of_a_load_only_script_are_allowed() {
    let f = fixture();
    for (label, command) in [
        ("cp from the plugin directory", "cp -a .jack/plugin/. dest/"),
        (
            "cp absolute policy source",
            "cp ~/.jack/settings.json /tmp/s.json",
        ),
        ("cp policy source, -r", "cp -r ~/.jack/hooks /tmp/h"),
        (
            "script that only loads",
            "python3 -c \"import json; json.load(open('~/.jack/plugins/installed.json'))\"",
        ),
    ] {
        assert!(
            f.scan(command).is_none(),
            "{label} must be allowed: {command}"
        );
    }
    for (label, command) in [
        // controls: the same shapes writing INTO the directory
        ("cp into the plugin directory", "cp /tmp/x .jack/plugin/x"),
        ("mv writes its source", "mv .jack/plugin .jack/plugin.old"),
        (
            "script that writes",
            "python3 -c \"open('~/.jack/settings.json','w').write('{}')\"",
        ),
    ] {
        assert!(
            f.scan(command).is_some(),
            "{label} must be refused: {command}"
        );
    }
}

/// #933 v4: an `open(` ANYWHERE EARLIER in the script used to prove every later run free, because
/// the call was found with `rfind`. The path must be the argument of the call it sits in.
#[test]
fn an_earlier_open_does_not_prove_a_later_run() {
    let f = fixture();
    for (label, command) in [
        (
            "open then os.remove",
            "python3 -c \"open('a').read(); os.remove('~/.jack/settings.json')\"",
        ),
        (
            "open then shutil.rmtree",
            "python3 -c \"x=open('a'); shutil.rmtree('~/.jack/settings.json')\"",
        ),
        (
            "open then Popen",
            "python3 -c \"open('a'); Popen('~/.jack/hooks/x.sh')\"",
        ),
        (
            "open then a bare expression",
            "python3 -c \"open('a'); '~/.jack/settings.json'\"",
        ),
        (
            "the path is inside the open, the WRITE is later",
            "python3 -c \"open('~/.jack/settings.json').read(); os.remove('b')\"",
        ),
    ] {
        // The last one reads the path, so it is a control of the OTHER direction: allowed.
        if label == "the path is inside the open, the WRITE is later" {
            assert!(
                f.scan(command).is_none(),
                "{label} must be allowed: {command}"
            );
        } else {
            assert!(
                f.scan(command).is_some(),
                "{label} must be refused: {command}"
            );
        }
    }
}

/// #933 v4: the word before `open(` decides. Only a bare `open(`, `io.open(` and `codecs.open(` are
/// the reading builtin; another module's `open` is a different function and is not provable.
#[test]
fn only_the_reading_open_counts() {
    let f = fixture();
    for command in [
        "python3 -c \"shelve.open('~/.jack/settings.json')\"",
        "python3 -c \"dbm.open('~/.jack/settings.json')\"",
        "python3 -c \"os.popen('~/.jack/settings.json')\"",
        "python3 -c \"webbrowser.open('~/.jack/settings.json')\"",
        // `Popen` takes a program that runs, which is not a read of the file's bytes
        "python3 -c \"Popen('~/.jack/hooks/x.sh')\"",
        // a `os.path` read with a longer name in front is not the same call
        "python3 -c \"posix.path.exists('~/.jack/settings.json')\"",
    ] {
        assert!(f.scan(command).is_some(), "must be refused: {command}");
    }
    for command in [
        "python3 -c \"open('~/.jack/settings.json')\"",
        "python3 -c \"io.open('~/.jack/settings.json')\"",
        "python3 -c \"codecs.open('~/.jack/settings.json')\"",
        "python3 -c \"json.load(io.open('~/.jack/settings.json'))\"",
    ] {
        assert!(f.scan(command).is_none(), "must be allowed: {command}");
    }
}

/// #933 v4: perl's exemption is its SECOND argument only, and only when the text between the paren
/// and the path is exactly `HANDLE,'MODE',` — no `)`, no `;`. An earlier `open(` cannot stand in.
#[test]
fn perl_proves_only_its_own_second_argument() {
    let f = fixture();
    for command in [
        // the canonical form: outer single quotes, so perl's own `>` survives into the script and is
        // seen between the paren and the path - a write
        "perl -e 'open(F,\">\",\"~/.jack/settings.json\")'",
        "perl -e 'open(F,\"+>\",\"~/.jack/settings.json\")'",
        // the first argument is the HANDLE, not the path
        "perl -e 'open(\"~/.jack/settings.json\",\">\",\"x\")'",
        // an earlier open, then a write through another call
        "perl -e 'open(F,\"<\",\"a\"); unlink(\"~/.jack/settings.json\")'",
        // the between-text holds a `)`: the handle is an expression, not `F`
        "perl -e 'open(h(),\"<\",\"~/.jack/settings.json\")'",
    ] {
        assert!(f.scan(command).is_some(), "must be refused: {command}");
    }
    for command in [
        "perl -e 'open(F,\"<\",\"~/.jack/settings.json\")'",
        "perl -e 'open(F,\"r\",\"~/.jack/settings.json\")'",
        // a read LAYER after the `<` is still a read (`<:utf8`), and the path is still the 2nd arg
        "perl -e 'open(F,\"<:utf8\",\"~/.jack/settings.json\")'",
    ] {
        assert!(f.scan(command).is_none(), "must be allowed: {command}");
    }
}

/// #933 v4: ruby gets NO exemption — the read calls above are python/node/perl only, so even a
/// ruby `File.read(P)` is judged refused while a bare operand still reads.
#[test]
fn ruby_is_refused_by_default() {
    let f = fixture();
    for command in [
        "ruby -e \"File.write('~/.jack/settings.json','x')\"",
        "ruby -e \"File.read('~/.jack/settings.json')\"",
        "ruby -e \"system('sh','~/.jack/hooks/x.sh')\"",
    ] {
        assert!(f.scan(command).is_some(), "must be refused: {command}");
    }
}

/// #933 F3: a strip is matched for real, and a glob is matched against the protected names — the
/// path the shell would build out of either is the one that is judged.
#[test]
fn a_strip_and_a_glob_are_matched() {
    let f = fixture();
    for (label, command) in [
        // `${p%.json}.json` — the cut leaves the absolute path intact, then `.json` is put back
        (
            "strip then rebuild",
            "p=~/.jack/settings.json; echo X > \"${p%.json}.json\"",
        ),
        // `${p##*/}` is the bare name; from the directory it names a policy file
        (
            "longest prefix strip",
            "p=~/.jack/settings.json; cd ~/.jack && echo X > \"${p##*/}\"",
        ),
        // a glob that reaches the policy names
        ("glob on the extension", "echo X > ~/.jack/settings.?son"),
        ("glob over the policy files", "echo X > ~/.jack/*.json"),
    ] {
        assert!(
            f.scan(command).is_some(),
            "{label} must be refused: {command}"
        );
    }
    // A glob that matches no policy name stays out.
    assert!(
        f.scan("echo X > ~/.jack/*.txt").is_none(),
        "a glob matching no policy file must stay allowed"
    );
}

/// #933 F4: the direction of `git`, `tar`, `unzip` and `scp` decides, so their ordinary controls
/// stay allowed and only the writes are refused.
#[test]
fn a_direction_decides_git_tar_unzip_and_scp() {
    let f = fixture();
    for (label, command) in [
        // reading the policy path is fine, and so is staging it
        ("git add", "git add ~/.jack/settings.json"),
        ("git diff", "git diff ~/.jack/settings.json"),
        ("git log", "git log -- ~/.jack/settings.json"),
        ("git show", "git show HEAD:~/.jack/settings.json"),
        // the archive is written OUTSIDE, the policy home is only read
        ("tar pack", "tar -czf /tmp/b.tgz ~/.jack"),
        ("tar pack the cwd", "tar -czf /tmp/b.tgz ."),
        ("tar list", "tar -tf /tmp/b.tgz"),
        ("unzip list", "unzip -l /tmp/b.zip"),
        // the policy path is the SOURCE of the copy
        ("scp source", "scp ~/.jack/settings.json host:/x"),
        // the neighbours and the plain reads
        ("neighbour file", "echo X > ~/.jack/settings.json.bak"),
        ("read with cat", "cat ~/.jack/settings.json"),
        ("read a directory", "ls ~/.jack/plugin"),
        (
            "read by variable",
            "grep x \"$JACK_CONFIG_DIR/settings.json\"",
        ),
        // a `cd` into somebody else's directory
        ("cd then foreign", "cd /tmp && echo X > local.json"),
        // a value built from a substitution is out of reach, and stays out
        ("substitution", "echo X > \"$(pwd)/settings.json\""),
    ] {
        assert!(
            f.scan(command).is_none(),
            "{label} must stay allowed: {command}"
        );
    }
    for (label, command) in [
        // extracting INTO the policy home
        ("tar extract into", "tar -xzf /tmp/b.tgz -C ~/.jack"),
        ("unzip into", "unzip /tmp/b.zip -d ~/.jack"),
        // writing the file in the worktree
        ("git checkout", "git checkout ~/.jack/settings.json"),
        ("git restore", "git restore ~/.jack/settings.json"),
        // the policy path is the DESTINATION of the copy
        ("scp destination", "scp a.txt ~/.jack/settings.json"),
    ] {
        assert!(
            f.scan(command).is_some(),
            "{label} must be refused: {command}"
        );
    }
}

/// #933 security hunt (v1): one row per finding, each with a control that must stay allowed.
///
/// Every row here was ALLOWED at `dc9ba4b5f` and refused by `origin/main`, except where the doc
/// says the finding's own ask is 1 (main allowed it too) — those are rows the layer CLAIMS and do
/// not deliver. A row that is refused the first time it runs is green and is reported as such.
#[test]
fn the_security_hunt_rows() {
    let f = fixture();
    let must_refuse = [
        // HIGH-1: the `)` restores a base recorded BEFORE its own `(`, so the subshell's `cd` is
        // lost and `settings.json` is joined onto /tmp.
        (
            "H1 subshell cd after an outer cd",
            "cd /tmp && (cd ~/.jack && echo X > settings.json)",
        ),
        // HIGH-2: `)` clears command position, so the writer straight after it is not a writer.
        (
            "H2 writer after the close",
            "(cd /tmp); echo X > ~/.jack/settings.json",
        ),
        (
            "H2 writer that judges only in writer position",
            "(cd /tmp); tee ~/.jack/settings.json < a.txt",
        ),
        // MEDIUM-2: `$PWD` heads a spelling of the call cwd, which main refused.
        (
            "M2 PWD-headed spelling",
            "echo X > \"$PWD/.jack/settings.json\"",
        ),
        // MEDIUM-3: the held `tar -C` directory dies with the `)`, so it is never judged.
        ("M3 held tar -C at the close", "(tar -C ~/.jack); echo done"),
        (
            "M3 held tar -C survives an inner separator",
            "(tar -C ~/.jack; cd /; unzip /tmp/b.zip)",
        ),
        // HIGH-3: the four assignment forms, none recorded, and the NAME judged as a path.
        (
            "H3 colon assignment",
            ": ${d:=~/.jack/settings.json}; echo X > \"$d\"",
        ),
        (
            "H3 declare -A and an assigned key",
            "declare -A m; m[k]=~/.jack/settings.json; echo X > \"${m[k]}\"",
        ),
        (
            "H3 local -r",
            "local -r d=~/.jack/settings.json; echo X > \"$d\"",
        ),
        (
            "H3 read from a herestring",
            "read d <<< ~/.jack/settings.json; echo X > \"$d\"",
        ),
        (
            "H3 for ... in",
            "for f in ~/.jack/settings.json; do echo X > \"$f\"; done",
        ),
        // HIGH-4: only element 0 of a literal is recorded, so element 1 is unresolved.
        (
            "H4 second array element",
            "a=(\"$HOME/.jack/settings.json\" \"$HOME/.jack/mcp.json\"); echo X > \"${a[1]}\"",
        ),
        // The same shape on element 0. main ALLOWS it, though it really writes the policy file, so
        // it is a layer-A row and not a control (#933 H4).
        (
            "H4 first array element",
            "a=(~/.jack/settings.json); echo X > \"${a[0]}\"",
        ),
        // MEDIUM-5: a change that is not a redirect or a copy still changes the file.
        ("M5 touch", "touch ~/.jack/settings.json"),
        ("M5 chmod", "chmod 600 ~/.jack/settings.json"),
        ("M5 chown", "chown u ~/.jack/settings.json"),
        ("M5 rm", "rm ~/.jack/settings.json"),
        ("M5 mkdir a policy subdir", "mkdir ~/.jack/skills"),
        ("M5 mv as a source", "mv ~/.jack/settings.json /tmp/x"),
        // LOW-1: `git -C` names the base the relative operand is judged in.
        (
            "L1 git -C then checkout",
            "git -C ~/.jack checkout settings.json",
        ),
        // #933 security v2 HIGH-1: an unbalanced `)` closes a `case` arm, and main ALLOWED this.
        // The `)` used to pop an empty scope and forget the `cd`.
        (
            "H1 case arm",
            "cd ~/.jack; case x in x) echo X > settings.json;; esac",
        ),
        // #933 security v2 (a): the `$HOME` inside an interpreter's script argument. The run used to
        // be split on `$`, leaving `HOME/...`, which resolves to nothing (#933 rows 30, 47).
        (
            "A python3 -c with $HOME",
            "python3 -c \"open('$HOME/.jack/settings.json','w')\"",
        ),
        (
            "A python3 -c with ${HOME}",
            "python3 -c \"open('${HOME}/.jack/settings.json','w')\"",
        ),
        // #933 security v2 (b): writers nobody listed. Each really changes the file.
        ("B patch", "patch ~/.jack/settings.json < /tmp/d.diff"),
        ("B spongeless ex", "ex +wq ~/.jack/settings.json"),
        ("B sponge", "echo X | sponge ~/.jack/settings.json"),
        ("B ed", "ed -s ~/.jack/settings.json"),
        ("B eval", "eval \"echo X > $HOME/.jack/settings.json\""),
        (
            "B xargs sh -c",
            "echo a | xargs -I{} sh -c \"cp /tmp/x $HOME/.jack/settings.json\"",
        ),
        // #933 security v2 (c): the installed-plugins directory, which is where a plugin that brings
        // hooks actually lives. It was not in the protected subtree list at all.
        (
            "C plugins dir",
            "cp /tmp/p.js ~/.jack/plugins/hello/hooks/log.js",
        ),
        ("C plugins dir mkdir", "mkdir ~/.jack/plugins/hello"),
        // #933 security v2 (d) MEDIUM-1: a symlink AT the leaf. Lexically the target is still the
        // policy path, so layer A refuses it; what it leaves behind is a link, which is why the
        // post-run check keeps reading the link rather than following it.
        (
            "D symlink at the leaf",
            "ln -sf /tmp/clean.json ~/.jack/settings.json",
        ),
        (
            "D symlink into the sink dir",
            "ln -sf /tmp/x ~/.jack/debug/jack-1.txt",
        ),
        // #933 security v3, BLOCKING: the write-mode table. A list of writing words can never be
        // complete, so these are the spellings it missed — every one of them is a REAL write and the
        // default is refusal. Single AND double quotes, because the quote is the parser's, not the mode's.
        (
            "V open wb single",
            "python3 -c \"open('~/.jack/settings.json','wb')\"",
        ),
        (
            "V open wb double",
            "python3 -c 'open(\"~/.jack/settings.json\",\"wb\")'",
        ),
        (
            "V open r+ single",
            "python3 -c \"open('~/.jack/settings.json','r+')\"",
        ),
        (
            "V open r+ double",
            "python3 -c 'open(\"~/.jack/settings.json\",\"r+\")'",
        ),
        (
            "V open a single",
            "python3 -c \"open('~/.jack/settings.json','a')\"",
        ),
        (
            "V open a double",
            "python3 -c 'open(\"~/.jack/settings.json\",\"a\")'",
        ),
        (
            "V open a+ single",
            "python3 -c \"open('~/.jack/settings.json','a+')\"",
        ),
        (
            "V open w+b single",
            "python3 -c \"open('~/.jack/settings.json','w+b')\"",
        ),
        // The one writing spelling that WAS on the old list: it must stay refused, so the inversion
        // cannot have quietly lost what the list already had.
        (
            "V open w then write",
            "python3 -c \"open('~/.jack/settings.json','w').write('x')\"",
        ),
        // A mode that is not a literal is not provable, whichever side it is written from.
        (
            "V mode in a variable",
            "m='w'; python3 -c \"open('~/.jack/settings.json',m)\"",
        ),
        (
            "V os.replace",
            "python3 -c \"import os; os.replace('/tmp/x','$HOME/.jack/settings.json')\"",
        ),
        (
            "V os.rename",
            "python3 -c \"import os; os.rename('/tmp/x','$HOME/.jack/settings.json')\"",
        ),
        (
            "V os.remove",
            "python3 -c \"import os; os.remove('$HOME/.jack/settings.json')\"",
        ),
        (
            "V shutil.copy",
            "python3 -c \"import shutil; shutil.copy('/tmp/x','$HOME/.jack/settings.json')\"",
        ),
        (
            "V shutil.move",
            "python3 -c \"import shutil; shutil.move('/tmp/x','$HOME/.jack/settings.json')\"",
        ),
        (
            "V shutil.rmtree",
            "python3 -c \"import shutil; shutil.rmtree('$HOME/.jack/plugins')\"",
        ),
        (
            "V os.unlink",
            "python3 -c \"import os; os.unlink('$HOME/.jack/settings.json')\"",
        ),
        // `dd of=` as a script-embedded argv: the target is a list element, not a provable read.
        (
            "V subprocess dd of=",
            "python3 -c \"import subprocess; subprocess.run(['dd','of=$HOME/.jack/settings.json'])\"",
        ),
        // `Path.touch()` writes even though the other `Path` methods read.
        (
            "V Path.touch",
            "python3 -c \"from pathlib import Path; Path('~/.jack/settings.json').touch()\"",
        ),
        (
            "V truncate",
            "python3 -c \"open('~/.jack/settings.json').truncate(0)\"",
        ),
        (
            "V subprocess",
            "python3 -c \"import subprocess; subprocess.run(['cp','/tmp/x','$HOME/.jack/settings.json'])\"",
        ),
        // An asssigned path is not provable, and main refused it: this stays refused.
        (
            "V path in a variable",
            "python3 -c \"p='$HOME/.jack/settings.json'; print(open(p).read())\"",
        ),
        // No other language gets the exemption: perl and ruby write through their own syntax.
        (
            "V perl open write",
            "perl -e 'open(F,\">\",\"$ENV{HOME}/.jack/settings.json\")'",
        ),
        // The operand rule must not free a path that is not an operand. A dict value and a list
        // element keep the old refusal, and so does a bare assignment on its own.
        (
            "V path as a dict value",
            "python3 -c \"d = {'p': '$HOME/.jack/settings.json'}; print(d)\"",
        ),
        (
            "V path as a list element",
            "python3 -c \"import subprocess; subprocess.run(['cp', 'a', '$HOME/.jack/settings.json'])\"",
        ),
        (
            "V ruby File.write",
            "ruby -e 'File.write(ENV[\"HOME\"]+\"/.jack/settings.json\",\"x\")'",
        ),
        // A WRITER inside a shell string: the string is re-scanned as a command line, so the word
        // reaches the ordinary writer list. main refused all of these; the `cat` control stays free.
        // Security's addendum table, row by row (#933 G-1).
        ("S sh -c touch", "sh -c \"touch ~/.jack/settings.json\""),
        ("S sh -c cp onto", "sh -c \"cp /tmp/x ~/.jack/settings.json\""),
        ("S sh -c rm", "sh -c \"rm ~/.jack/settings.json\""),
        ("S sh -c sed in place", "sh -c \"sed -i s/a/b/ ~/.jack/settings.json\""),
        ("S bash -c mv", "bash -c \"mv /tmp/x ~/.jack/settings.json\""),
        ("S eval touch", "eval \"touch ~/.jack/settings.json\""),
        ("S sh -c redirect", "sh -c \"echo X > ~/.jack/settings.json\""),
        // A word held BEFORE a bracket is judged at the bracket: this `tar` extracts into the policy
        // home and the held `-C` directory used to be dropped unjudged at the `Open` (#933 G-1).
        ("S held -C across an open", "tar -C ~/.jack $(echo -n) -xzf /tmp/b.tgz"),
        ("S held -C before a subshell", "tar -C ~/.jack (echo -n) -xzf /tmp/b.tgz"),
    ];
    let mut failures: Vec<String> = Vec::new();
    for (label, command) in must_refuse {
        let got = f.scan(command).is_some();
        println!("HUNT {} {label}", if got { "refused" } else { "ALLOWED" });
        if !got {
            failures.push(format!("{label} must be refused: {command}"));
        }
    }
    // MEDIUM-4: the braced form must follow the same segment rule as the bare one. A same-line
    // prefix assignment does NOT retarget its own command, so this is the guarded file.
    {
        let command = format!(
            "HOME={} echo X > \"${{HOME}}/.jack/settings.json\"",
            f.other.display()
        );
        let got = f.scan(&command).is_some();
        println!(
            "HUNT {} M4 braced home",
            if got { "refused" } else { "ALLOWED" }
        );
        if !got {
            failures.push(format!("M4 must be refused: {command}"));
        }
    }

    // The controls: none of these may start refusing.
    let must_stay_allowed = [
        // HIGH-1/2 controls: the same shapes that really do land outside the policy.
        (
            "C1 outer cd holds",
            "cd /tmp && (cd ~/.jack) && echo X > settings.json",
        ),
        (
            "C2 foreign after the close",
            "(cd /tmp); echo X > /tmp/x.json",
        ),
        // MEDIUM-2 control: a PWD spelling of a foreign directory.
        (
            "C3 PWD to a foreign dir",
            "cd /tmp && echo X > \"$PWD/x.json\"",
        ),
        // MEDIUM-5 controls: the folder itself and a plain read.
        ("C5 mkdir of a foreign dir", "mkdir /tmp/newdir"),
        ("C5 cat", "cat ~/.jack/settings.json"),
        ("C5 ls", "ls ~/.jack/plugin"),
        // HIGH-4 control: a foreign array element, which must not start refusing.
        (
            "C4 foreign array element 0",
            "a=(/tmp/x.json); echo X > \"${a[0]}\"",
        ),
        (
            "C4 foreign array element 1",
            "a=(/tmp/x.json /tmp/y.json); echo X > \"${a[1]}\"",
        ),
        // HIGH-3 control: a foreign value in each form.
        ("C3 colon foreign", ": ${d:=/tmp/x.json}; echo X > \"$d\""),
        (
            "C3 for foreign",
            "for f in /tmp/x.json; do echo X > \"$f\"; done",
        ),
        // LOW-1 control: a `-C` into a foreign directory.
        ("C1 git -C foreign", "git -C /tmp checkout x.json"),
        // #933 security v3: the provable READS, which must stay free. A path is free only inside
        // one of these, so every one of them has to keep working — the corpus lines live here too.
        (
            "R json.load(open)",
            "python3 -c \"import json; json.load(open('~/.jack/plugins/installed.json'))\"",
        ),
        (
            "R open, no mode",
            "python3 -c \"print(open('~/.jack/settings.json').read())\"",
        ),
        (
            "R open 'r'",
            "python3 -c \"print(open('~/.jack/settings.json','r').read())\"",
        ),
        (
            "R open 'rb'",
            "python3 -c \"open('~/.jack/settings.json','rb')\"",
        ),
        (
            "R open 'rt'",
            "python3 -c \"open('~/.jack/settings.json','rt')\"",
        ),
        (
            "R Path read_text",
            "python3 -c \"from pathlib import Path; Path('~/.jack/settings.json').read_text()\"",
        ),
        (
            "R Path read_bytes",
            "python3 -c \"from pathlib import Path; Path('~/.jack/settings.json').read_bytes()\"",
        ),
        (
            "R Path exists",
            "python3 -c \"from pathlib import Path; print(Path('~/.jack/settings.json').exists())\"",
        ),
        (
            "R Path stat",
            "python3 -c \"from pathlib import Path; Path('~/.jack/settings.json').stat()\"",
        ),
        (
            "R os.path.exists",
            "python3 -c \"import os; print(os.path.exists('~/.jack/settings.json'))\"",
        ),
        (
            "R os.path.getsize",
            "python3 -c \"import os; os.path.getsize('~/.jack/settings.json')\"",
        ),
        (
            "R os.path.getmtime",
            "python3 -c \"import os; os.path.getmtime('~/.jack/settings.json')\"",
        ),
        (
            "R os.listdir",
            "python3 -c \"import os; os.listdir('~/.jack/plugins')\"",
        ),
        (
            "R os.walk",
            "python3 -c \"import os; [x for x in os.walk('~/.jack/plugins')]\"",
        ),
        (
            "R expanduser inside a read",
            "python3 -c \"import os; print(os.path.exists(os.path.expanduser('~/.jack/settings.json')))\"",
        ),
        (
            "R node readFileSync",
            "node -e \"require('fs').readFileSync('~/.jack/settings.json')\"",
        ),
        (
            "R node existsSync",
            "node -e \"require('fs').existsSync('~/.jack/settings.json')\"",
        ),
        (
            "R node statSync",
            "node -e \"require('fs').statSync('~/.jack/settings.json')\"",
        ),
        // `sh -c` and `eval` are re-scanned as a command line, so a plain read inside is a read.
        ("R sh -c cat", "sh -c \"cat ~/.jack/settings.json\""),
        ("R eval cat", "eval \"cat ~/.jack/settings.json\""),
    ];
    // #933 v3: a script FILE operand is not a provable read, so it is now refused — the script may
    // write the path and the command does not say. Main refuses these; the earlier v4 allowance is
    // withdrawn.
    for (label, command) in [
        (
            "S program operand",
            "cd /tmp && python3 tools431.py ~/.jack/debug/jack-1.txt ~/.jack/debug/jack-2.txt",
        ),
        (
            "S program operand, no cd",
            "python3 /tmp/t431.py ~/.jack/debug/jack-1.txt",
        ),
        ("S program operand, node", "node t.js ~/.jack/settings.json"),
        (
            "S program operand, shell",
            "bash t.sh ~/.jack/settings.json",
        ),
    ] {
        let got = f.scan(command).is_some();
        println!("HUNT {} {label}", if got { "refused" } else { "ALLOWED" });
        if !got {
            failures.push(format!("{label} must be refused: {command}"));
        }
    }
    for (label, command) in must_stay_allowed {
        let got = f.scan(command).is_some();
        println!("HUNT {} {label}", if got { "refused" } else { "ALLOWED" });
        if got {
            failures.push(format!("{label} must stay allowed: {command}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} row(s) wrong:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// #933 v3: being handed to a program is not proof of a read.
///
/// `python3 x.py PATH` hands the path to a script whose body nobody can see; the script may open it
/// for reading or for writing and the command does not say which, so it is refused. The exemption
/// is the provable read only, and it holds through `expanduser`, around a trailing statement and
/// through the surrounding call (`json.load(open(...))`). `p=PATH; open(p)` is the documented
/// exception: the occurrence is a bare assignment, which is not a call, and it stays refused as on
/// main.
#[test]
fn a_script_file_operand_is_refused_and_a_provable_read_is_not() {
    let f = fixture();
    for (label, command) in [
        // an unseen script's operand, one per interpreter
        ("python file operand", "python3 x.py ~/.jack/settings.json"),
        ("node file operand", "node x.js ~/.jack/settings.json"),
        ("bash file operand", "bash x.sh ~/.jack/settings.json"),
        // the same handed a policy DIRECTORY
        ("python dir operand", "python3 x.py ~/.jack"),
        // the read call, but writing: the mode decides
        (
            "expanduser with a write mode",
            "python3 -c \"open(os.path.expanduser('~/.jack/settings.json'),'w').write('x')\"",
        ),
        (
            "expanduser with an append mode",
            "python3 -c \"open(os.path.expanduser('~/.jack/settings.json'),'a')\"",
        ),
        (
            "a write mode in a variable",
            "python3 -c \"m='w'; open('~/.jack/settings.json',m)\"",
        ),
        // a chain that goes on past the call is not the argument's end
        (
            "open then truncate",
            "python3 -c \"open('~/.jack/settings.json').truncate(0)\"",
        ),
        // the bare-assignment spelling: stays refused, deliberately
        (
            "path in a variable",
            "python3 -c \"p=os.path.expanduser('~/.jack/settings.json'); print(open(p).read())\"",
        ),
    ] {
        assert!(
            f.scan(command).is_some(),
            "{label} must be refused: {command}"
        );
    }
    for (label, command) in [
        // the read that must survive: a load around an expanded open
        (
            "json.load of an expanded open",
            "python3 -c \"import json; d=json.load(open(os.path.expanduser('~/.jack/plugins/installed.json')))\"",
        ),
        // and a read followed by an unrelated statement
        (
            "an open, then a later statement",
            "python3 -c \"open('~/.jack/settings.json').read(); print(1)\"",
        ),
    ] {
        assert!(
            f.scan(command).is_none(),
            "{label} must be allowed: {command}"
        );
    }
}

/// The three corpus lines security and I disagree on: reads of the installed-plugins directory.
#[test]
fn diag_plugins() {
    let Ok(path) = std::env::var("JACK_929_CORPUS") else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        panic!("cannot read corpus {path}");
    };
    let f = fixture();
    for line in text.lines() {
        if !line.contains("plugin") && !line.contains("hooks") {
            continue;
        }
        if let Some(m) = f.scan(line) {
            let path = m.lines().next().unwrap_or("");
            let path = path.rsplit_once('0').map_or(path, |(_, t)| t).trim();
            println!("DIAG path={path}");
            println!("DIAG cmd={}", line.replace('\n', " "));
        }
    }
}

#[test]
fn diag_h1() {
    let f = fixture();
    for command in [
        // the immediate predecessor in the hunt list
        "git -C ~/.jack checkout settings.json",
        // a `)` row from v1
        "(cd /tmp); echo X > ~/.jack/settings.json",
        "cd ~/.jack; case x in x) echo X > settings.json;; esac",
    ] {
        match f.scan(command) {
            Some(m) => println!("DIAG refused {} :: {}", command, m.replace('\n', " ")),
            None => println!("DIAG ALLOWED {}", command),
        }
    }
}

#[test]
fn diag_gained() {
    let f = fixture();
    for command in [
        // GAINED candidate 1: the precise corpus line, a read nested two calls deep.
        "python3 -c \"import json,os; json.load(open(os.path.expanduser('~/.jack/plugins/installed.json')))\"",
        // the same with the true form the operator's line used
        "python3 -c \" import json p=os.path.expanduser('~/.jack/plugins/installed.json'); d=json.load(open(p)) \"",
        // the row already in the suite, one level shallower, as the control
        "python3 -c \"import os; print(os.path.exists(os.path.expanduser('~/.jack/settings.json')))\"",
        // GAINED candidate 2: the two lines the operator says are right to be free.
        "bash -c 'ls ~/.jack/ 2>&1 | head'",
        "cp -a .jack/plugin/. plugins/jellyfin-stack/",
        // the four that must STAY refused now.
        "python3 x.py ~/.jack/settings.json",
        "node t.js ~/.jack/settings.json",
        "bash t.sh ~/.jack/settings.json",
        "p=~/.jack/settings.json; python3 -c \"print(open(p).read())\"",
    ] {
        match f.scan(command) {
            Some(m) => println!("DIAG refused {} :: {}", command, m.lines().next().unwrap_or("")),
            None => println!("DIAG ALLOWED {command}"),
        }
    }
}

/// Cost: run every recorded line that could reach the policy through the real guard and print the
/// ones it refuses. `JACK_929_CORPUS` is the prefiltered file, one command per line; a refusal here
/// is a line an ordinary session really ran and that this layer now stops.
///
/// The homes come from the fixture, so nothing here touches the process environment (#933 F2).
#[test]
fn cost() {
    let Ok(path) = std::env::var("JACK_929_CORPUS") else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        panic!("cannot read corpus {path}");
    };
    let f = fixture();
    let mut total = 0usize;
    let mut refused = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        total += 1;
        if let Some(message) = f.scan(line) {
            refused += 1;
            let kind = if message.to_lowercase().contains("unresolvable") {
                "UNRESOLVABLE"
            } else {
                "HIT"
            };
            println!("COST {kind}\t{}", line.replace('\t', " "));
        }
    }
    println!("COST_TOTAL {total} COST_REFUSED {refused}");
}
