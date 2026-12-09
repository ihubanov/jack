//! The `/takeover` importer (#558) — the spec §11.1 assertions that need no real install.
//!
//! Every case drives the SHIPPED BINARY (`CARGO_BIN_EXE_jack`) exactly as a user does, with
//! `--root` pointing at a synthetic source tree and `JACK_CONFIG_DIR` at a scratch home. Using a
//! made-up source directory name is deliberate: the importer takes the source root from `--root`,
//! so the layout — `projects/<slug>/<uuid>.jsonl`, `agents/`, `skills/` — is what the test pins, and
//! this file carries no denylisted literal at all (spec §8).
//!
//! The load-bearing case is [`the_source_tree_is_unchanged_after_every_mode`]: spec §4 says the
//! read-only guarantee is a FACT a test asserts by hashing the tree, not a promise in prose, and it
//! must hold under `--force` too.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A scratch directory removed on drop, so a failing assertion does not leak a tree.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("jack-takeover-558-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch");
        Self { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Write one synthetic source tree with all four categories and two transcripts.
///
/// The shapes are the ones §5.1 calls out: an agent as a flat `<name>.md`, a skill as
/// `<name>/SKILL.md` with a `references/` file, a hook carrying an absolute path to the source root
/// (§6's rewrite case), plus the sidecars and the excluded items the spec names.
fn source_tree(root: &Path) {
    let agents = root.join("agents");
    fs::create_dir_all(&agents).expect("agents");
    fs::write(
        agents.join("demo-agent.md"),
        "---\nname: demo-agent\ndescription: a demo\n---\n\nReads {ROOT}/notes.md for context.\n"
            .replace("{ROOT}", &root.display().to_string()),
    )
    .expect("agent");

    // A skill with a live `SKILL.md`, a `.bak` sidecar and an `.off` sidecar — both observed in the
    // wild (§5.1), so both must be skipped and reported.
    let skill = root.join("skills").join("demo-skill");
    fs::create_dir_all(skill.join("references")).expect("skill");
    fs::write(
        skill.join("SKILL.md"),
        "# demo skill\nsee {ROOT}/helper.sh\n".replace("{ROOT}", &root.display().to_string()),
    )
    .expect("skill md");
    fs::write(skill.join("SKILL.md.bak-20261022"), "stale\n").expect("bak");
    fs::write(
        skill.join("references").join("notes.md"),
        "reference body\n",
    )
    .expect("ref");

    // A disabled sibling skill: its only body is `SKILL.md.off`, so it has no live name and is a
    // structural mismatch at the top level.
    let off = root.join("skills").join("disabled-skill");
    fs::create_dir_all(&off).expect("off dir");
    fs::write(off.join("SKILL.md.off"), "disabled\n").expect("off");

    let commands = root.join("commands");
    fs::create_dir_all(&commands).expect("commands");
    fs::write(commands.join("demo-command.md"), "# a command\n").expect("command");

    // A hook whose body names the source root: the §6 rewrite must remove that prefix.
    let hooks = root.join("hooks");
    fs::create_dir_all(&hooks).expect("hooks");
    fs::write(
        hooks.join("guard.sh"),
        format!("#!/bin/sh\nexec {}/agents/check.sh\n", root.display()),
    )
    .expect("hook");

    // The live-process registry the importer must NEVER copy (§5.4), and a credential file (§10).
    let sessions = root.join("sessions");
    fs::create_dir_all(&sessions).expect("sessions");
    fs::write(sessions.join("4242.json"), "{\"pid\":4242}\n").expect("pid registry");
    // The source's SETTINGS file (§10 — never imported), carrying a `hooks` block that WIRES
    // `guard.sh`. #743: the importer must translate this into a report line naming Jack's settings,
    // or the copied hook is silently inert.
    fs::write(
        root.join("settings.json"),
        serde_json::json!({
            "hooks": {
                "SessionStart": [{
                    "matcher": "",
                    "hooks": [{ "type": "command", "command": format!("bash {}/hooks/guard.sh", root.display()) }]
                }]
            },
            "permissions": { "allow": [] }
        })
        .to_string(),
    )
    .expect("settings");

    // Two transcripts; the older one is what `latest` must NOT pick.
    let proj = root.join("projects").join("-work-demo");
    fs::create_dir_all(&proj).expect("projects");
    let record = |cwd: &str, ts: &str, text: &str| {
        format!(
            "{}\n",
            serde_json::json!({
                "type": "user",
                "cwd": cwd,
                "timestamp": ts,
                "message": { "role": "user", "content": text },
            })
        )
    };
    fs::write(
        proj.join("aaaa-1111.jsonl"),
        record("/work/demo", "2026-01-01T00:00:00Z", "older turn"),
    )
    .expect("older transcript");
    fs::write(
        proj.join("bbbb-2222.jsonl"),
        [
            record("/work/demo", "2026-02-02T00:00:00Z", "newer turn one"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "assistant",
                    "cwd": "/work/demo",
                    "timestamp": "2026-02-02T00:00:01Z",
                    "message": { "role": "assistant", "content": "reply" },
                })
            ),
        ]
        .concat(),
    )
    .expect("newer transcript");
}

/// Write a PROJECT-layer source tree under `repo` — the repository's own source config (#743).
///
/// This is the tree #743 was filed about: a repository carrying its OWN agents, which the importer
/// never read because it used the user root for the project pass too. It is deliberately a
/// DIFFERENT item from the user tree's `demo-agent`, so a test can tell which layer an item came
/// from by its name alone.
fn project_source_tree(repo: &Path) {
    // The literal is the source layout name, pinned once in `ops/publish-voice-allow.txt` for this
    // line: jack-cli has no lib target, so `tests/` cannot import `SOURCE_CONFIG_DIR_NAMES` (#242
    // ruling 2), exactly as the #587 and #736 fixtures above already do.
    let dir = repo.join(".claude");
    let agents = dir.join("agents");
    fs::create_dir_all(&agents).expect("project agents");
    fs::write(
        agents.join("project-agent.md"),
        "---\nname: project-agent\ndescription: a project agent\n---\n\nProject-scoped.\n",
    )
    .expect("project agent");

    // A project skill: skills DO have a project layer, and this one is not in `source_tree`.
    let skill = dir.join("skills").join("project-skill");
    fs::create_dir_all(&skill).expect("project skill");
    fs::write(skill.join("SKILL.md"), "# project skill\n").expect("project skill md");

    // A hook is written here on purpose: hooks have NO project layer, so nothing may copy it.
    let hooks = dir.join("hooks");
    fs::create_dir_all(&hooks).expect("project hooks");
    fs::write(hooks.join("project-guard.sh"), "#!/bin/sh\nexit 0\n").expect("project hook");

    // A SETTINGS entry wiring the USER hook, which is what must be translated into the note.
    fs::write(
        dir.join("settings.json"),
        serde_json::json!({
            "hooks": {
                "SessionStart": [{
                    "hooks": [{ "type": "command", "command": "bash {}/hooks/guard.sh" }]
                }]
            }
        })
        .to_string()
        .replace("{R}", &dir.display().to_string()),
    )
    .expect("project settings");
}

/// Run the binary with `JACK_CONFIG_DIR` and an optional working directory.
///
/// No source-root env override is cleared here and none needs to be: `--root` outranks the env
/// override in `source::resolve`, so every call below is pinned to the scratch tree regardless of
/// what CI's environment holds.
///
/// `cwd: None` means the run's own scratch directory, NEVER the inherited one. `config` writes a
/// project layer at `<cwd>/.jack`, so inheriting cwd made every such call write into the crate
/// directory of the checkout — a project layer appearing inside the repo, and parallel tests in one
/// binary racing on the same paths, which is how this failed CI: a second test's import was refused
/// because the first test's `+x`/`SKILL.md` was already sitting at
/// `<crate>/.jack/skills/demo-skill/SKILL.md`. The parent of the scratch home is the scratch root
/// every case already owns, so the project layer lands there, isolated per case.
fn jack(home: &Path, cwd: Option<&Path>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("takeover").args(args);
    cmd.env("JACK_CONFIG_DIR", home);
    match cwd {
        Some(dir) => cmd.current_dir(dir),
        None => cmd.current_dir(home.parent().unwrap_or(home)),
    };
    cmd.output().expect("run jack")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

/// A content fingerprint of a whole tree — the read-only proof (§4).
///
/// Records path, kind, size, mode, mtime and a digest of the bytes. `.credentials.json` and other
/// excluded files are still fingerprinted by metadata, because a write to them would be a write.
fn fingerprint(root: &Path) -> Vec<String> {
    fn walk(root: &Path, rel: &Path, rows: &mut Vec<String>) {
        let Ok(rd) = fs::read_dir(root.join(rel)) else {
            return;
        };
        let mut children: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        children.sort();
        for path in children {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let child = rel.join(name);
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::MetadataExt;
                meta.mode()
            };
            #[cfg(not(unix))]
            let mode = 0u32;
            if meta.is_dir() {
                rows.push(format!("{}|dir|{mode}", child.display()));
                walk(root, &child, rows);
                continue;
            }
            let digest = if name == ".credentials.json" {
                // Never read for content (§10) — metadata alone detects a write.
                "unread".to_string()
            } else {
                let bytes = fs::read(&path).unwrap_or_default();
                let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
                for byte in bytes {
                    hash ^= u64::from(byte);
                    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
                }
                format!("{hash:016x}")
            };
            rows.push(format!(
                "{}|{}|{mode}|{mtime}|{digest}",
                child.display(),
                meta.len()
            ));
        }
    }
    let mut rows = Vec::new();
    walk(root, Path::new(""), &mut rows);
    rows.sort();
    rows
}

#[test]
fn detect_reports_the_four_categories_and_writes_nothing() {
    let scratch = Scratch::new("detect");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);

    let before_src = fingerprint(&src);
    let out = jack(&home, None, &["detect", "--root", src.to_str().unwrap()]);
    assert!(out.status.success(), "detect exits 0: {}", stderr_of(&out));

    let text = stdout_of(&out);
    for label in ["agent", "skill", "command", "hook"] {
        assert!(text.contains(label), "detect reports `{label}`:\n{text}");
    }
    assert!(
        text.contains("aaaa-1111"),
        "detect lists transcripts:\n{text}"
    );
    assert!(
        text.contains("bbbb-2222"),
        "detect lists transcripts:\n{text}"
    );

    // §11.1(1): the source is byte-identical and no destination tree was created.
    assert_eq!(
        before_src,
        fingerprint(&src),
        "detect must not touch the source"
    );
    assert!(
        !home.exists(),
        "detect must not create the destination home: {}",
        home.display()
    );
}

#[test]
fn the_source_tree_is_unchanged_after_every_mode() {
    let scratch = Scratch::new("readonly");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    let cwd = scratch.path.join("proj");
    fs::create_dir_all(&src).expect("src");
    fs::create_dir_all(&cwd).expect("cwd");
    source_tree(&src);

    let before = fingerprint(&src);
    let root = src.to_str().unwrap();

    // Every mode the spec names in §11.1(2), including --force, and including the modes that WRITE.
    let runs: [&[&str]; 5] = [
        &["detect", "--root", root],
        &["config", "--root", root, "--dry-run"],
        &["config", "--root", root],
        &["config", "--root", root, "--force"],
        &["session", "bbbb-2222", "--root", root],
    ];
    for args in runs {
        let out = jack(&home, Some(&cwd), args);
        assert!(
            out.status.success(),
            "`{args:?}` failed: {}",
            stderr_of(&out)
        );
        assert_eq!(
            before,
            fingerprint(&src),
            "`{args:?}` modified the source tree — the source is read-only under EVERY flag (§4)"
        );
    }
}

#[test]
fn dry_run_writes_nothing_and_reports_the_same_items() {
    let scratch = Scratch::new("dryrun");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    let dry = jack(&home, None, &["config", "--root", root, "--dry-run"]);
    assert!(dry.status.success(), "dry run exits 0: {}", stderr_of(&dry));
    assert!(
        !home.exists(),
        "--dry-run created the destination home: {}",
        home.display()
    );
    let dry_text = stdout_of(&dry);
    let dry_rows: Vec<String> = dry_text.lines().map(str::to_string).collect();
    assert!(!dry_rows.is_empty(), "a dry run still reports items");

    // #736: a dry run says so BEFORE the columns, so the mode is read rather than inferred, and
    // its rows are in the conditional tense. Both are asserted here because either alone leaves the
    // original complaint half-fixed: a header over rows that read `create` still looks like a run
    // that happened, and a `would create` row with no banner reads as one item's wording.
    let (header, dry_items) = dry_rows
        .split_first()
        .expect("a dry run reports at least a header");
    assert!(
        header.contains("DRY RUN"),
        "the dry run leads with a DRY RUN banner (#736):\n{dry_text}"
    );
    assert!(
        dry_items.iter().any(|row| row.contains("would create")),
        "a dry run's rows are prospective (`would create`), not a report of a write:\n{dry_text}"
    );
    assert!(
        !dry_text.lines().any(|row| row.contains(" created ")),
        "no row may claim a write the dry run did not make:\n{dry_text}"
    );

    // §11.1(3): the dry run enumerates the same items the real run then imports.
    let real = jack(&home, None, &["config", "--root", root]);
    assert!(
        real.status.success(),
        "real run exits 0: {}",
        stderr_of(&real)
    );
    let real_text = stdout_of(&real);
    let real_rows: Vec<String> = real_text.lines().map(str::to_string).collect();
    assert_eq!(
        dry_items.len(),
        real_rows.len(),
        "the dry run and the real run must enumerate the same items\n\
         dry: {dry_rows:?}\nreal: {real_rows:?}"
    );

    // The SAME items, told apart by tense and nothing else: the action column differs, the rest of
    // the row (category, path, reason) does not — so the two reports stay comparable line for line.
    let without_action = |rows: &[String], word: &str| -> Vec<String> {
        rows.iter()
            .map(|row| row.replace(word, ""))
            .map(|row| row.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect()
    };
    assert_eq!(
        without_action(dry_items, "would create"),
        without_action(&real_rows, "created"),
        "a dry row and its real counterpart must differ only in the verb's tense\n\
         dry: {dry_items:?}\nreal: {real_rows:?}"
    );

    // And the real run is NOT announced with a banner — `created <path>` is its own claim.
    assert!(
        !real_text.contains("DRY RUN"),
        "a real run carries no dry-run banner:\n{real_text}"
    );
}

#[test]
fn force_overwrites_and_without_it_a_differing_file_is_refused() {
    let scratch = Scratch::new("force");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    // First import creates the destination.
    let first = jack(&home, None, &["config", "--root", root]);
    assert!(
        first.status.success(),
        "first import: {}",
        stderr_of(&first)
    );
    let dest = home.join("agents").join("demo-agent.md");
    assert!(dest.is_file(), "the agent landed at {}", dest.display());

    // Make the destination DIFFER from what a fresh import produces, so the next run must decide.
    fs::write(&dest, "locally edited\n").expect("edit dest");
    let before_src = fingerprint(&src);

    // Without --force: refused, exit 1, the path named on stderr, and the file left alone (§3.5).
    let refused = jack(&home, None, &["config", "--root", root]);
    assert_eq!(
        refused.status.code(),
        Some(1),
        "a differing destination without --force must exit 1"
    );
    let err = stderr_of(&refused);
    assert!(
        err.contains("demo-agent.md"),
        "the refusal names the path on stderr:\n{err}"
    );
    assert_eq!(
        fs::read_to_string(&dest).unwrap(),
        "locally edited\n",
        "a refusal must not write"
    );

    // With --force: the destination is replaced (§3.5) and the source still is not.
    let forced = jack(&home, None, &["config", "--root", root, "--force"]);
    assert!(
        forced.status.success(),
        "--force exits 0: {}",
        stderr_of(&forced)
    );
    let rewritten = fs::read_to_string(&dest).unwrap();
    assert!(
        !rewritten.contains(root),
        "the overwrite must carry the rewritten path:\n{rewritten}"
    );
    assert_eq!(
        before_src,
        fingerprint(&src),
        "--force must not touch the source"
    );
}

#[test]
fn a_second_import_is_idempotent_and_reports_a_skip() {
    let scratch = Scratch::new("idem");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    assert!(jack(&home, None, &["config", "--root", root])
        .status
        .success());
    let dest = home.join("agents").join("demo-agent.md");
    let after_first = fs::read(&dest).unwrap();

    // §6: importing twice is NOT an error and does not double-rewrite; already-current is a skip.
    let second = jack(&home, None, &["config", "--root", root]);
    assert!(
        second.status.success(),
        "a second import is not an error (§6): {}",
        stderr_of(&second)
    );
    let text = stdout_of(&second);
    assert!(
        text.contains("skip") && text.contains("already current"),
        "the second import reports already-current:\n{text}"
    );
    assert_eq!(
        after_first,
        fs::read(&dest).unwrap(),
        "the second import must leave the destination byte-identical"
    );
}

#[test]
fn imported_files_carry_no_source_root_prefix() {
    let scratch = Scratch::new("rewrite");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    assert!(jack(&home, None, &["config", "--root", root])
        .status
        .success());

    // §6's test: NO imported file contains the source root prefix.
    let mut checked = 0usize;
    for (path, contents) in walk_files(&home) {
        let text = String::from_utf8_lossy(&contents);
        assert!(
            !text.contains(root),
            "{} still names the source root after import:\n{text}",
            path.display()
        );
        checked += 1;
    }
    assert!(
        checked >= 4,
        "expected the four categories to land, saw {checked}"
    );

    // And the rewrite REACHED the places the spec names: the hook and the skill body.
    let hook = fs::read_to_string(home.join("hooks").join("guard.sh")).unwrap();
    assert!(
        hook.contains(home.to_str().unwrap()),
        "the hook command was rewritten to Jack's home:\n{hook}"
    );
    let skill =
        fs::read_to_string(home.join("skills").join("demo-skill").join("SKILL.md")).unwrap();
    assert!(
        skill.contains(home.to_str().unwrap()),
        "the skill body was rewritten to Jack's home:\n{skill}"
    );
}

fn walk_files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = fs::read(&path) {
                out.push((path, bytes));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn only_live_names_import_and_the_skips_are_reported() {
    let scratch = Scratch::new("live");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    let out = jack(&home, None, &["config", "--root", root]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let text = stdout_of(&out);

    // §11.1(7): the live `SKILL.md` imports; the `.bak` sidecar and the `.off`-only skill are
    // skipped and NAMED.
    assert!(
        home.join("skills")
            .join("demo-skill")
            .join("SKILL.md")
            .is_file(),
        "the live SKILL.md must import"
    );
    assert!(
        !home
            .join("skills")
            .join("demo-skill")
            .join("SKILL.md.bak-20261022")
            .exists(),
        "a .bak sidecar must never import"
    );
    assert!(
        !home.join("skills").join("disabled-skill").exists(),
        "a skill whose only body is SKILL.md.off must not import"
    );
    assert!(
        text.contains("not the live name"),
        "the sidecar skip is reported with its reason:\n{text}"
    );
    assert!(
        text.contains("structural mismatch"),
        "the .off-only skill is reported as a structural mismatch:\n{text}"
    );
}

#[test]
fn the_live_registry_and_settings_are_never_imported() {
    let scratch = Scratch::new("exclude");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    assert!(jack(&home, None, &["config", "--root", root])
        .status
        .success());
    assert!(jack(&home, None, &["session", "bbbb-2222", "--root", root])
        .status
        .success());

    // §11.1(8)/§5.4: no `<pid>.json` from `sessions/` may ever land in Jack's home, and §10's
    // settings file is excluded too.
    for (path, _) in walk_files(&home) {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        assert_ne!(
            name,
            "4242.json",
            "the live registry was imported: {}",
            path.display()
        );
        assert_ne!(
            name,
            "settings.json",
            "settings were imported: {}",
            path.display()
        );
    }
    assert!(
        !home.join("sessions").exists(),
        "the importer must never create a sessions/ directory in Jack's home"
    );
}

#[test]
fn a_session_lands_under_the_slug_of_its_recorded_cwd() {
    let scratch = Scratch::new("slug");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    // The caller's directory differs from the transcript's recorded cwd on purpose (§7 decision 1).
    let caller = scratch.path.join("elsewhere");
    fs::create_dir_all(&src).expect("src");
    fs::create_dir_all(&caller).expect("caller");
    source_tree(&src);
    let root = src.to_str().unwrap();

    let out = jack(
        &home,
        Some(&caller),
        &["session", "bbbb-2222", "--root", root],
    );
    assert!(out.status.success(), "session import: {}", stderr_of(&out));

    // The destination slug is the RECORDED cwd's, not the caller's: `/work/demo` -> `-work-demo`.
    let dest = home
        .join("projects")
        .join("-work-demo")
        .join("bbbb-2222.jsonl");
    assert!(
        dest.is_file(),
        "the transcript must land under its own cwd slug at {} (it is at {:?})",
        dest.display(),
        walk_files(&home)
            .iter()
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        !home
            .join("projects")
            .join("-")
            .join("bbbb-2222.jsonl")
            .exists(),
        "the transcript must NOT be filed under the caller's slug"
    );

    // §7: the printed line names the directory to run it from, because the resume is slug-scoped.
    let line = stdout_of(&out);
    assert!(
        line.contains("bbbb-2222"),
        "stdout carries the resume line:\n{line}"
    );
    assert!(
        line.contains("/work/demo") && line.contains("jack --resume"),
        "the line must be runnable from the recorded cwd:\n{line}"
    );
}

#[test]
fn latest_picks_the_newest_transcript_by_mtime() {
    let scratch = Scratch::new("latest");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    let out = jack(&home, None, &["session", "latest", "--root", root]);
    assert!(out.status.success(), "latest: {}", stderr_of(&out));
    // `source_tree` writes the newer transcript last, so it is the newest by mtime (§5.3).
    assert!(
        home.join("projects")
            .join("-work-demo")
            .join("bbbb-2222.jsonl")
            .is_file(),
        "`latest` must pick the newest transcript by mtime"
    );
    assert!(
        !home
            .join("projects")
            .join("-work-demo")
            .join("aaaa-1111.jsonl")
            .exists(),
        "`latest` must import exactly one transcript"
    );
}

#[test]
fn project_only_and_global_only_narrow_their_half() {
    let scratch = Scratch::new("scope");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    let cwd = scratch.path.join("proj");
    fs::create_dir_all(&src).expect("src");
    fs::create_dir_all(&cwd).expect("proj");
    source_tree(&src);
    let root = src.to_str().unwrap();

    // Global only: the config home gets the skills, the project layer stays absent.
    let g = jack(
        &home,
        Some(&cwd),
        &["config", "--root", root, "--global-only"],
    );
    assert!(g.status.success(), "--global-only: {}", stderr_of(&g));
    assert!(
        home.join("skills")
            .join("demo-skill")
            .join("SKILL.md")
            .is_file(),
        "--global-only must populate the config home"
    );
    assert!(
        !cwd.join(".jack").exists(),
        "--global-only must not touch the project layer"
    );

    // Project only, into a fresh home: the project layer gets the REPOSITORY's own items, and the
    // home stays empty. #743: the project pass reads the source config dir under `<cwd>`, never the
    // user root — reading it is the defect the operator measured, where 18 USER skills landed in
    // the project.
    project_source_tree(&cwd);
    let home2 = scratch.path.join("home2");
    let p = jack(
        &home2,
        Some(&cwd),
        &["config", "--root", root, "--project-only"],
    );
    assert!(p.status.success(), "--project-only: {}", stderr_of(&p));
    // #882: a source root the loader reads LIVE is no longer copied — `cwd/.claude/skills` is
    // exactly such a root, so the skill is reported `read live` instead of frozen into `.jack`.
    assert!(
        stdout_of(&p).contains("read live"),
        "a live-served project skill is reported with its reason:\n{}",
        stdout_of(&p)
    );
    assert!(
        !cwd.join(".jack")
            .join("skills")
            .join("project-skill")
            .exists(),
        "a live-served skill must not also be copied, or the copy shadows it"
    );
    assert!(
        cwd.join(".claude")
            .join("skills")
            .join("project-skill")
            .join("SKILL.md")
            .is_file(),
        "the skill still lives in the source tree"
    );
    assert!(
        !cwd.join(".jack").join("skills").join("demo-skill").exists(),
        "a USER skill must never land in the project layer (#743)"
    );
    assert!(
        !home2.join("skills").exists(),
        "--project-only must not populate the config home"
    );

    // Both together is a usage error and imports nothing (§3.3, §11.1(5)).
    let home3 = scratch.path.join("home3");
    let both = jack(
        &home3,
        Some(&cwd),
        &["config", "--root", root, "--project-only", "--global-only"],
    );
    assert!(!both.status.success(), "the two scope flags conflict");
    assert!(
        !home3.exists(),
        "a usage error must import nothing: {}",
        home3.display()
    );
}

#[test]
fn an_unsuccessful_action_exits_one_with_empty_stdout() {
    let scratch = Scratch::new("fail");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    // An unknown session id: exit 1, stdout empty (§3.3, §11.1(10)).
    let out = jack(&home, None, &["session", "does-not-exist", "--root", root]);
    assert_eq!(out.status.code(), Some(1), "an unknown id exits 1");
    assert!(
        stdout_of(&out).is_empty(),
        "an error leaves stdout empty, got {:?}",
        stdout_of(&out)
    );
    assert!(
        !stderr_of(&out).is_empty(),
        "the error is explained on stderr"
    );

    // A missing source root: exit 1, stdout empty.
    let missing = scratch.path.join("nope");
    let out = jack(
        &home,
        None,
        &["detect", "--root", missing.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stdout_of(&out).is_empty(), "an error leaves stdout empty");
}

#[test]
fn an_empty_source_is_a_finding_not_a_failure() {
    let scratch = Scratch::new("empty");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    let root = src.to_str().unwrap();

    // §3.3 + §11.1(10): exit 0 includes "nothing to import".
    let out = jack(&home, None, &["config", "--root", root]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "an empty source exits 0: {}",
        stderr_of(&out)
    );

    let list = jack(&home, None, &["session", "list", "--root", root]);
    assert_eq!(list.status.code(), Some(0), "an empty list is a finding");
    assert!(
        stdout_of(&list).contains("no sessions"),
        "the empty list says so:\n{}",
        stdout_of(&list)
    );
}

#[test]
fn session_list_and_info_report_without_writing() {
    let scratch = Scratch::new("listinfo");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    let before = fingerprint(&src);
    let list = jack(&home, None, &["session", "list", "--root", root]);
    assert!(list.status.success(), "list: {}", stderr_of(&list));
    let text = stdout_of(&list);
    assert!(
        text.contains("aaaa-1111") && text.contains("bbbb-2222"),
        "list:\n{text}"
    );
    assert!(
        text.contains("/work/demo"),
        "list shows the recorded cwd:\n{text}"
    );

    let info = jack(
        &home,
        None,
        &["session", "info", "bbbb-2222", "--root", root],
    );
    assert!(info.status.success(), "info: {}", stderr_of(&info));
    let text = stdout_of(&info);
    assert!(
        text.contains("records:"),
        "info reports record counts:\n{text}"
    );
    assert!(
        text.contains("user") && text.contains("assistant"),
        "info lists record types:\n{text}"
    );

    // Both are read-only, and neither creates the destination (§5.2).
    assert_eq!(
        before,
        fingerprint(&src),
        "list/info must not touch the source"
    );
    assert!(!home.exists(), "list/info must not create Jack's home");
}

#[test]
fn a_malformed_session_verb_is_refused_without_writing() {
    let scratch = Scratch::new("malformed");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    // §11.1(11): a malformed verb does not silently become an import of a session named "bogus".
    let out = jack(&home, None, &["session", "info", "--root", root]);
    assert!(!out.status.success(), "`session info` with no id must fail");
    assert!(!home.exists(), "a usage error imports nothing");

    let out = jack(&home, None, &["session", "list", "extra", "--root", root]);
    assert!(!out.status.success(), "`session list extra` must fail");
    assert!(!home.exists(), "a usage error imports nothing");
}

/// #589 point 2: a list must never hide sessions behind a cap.
///
/// The operator hit exactly this: 139 sessions printed as 20 rows and `… 119 more`, which is a
/// dead end — the rows existed and no command surfaced them. The default is now EVERY row, and
/// truncation happens only when the caller asks for it with `--limit`, which says how to undo it.
#[test]
fn the_session_list_never_hides_a_row_behind_a_cap() {
    let scratch = Scratch::new("no-truncation");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    // More sessions than the old hardcoded cap of 20, so the old code would have truncated here.
    let proj = src.join("projects").join("-work-demo");
    let mut ids = Vec::new();
    for n in 0..25 {
        let id = format!("cccc-{n:04}");
        let line = serde_json::json!({
            "type": "user",
            "cwd": "/work/demo",
            "timestamp": format!("2026-03-01T00:00:{n:02}Z"),
            "message": { "role": "user", "content": format!("turn {n}") },
        });
        fs::write(proj.join(format!("{id}.jsonl")), format!("{line}\n")).expect("transcript");
        ids.push(id);
    }

    // Non-interactive (piped) output: every session is listed, and nothing says "more".
    let out = jack(&home, None, &["session", "list", "--root", root]);
    assert!(out.status.success(), "list exits 0: {}", stderr_of(&out));
    let text = stdout_of(&out);
    for id in &ids {
        assert!(
            text.contains(id.as_str()),
            "{id} must be listed — no silent truncation:\n{text}"
        );
    }
    // Asserted on the truncation line's own wording, not the bare word "more": a session NAME may
    // contain "more", and a bare substring check would then fail for the wrong reason.
    assert!(
        !text.contains("omit --limit"),
        "an untruncated list says nothing about more rows:\n{text}"
    );

    // `detect` renders the same rows, so it must not truncate either.
    let detected = jack(&home, None, &["detect", "--root", root]);
    assert!(
        detected.status.success(),
        "detect: {}",
        stderr_of(&detected)
    );
    let text = stdout_of(&detected);
    for id in &ids {
        assert!(
            text.contains(id.as_str()),
            "detect must list {id} too:\n{text}"
        );
    }

    // An explicit `--limit` truncates, and the remainder is REACHABLE: the line names the flag that
    // lifts it and the exact number of rows held back, so the cap is a choice rather than a dead end.
    //
    // The remainder count is asserted rather than "which 5 rows showed": the order is newest-first by
    // mtime, and two files written in the same filesystem tick would make a positional assertion flaky.
    // 27 sessions exist (2 from the fixture + 25 here), so `--limit 5` holds back exactly 22.
    let capped = jack(
        &home,
        None,
        &["session", "list", "--limit", "5", "--root", root],
    );
    assert!(
        capped.status.success(),
        "list --limit: {}",
        stderr_of(&capped)
    );
    let text = stdout_of(&capped);
    assert!(
        text.contains("--limit"),
        "a truncated list must say how to see the rest:\n{text}"
    );
    assert!(
        text.contains("22 more"),
        "`--limit 5` of 27 sessions must report exactly 22 held back:\n{text}"
    );
    let listed = ids.iter().filter(|id| text.contains(id.as_str())).count();
    assert!(
        listed < ids.len(),
        "`--limit 5` must actually truncate:\n{text}"
    );
}

/// #587: the operator's real source is the RENAMED layout, not only the official name. `detect`
/// must find it under `$HOME` and SAY which layout it used, so the operator can tell which install
/// is being read.
///
/// Driven on a SYNTHETIC home (never a live install): the bare-named default is what #587 changed,
/// so this is the one case that cannot use `--root` — `HOME` is pointed at the scratch root instead.
#[test]
fn detect_finds_the_renamed_layout_and_names_it() {
    let scratch = Scratch::new("renamed-layout");
    let home = scratch.path.join("home");
    fs::create_dir_all(&home).expect("home");
    let src = home.join(".claude-local");
    fs::create_dir_all(&src).expect("renamed source");
    source_tree(&src);

    let before_src = fingerprint(&src);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("takeover").arg("detect");
    cmd.env("JACK_CONFIG_DIR", scratch.path.join("jackhome"));
    cmd.env("HOME", &home);
    // The env override would win over the probe; clear it so the default arm is what runs.
    cmd.env_remove("CLAUDE_CONFIG_DIR");
    cmd.current_dir(&scratch.path);
    let out = cmd.output().expect("run jack");
    assert!(out.status.success(), "detect exits 0: {}", stderr_of(&out));

    let text = stdout_of(&out);
    assert!(
        text.contains("the renamed layout"),
        "detect must say WHICH layout it read:\n{text}"
    );
    assert!(
        text.contains(src.to_str().unwrap()),
        "detect must report the renamed source path:\n{text}"
    );
    // §4 still holds on the new path: discovering it must not touch it.
    assert_eq!(
        before_src,
        fingerprint(&src),
        "detect must not touch the source"
    );
}

/// #589 point 2: the **bare** `takeover session` degrades to the plain list when stdout is not a
/// TTY, and that degraded list is the same every-row listing rather than a capped one.
///
/// The existing no-truncation case drives `session list` and `detect` explicitly. This drives the
/// bare verb, which is the path an operator's agent harness (or any pipe) actually takes, and pins
/// that the degrade lists every session and says nothing about `--limit`.
#[test]
fn the_bare_session_degrades_to_an_untruncated_list_when_not_a_tty() {
    let scratch = Scratch::new("bare-degrade");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    let proj = src.join("projects").join("-work-demo");
    let mut ids = Vec::new();
    for n in 0..25 {
        let id = format!("dddd-{n:04}");
        let line = serde_json::json!({
            "type": "user",
            "cwd": "/work/demo",
            "timestamp": format!("2026-03-01T00:00:{n:02}Z"),
            "message": { "role": "user", "content": format!("turn {n}") },
        });
        fs::write(proj.join(format!("{id}.jsonl")), format!("{line}\n")).expect("transcript");
        ids.push(id);
    }

    // `Command::output` gives jack a pipe on stdout, so this is the non-TTY branch.
    let out = jack(&home, None, &["session", "--root", root]);
    assert!(
        out.status.success(),
        "bare session exits 0: {}",
        stderr_of(&out)
    );
    let text = stdout_of(&out);
    for id in &ids {
        assert!(
            text.contains(id.as_str()),
            "{id} must be listed by the degraded form:\n{text}"
        );
    }
    assert!(
        !text.contains("omit --limit"),
        "the degraded list is untruncated:\n{text}"
    );
}

/// #589 point 1: a long session name reaches the listing with its cut at a **word boundary**, so
/// the name a person picks by stays readable instead of ending mid-word.
#[test]
fn a_long_name_is_listed_cut_at_a_word() {
    let scratch = Scratch::new("long-name");
    let src = scratch.path.join("src");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    source_tree(&src);
    let root = src.to_str().unwrap();

    let proj = src.join("projects").join("-work-demo");
    let long = "deploy the staging cluster to the far east region";
    let line = serde_json::json!({
        "type": "assistant",
        "cwd": "/work/demo",
        "timestamp": "2026-03-01T00:00:00Z",
        "customTitle": long,
        "message": { "role": "assistant", "content": "ok" },
    });
    fs::write(proj.join("eeee-0001.jsonl"), format!("{line}\n")).expect("transcript");

    let out = jack(&home, None, &["session", "list", "--root", root]);
    assert!(out.status.success(), "list: {}", stderr_of(&out));
    let text = stdout_of(&out);

    // The EXACT cell: the whole words that fit, then the marker. The name is chosen so a character
    // cut and a word cut differ here — a character cut keeps a lone `re` from `region`, and the
    // word cut drops it, so `cluster re…` would prove the cut went mid-word.
    assert!(
        text.contains("deploy the staging cluster…"),
        "the cut backs up to a word boundary:\n{text}"
    );
    assert!(
        !text.contains("cluster re…"),
        "the cut must not land mid-word (`… cluster re…`):\n{text}"
    );
    assert!(text.contains('…'), "the cut is marked:\n{text}");
}

/// #759: one `takeover config` must leave a tree that RUNS, not just a tree that was copied.
///
/// The fixture is one instance of each repair the operator was doing by hand: an agent carrying the
/// source runtime's delegation block, an agent whose `tools:` name an MCP server Jack was never
/// configured with, two skill-shaped `libraries/` (one of whose names is already taken), and a hook
/// event Jack does not fire. Every claim is checked against the FILES ON DISK and the REPORT the
/// operator reads — this is the only test that observes the copy and the adoption pass TOGETHER,
/// which is exactly where their interaction can go wrong.
fn adopt_fixture(src: &Path, repo: &Path) {
    // (a)+(b): the user layer's agent. The `tools:` line names one configured server and two tools
    // of a server this project never configures, so the audit must drop exactly the latter.
    let agents = src.join("agents");
    fs::create_dir_all(&agents).expect("agents");
    fs::write(
        agents.join("legacy-agent.md"),
        "\
---
name: legacy-agent
description: a taken-over agent
tools: Read, Edit, mcp__keep__query, mcp__absent__read, mcp__absent__write
---

<!-- RUNTIME-MODE: do not remove; read before acting -->
## Runtime mode — decide before acting
There are **three** runtimes. Only one has no direct access and must delegate to a live session
(ListAgents + SendMessage). Decide from your config path.

## Procedure
Do the work yourself.
",
    )
    .expect("agent");

    // The server the agent MAY name: configured in the project's `.mcp.json`, which is what the
    // audit reads. Without it the audit would be indistinguishable from "drop every mcp tool".
    fs::write(
        repo.join(".mcp.json"),
        serde_json::json!({ "mcpServers": { "keep": { "command": "true" } } }).to_string(),
    )
    .expect("mcp");

    // (c): the project layer holds a skill AND two libraries — one fresh, one whose name the
    // imported skill already took.
    let proj = repo.join(".claude");
    let skill = proj.join("skills").join("clash-lib");
    fs::create_dir_all(&skill).expect("layer skill");
    fs::write(
        skill.join("SKILL.md"),
        "# clash-lib\n\nimported skill body\n",
    )
    .expect("skill");
    for name in ["fresh-lib", "clash-lib"] {
        let lib = proj.join("libraries").join(name);
        fs::create_dir_all(lib.join("references")).expect("library");
        fs::write(lib.join("SKILL.md"), format!("# {name}\n\nlibrary body\n")).expect("lib md");
        fs::write(lib.join("references").join("notes.md"), "reference body\n").expect("ref");
    }

    // (d): one event Jack fires and one it does not — the unmapped one must be NAMED.
    fs::write(
        proj.join("settings.json"),
        serde_json::json!({
            "hooks": {
                "SessionStart": [{ "hooks": [{ "type": "command", "command": "bash hook.sh" }] }],
                "PreCompact": [{ "hooks": [{ "type": "command", "command": "bash compact.sh" }] }]
            }
        })
        .to_string(),
    )
    .expect("settings");

    // Repair 5's input: the shared project facts the operator writes once.
    fs::create_dir_all(repo.join(".jack")).expect("jack dir");
    fs::write(
        repo.join(".jack").join("project-facts.md"),
        "auth: sessions live in pgsql\n",
    )
    .expect("facts");
}

#[test]
fn config_adopts_an_imported_tree_end_to_end() {
    let scratch = Scratch::new("adopt");
    let src = scratch.path.join("src");
    let repo = scratch.path.join("repo");
    let home = scratch.path.join("home");
    fs::create_dir_all(&src).expect("src");
    fs::create_dir_all(&repo).expect("repo");
    adopt_fixture(&src, &repo);
    let root = src.to_str().unwrap();
    let before_src = fingerprint(&src);

    // A dry run reports the plan and writes NOTHING — not in the config home, not in the project
    // layer. The facts file the operator already wrote stays byte-identical too.
    let before_project = walk_files(&repo.join(".jack"));
    let dry = jack(&home, Some(&repo), &["config", "--root", root, "--dry-run"]);
    assert!(dry.status.success(), "dry run exits 0: {}", stderr_of(&dry));
    let dry_text = stdout_of(&dry);
    assert!(
        dry_text.contains("DRY RUN"),
        "a dry run says so:\n{dry_text}"
    );
    assert!(
        !home.exists(),
        "--dry-run created the config home: {}",
        home.display()
    );
    assert_eq!(
        before_project,
        walk_files(&repo.join(".jack")),
        "--dry-run wrote the project layer"
    );

    // The real run: every repair lands.
    let first = jack(&home, Some(&repo), &["config", "--root", root]);
    assert!(
        first.status.success(),
        "config exits 0: {}{}",
        stdout_of(&first),
        stderr_of(&first)
    );
    let text = stdout_of(&first);

    // (a) the delegation block is replaced, and the document's own prose survives it.
    let agent =
        fs::read_to_string(home.join("agents").join("legacy-agent.md")).expect("adopted agent");
    assert!(
        agent.contains("you run in Jack"),
        "the runtime block is Jack's:\n{agent}"
    );
    assert!(
        !agent.contains("ListAgents + SendMessage"),
        "the delegation phrasing is gone:\n{agent}"
    );
    assert!(
        agent.contains("Do the work yourself."),
        "the agent's own prose survives:\n{agent}"
    );

    // (b) the unconfigured server's tools are gone, the configured one's are kept, and the report
    // says which server and how many — a silent drop would be the same bug one layer down.
    assert!(
        agent.contains("mcp__keep__query"),
        "a configured server's tool is kept:\n{agent}"
    );
    assert!(
        !agent.contains("mcp__absent__"),
        "an unconfigured server's tools are dropped:\n{agent}"
    );
    assert!(
        text.contains("unconfigured server absent"),
        "the drop is reported:\n{text}"
    );
    assert!(text.contains("2 tool(s)"), "the drop is counted:\n{text}");

    // (5) the shared facts block is injected, and it is the operator's own text.
    assert!(
        agent.contains("PROJECT-FACTS"),
        "the facts block is marked:\n{agent}"
    );
    assert!(
        agent.contains("auth: sessions live in pgsql"),
        "the facts are the operator's:\n{agent}"
    );

    // (c) the library becomes a project plugin skill, with its references, and the clash is a ROW.
    let fresh = repo
        .join(".jack")
        .join("plugin")
        .join("skills")
        .join("fresh-lib");
    assert_eq!(
        fs::read_to_string(fresh.join("SKILL.md")).unwrap(),
        "# fresh-lib\n\nlibrary body\n"
    );
    assert!(
        fresh.join("references").join("notes.md").is_file(),
        "the library's whole tree travels"
    );
    assert!(
        text.contains("fresh-lib"),
        "the import is reported:\n{text}"
    );
    assert!(
        text.contains("name already taken"),
        "the clash is a named skip, not a silent overwrite:\n{text}"
    );
    // #882: the layer skill is no longer COPIED out of `.claude/skills` (it is read live), and a
    // live-served name still counts as taken, so the library of that name is the same clash — read
    // from the source, which is now where that skill lives.
    let kept = fs::read_to_string(
        repo.join(".claude")
            .join("skills")
            .join("clash-lib")
            .join("SKILL.md"),
    )
    .unwrap();
    assert!(
        kept.contains("imported skill body"),
        "the existing skill keeps its name and its bytes:\n{kept}"
    );
    assert!(
        !repo
            .join(".jack")
            .join("plugin")
            .join("skills")
            .join("clash-lib")
            .exists(),
        "the clashing library must not land and shadow the live skill"
    );

    // (d) the unmapped event is NAMED, never silently dropped.
    assert!(
        text.contains("NO Jack equivalent"),
        "the unmapped hook is reported:\n{text}"
    );
    assert!(
        text.contains("PreCompact"),
        "the unmapped event is named:\n{text}"
    );

    // §4: the source is byte-identical — the adoption edits ONLY Jack's copies.
    assert_eq!(
        before_src,
        fingerprint(&src),
        "the adoption wrote to the source tree"
    );

    // Idempotent: a second run changes no byte in either destination (§6).
    let after_first: Vec<(PathBuf, Vec<u8>)> = walk_files(&home)
        .into_iter()
        .chain(walk_files(&repo.join(".jack")))
        .collect();
    let second = jack(&home, Some(&repo), &["config", "--root", root]);
    assert!(
        second.status.success(),
        "a second run is not an error (§6): {}{}",
        stdout_of(&second),
        stderr_of(&second)
    );
    let after_second: Vec<(PathBuf, Vec<u8>)> = walk_files(&home)
        .into_iter()
        .chain(walk_files(&repo.join(".jack")))
        .collect();
    assert_eq!(
        after_first, after_second,
        "a second import must change nothing (§6)"
    );
}
