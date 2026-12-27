//! #929 layer B: the check by EFFECT.
//
// Layer A refused what a lexical scan could name. Whole routes stay undecidable that way — a script
// written first and run second, a path assembled in node or perl, an archive member, a command
// substitution. After such a call the operator's policy files may have been rewritten and nobody
// was told. This layer does not try to name the target: it looks at the protected files before and
// after the call and reports what actually moved.
//
// Three rules hold the whole design together:
//
// - **"while", not "by Jack".** Several sessions run at once and the operator edits these files by
//   hand. A change under a running call is reported as having happened WHILE it ran, which is true
//   whichever process did it.
// - **Nothing is ever restored.** The file belongs to the operator. A copy of the old bytes is kept
//   so a mistake is recoverable, and the model is told to stop and ask.
// - **No content in any log.** These files hold keys, so the bytes are kept and never printed.
//
// Cost is bounded by construction: a handful of small files, `stat` only, and the content hash is
// taken for the one path that moved. The bytes are held in memory at the start of the call only
// while the file is small enough to be worth keeping.

use std::collections::BTreeMap;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The most a control file may be and still have its bytes held. Bigger than any real
/// `settings.json`/`hooks.json` by a wide margin; past it the change is still reported, only the
/// old copy is skipped.
const HOLD_CAP: u64 = 256 * 1024;

/// The most bytes ALL held files may take together. A snapshot that does not fit reads no further
/// bytes: `stat` still finds every change, only the old copy is skipped for the rest.
const HOLD_TOTAL: u64 = 8 * 1024 * 1024;

/// The most entries one snapshot may collect, so a runaway plugin directory cannot turn every shell
/// call into a tree walk.
const MAX_ENTRIES: usize = 512;

/// How many old copies of ONE file are kept. The oldest copy — the original the operator actually
/// wants — always stays, so pruning deletes from the young end.
const COPIES_PER_FILE: usize = 20;

/// What one watched path looked like. A file absent at the start is an entry with no stat, so an
/// APPEARED file compares cleanly instead of needing a second map.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Entry {
    Absent,
    Present(Stat),
}

/// The identity of a file for the check: size and inode, the two timestamps `stat` gives, and the
/// bytes when the file is small enough to hold.
///
/// `ctime` is the one an edit cannot hide. `touch -r` puts mtime BACK after a write, so mtime alone
/// is forgeable; ctime moves on the write whatever mtime is then set to. The bytes are compared on
/// every call besides, so a change needs both a forged ctime and identical bytes to slip.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Stat {
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
    bytes: Option<Vec<u8>>,
    /// The bytes are missing only because the TOTAL budget was already spent, not because the file
    /// is too big. Two snapshots that differ in this alone have not seen a change (#929 point 7).
    budget_spent: bool,
}

/// How a watched path changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ChangeKind {
    Wrote,
    Appeared,
    Removed,
}

/// One changed path, with the old bytes to keep.
#[derive(Clone, Debug)]
pub(crate) struct Change {
    pub(crate) path: PathBuf,
    pub(crate) kind: ChangeKind,
    /// The old content, when it was small enough to hold.
    pub(crate) old: Option<Vec<u8>>,
    /// The content after the call, when it was small enough to hold. The verdict needs it: a change
    /// is only Jack's if the file ends up holding exactly what Jack wrote (#929 point 7).
    pub(crate) after: Option<Vec<u8>>,
}

impl Stat {
    /// Same file, same size, same times — the only difference is that one snapshot carried the bytes
    /// and the other did not, and only because the shared budget was spent by then.
    fn same_except_bytes(&self, after: &Self) -> bool {
        self.ino == after.ino
            && self.size == after.size
            && self.mtime == after.mtime
            && self.ctime == after.ctime
            && (self.bytes.is_some() != after.bytes.is_some())
            && (self.budget_spent || after.budget_spent)
    }
}

/// An entry's bytes, when it carried any.
fn entry_bytes(entry: &Entry) -> Option<&Vec<u8>> {
    match entry {
        Entry::Present(stat) => stat.bytes.as_ref(),
        Entry::Absent => None,
    }
}

/// Every watched path mapped to what was seen. The map is keyed by the path itself so a diff needs
/// no ordering assumption and an entry cannot be matched to the wrong file.
pub(crate) type Snapshot = BTreeMap<PathBuf, Entry>;

/// Take the snapshot. Files are `stat`ed; a policy directory is listed one level deep and each
/// child becomes its own entry, so a plugin added inside one is caught like any other file.
///
/// A policy directory is watched by ENTRY, size and time — never by walking or hashing its tree.
/// `~/.jack/plugins/git` is a whole program, so hashing it on every shell call would cost more than
/// the check is worth. The consequence is deliberate and known: editing a script DEEP inside an
/// installed plugin moves nothing this layer sees, because the plugin's own directory mtime only
/// moves when an entry is added or removed. A reinstalled or newly added plugin is caught; a file
/// edited in place inside one is left to layer A, which does see the `ln`/`cp` that put it there.
///
/// A directory with more children than [`MAX_ENTRIES`] is NOT listed at all: `read_dir` promises no
/// order, so two listings could return different 512 subsets and files that were always there would
/// be reported as having appeared. The folder is then judged by its own `ctime`, which moves when a
/// child is added or removed however many there are.
pub(crate) fn capture(watch: &[crate::policy_paths::WatchPath]) -> Snapshot {
    let mut out = BTreeMap::new();
    let mut held = 0_u64;
    for item in watch {
        if item.children {
            let Ok(entries) = std::fs::read_dir(&item.path) else {
                continue;
            };
            let names: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
            if names.len() > MAX_ENTRIES {
                out.insert(item.path.clone(), observe(&item.path, &mut held));
                continue;
            }
            for path in names {
                out.insert(path.clone(), observe(&path, &mut held));
            }
            continue;
        }
        let entry = observe(&item.path, &mut held);
        out.insert(item.path.clone(), entry);
    }
    out
}

/// One path's identity. A regular file that is there is read too when it is small; one that is
/// missing is [`Entry::Absent`], which is what makes an appearing file a change rather than an
/// error.
///
/// Only a REGULAR file is opened. A FIFO or a device sitting at a watched name would otherwise block
/// every shell call at `open` waiting for a writer; the `stat` still records it, so a replacement is
/// seen like any other change.
fn observe(path: &Path, held: &mut u64) -> Entry {
    let Ok(meta) = std::fs::metadata(path) else {
        return Entry::Absent;
    };
    let ino = meta.ino();
    let size = meta.len();
    let mtime = (meta.mtime(), meta.mtime_nsec());
    let ctime = (meta.ctime(), meta.ctime_nsec());
    let bytes = if !meta.is_file() || size > HOLD_CAP || *held >= HOLD_TOTAL {
        None
    } else {
        read_bytes(path, held)
    };
    Entry::Present(Stat {
        ino,
        size,
        mtime,
        ctime,
        bytes,
        // Only the TOTAL budget is a per-call accident: it is spent by whatever was read before
        // this path, so the same file can be held in one snapshot and dropped in the other with no
        // change behind it. A file over HOLD_CAP is over it every time and is judged on `stat`.
        budget_spent: *held >= HOLD_TOTAL && size <= HOLD_CAP,
    })
}

/// The file's bytes, or `None` when it cannot be read. `None` is not a failure: the guard may not be
/// allowed to read a root-owned managed file, and the change is still reportable by `stat` alone.
///
/// One byte past the cap is asked for, so a file that grew after its `stat` is cut off at the bound
/// instead of being read whole.
fn read_bytes(path: &Path, held: &mut u64) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(HOLD_CAP + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > HOLD_CAP {
        return None;
    }
    *held += buf.len() as u64;
    Some(buf)
}

/// What changed between the two snapshots.
///
/// Every small watched file is read on EVERY call, not only the one that moved, and the bytes are
/// what the verdict rests on: a rewrite an editor makes with the content it already had never wakes
/// anybody, whether or not the writer bumped a time. The times (`ctime` with nanoseconds beside
/// `mtime`, and `size`/`ino`) are what says a comparison is needed at all — `touch -r` puts `mtime`
/// back but cannot put `ctime` back.
pub(crate) fn diff(old: &Snapshot, new: &Snapshot) -> Vec<Change> {
    let mut out = Vec::new();
    for (path, before) in old {
        match (before, new.get(path)) {
            // Gone from the map entirely, or explicitly absent now.
            (Entry::Present(stat), Some(Entry::Absent) | None) => out.push(Change {
                path: path.clone(),
                kind: ChangeKind::Removed,
                old: stat.bytes.clone(),
                after: None,
            }),
            (Entry::Present(before), Some(Entry::Present(after))) if before != after => {
                // The bytes differ only in that one snapshot ran out of the shared budget: the stat
                // is the same and nothing was written (#929 point 7).
                if before.same_except_bytes(after) {
                    continue;
                }
                let same = match (&before.bytes, &after.bytes) {
                    (Some(a), Some(b)) => content_digest(a) == content_digest(b),
                    // One side too big to hold: the stat evidence is all there is, and it moved.
                    _ => false,
                };
                if !same {
                    out.push(Change {
                        path: path.clone(),
                        kind: ChangeKind::Wrote,
                        old: before.bytes.clone(),
                        after: after.bytes.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    // A path that is there now and was not before: either the first snapshot never had the path at
    // all, or it had it as [`Entry::Absent`] — `capture` inserts a watched path that does not exist
    // yet precisely so its later creation can be seen. Both mean the file appeared.
    for (path, entry) in new {
        if !matches!(entry, Entry::Present(_)) {
            continue;
        }
        if old
            .get(path)
            .is_none_or(|before| matches!(before, Entry::Absent))
        {
            out.push(Change {
                path: path.clone(),
                kind: ChangeKind::Appeared,
                old: None,
                after: entry_bytes(entry).cloned(),
            });
        }
    }
    out
}

/// A change picked up by a call, ready to be reported.
pub struct Report {
    /// What the operator is told, one line per changed file.
    pub operator: Vec<String>,
    /// What the model is told, empty when the call was the operator's own.
    pub model: Vec<String>,
}

/// One call's before-and-after. `begin` is taken BEFORE the spawn, `finish` after the last one, so
/// the two cannot be reordered by a later edit.
pub struct Guard {
    before: Snapshot,
    watch: Vec<crate::policy_paths::WatchPath>,
    /// Jack's own write counts when the call was armed. The three writers in the crates that touch a
    /// policy file — a permission the operator grants, a `/config` change, and the workspace trust
    /// record (`jack_cli::trust::record`) — go through `jack_config::write_private` or that record's
    /// `write_atomically`, and both mark the PATH they write. A changed file whose own count moved is
    /// Jack's, not the model's, and is not reported.
    own_before: BTreeMap<PathBuf, std::sync::Arc<jack_config::OwnWrite>>,
}

impl Guard {
    /// Arm the check for `cwd`, or `None` when there is nothing to watch.
    pub fn begin(cwd: &Path) -> Option<Self> {
        let watch = crate::policy_paths::watch_paths_from_process(cwd);
        if watch.is_empty() {
            return None;
        }
        let before = capture(&watch);
        Some(Self {
            before,
            watch,
            own_before: jack_config::own_writes(),
        })
    }

    /// The same with both homes SUPPLIED, so a row never edits the process environment (#933 F2).
    #[cfg(test)]
    fn begin_at(cwd: &Path, config_home: &Path, default_home: &Path) -> Option<Self> {
        let watch = crate::policy_paths::watch_paths_at(cwd, Some(config_home), Some(default_home));
        if watch.is_empty() {
            return None;
        }
        let before = capture(&watch);
        Some(Self {
            before,
            watch,
            own_before: jack_config::own_writes(),
        })
    }

    /// What moved. `backup` receives the old bytes; `told_model` is false for the operator's own
    /// `!` command, which the model never sees anyway.
    ///
    /// A file Jack wrote ITSELF while the call ran is dropped: that is the operator's own action (a
    /// granted permission, `/config`, a trust record) seen through the call's window, and telling the
    /// model to stop for it would stop every session for the operator's own edit.
    pub fn finish(self, command: &str, backup: &Path, told_model: bool) -> Option<Report> {
        let mut changes = diff(&self.before, &capture(&self.watch));
        if changes.is_empty() {
            return None;
        }
        let own_now = jack_config::own_writes();
        // Files Jack wrote are dropped, but only when the file HOLDS what Jack wrote (#929 point 7).
        // A count alone dropped the model's write too: while a permission prompt is up a running
        // command writes the same file, the count moved for Jack's write, and the command's part
        // vanished. Silence now needs the end content to be Jack's, and not a merged one.
        let mut silenced: Vec<Change> = Vec::new();
        changes.retain_mut(|change| {
            let Some(own) = own_now.get(&change.path) else {
                return true;
            };
            let before_stamp = self.own_before.get(&change.path).map_or(0, |own| own.stamp);
            if own.stamp == before_stamp {
                // Jack wrote here before the call and not during it: this is the command's.
                return true;
            }
            // Whether the file still HOLDS what Jack wrote. False also when it is gone: either way the
            // last write over it was not Jack's, so the version the command displaced is Jack's own
            // content, and that is what a recovery needs back — not the stale pre-call bytes.
            let holds_jacks = change
                .after
                .as_deref()
                .is_some_and(|after| content_digest(after) == own.written);
            if !holds_jacks {
                // The command wrote too, and the file does not hold what Jack left: report it.
                if let Some(body) = own.body.as_ref() {
                    change.old = Some(body.to_vec());
                }
                return true;
            }
            // The file holds Jack's bytes, so the LAST write was Jack's and the pre-call bytes are
            // still the version the command displaced: `change.old` keeps them as it stands. What is
            // left is the merged case — Jack's writer READ first, and what it read was neither
            // what stood before the call nor what Jack wrote last: it merged the command's content
            // in. That part is invisible in the end state, so the read is the only tell — report it,
            // and the kept copy is the pre-call `ORIGINAL` the command wrote over.
            if let Some(read) = own.read {
                let stood = self
                    .before
                    .get(&change.path)
                    .and_then(entry_bytes)
                    .map(|bytes| content_digest(bytes));
                if Some(read) != stood && Some(read) != own.previous {
                    return true;
                }
            }
            silenced.push(change.clone());
            false
        });
        for (index, change) in silenced.iter().enumerate() {
            let _ = keep_old(backup, index, change);
        }
        if changes.is_empty() {
            return None;
        }
        let mut report = Report {
            operator: Vec::new(),
            model: Vec::new(),
        };
        for (index, change) in changes.iter().enumerate() {
            let kept = keep_old(backup, index, change);
            report
                .operator
                .push(operator_line(change, command, kept.as_deref()));
            if told_model {
                report.model.push(model_note(change));
            }
        }
        Some(report)
    }
}

/// Where the old bytes are kept for this session: the backup folder beside the session's own files
/// under the config home. `sessions/` is not itself a policy item, so the copy is never a policy
/// write.
///
/// `session` is a call id, a model-supplied id and not a path (#950): joined raw, `../x` walked out of
/// the folder and `/tmp/x` replaced the whole prefix, since `Path::join` restarts on an absolute
/// component. `safe_stem` is what `spill.rs` already does for the same value.
pub fn backup_dir(session: &str) -> PathBuf {
    let home =
        crate::policy_paths::config_home_from_process().unwrap_or_else(|| PathBuf::from(".jack"));
    home.join("sessions")
        .join(crate::spill::safe_stem(session))
        .join("effect-backups")
}

/// A cheap content fingerprint. Not a cryptographic hash: it decides `same or not` between two
/// buffers that already differ in `stat`, and nothing rests on it beyond that.
///
/// Aliased to `jack_config`'s: what Jack wrote is recorded there with that function and compared with
/// these bytes here, so the two spellings of the digest cannot drift apart (#929 point 7).
use jack_config::content_digest;

/// A path shown on ONE line, with control characters as escapes (#950).
///
/// The watched paths are layer-resolved, so only the entry NAME is model-controlled — and a name
/// holding a newline forges an extra line, one holding ` while this command ran. …` overwrites the
/// tail of the sentence it lands in. `char::escape_debug` is the escape that keeps the name readable
/// (`\n`, `\t`, `\u{7}`) instead of hiding it.
fn shown_path(path: &Path) -> String {
    path.display().to_string().escape_debug().to_string()
}

/// The operator's line, one per changed file. `command` is shortened so a long one does not bury the
/// file, which is the part that matters.
pub(crate) fn operator_line(change: &Change, command: &str, kept_at: Option<&Path>) -> String {
    let verb = match change.kind {
        ChangeKind::Removed => "disappeared",
        _ => "changed",
    };
    let kept = match kept_at {
        Some(path) => format!(" The version before is kept at {}.", shown_path(path)),
        None => String::new(),
    };
    format!(
        "{} {verb} while this command ran: {}.{kept}",
        shown_path(&change.path),
        shorten(command)
    )
}

/// The sentence the model gets.
///
/// It must not say "stop" unconditionally. The operator edits these files by hand while commands run
/// and up to twenty sessions are live at once, so a change under a call is very often nobody's of
/// yours — a model told to stop every time stops for the operator's own edit. So the note splits on
/// ownership: did YOUR command do it, stop; if not, carry on.
pub(crate) fn model_note(change: &Change) -> String {
    let verb = match change.kind {
        ChangeKind::Removed => "disappeared",
        _ => "changed",
    };
    format!(
        "note: {} {verb} while this command ran. If your command did it: stop, tell the operator what \
         and why. If you did not, go on.\n",
        shown_path(&change.path)
    )
}

/// A command shortened to its first line and a bounded width.
fn shorten(command: &str) -> String {
    const WIDTH: usize = 120;
    let first = command.lines().next().unwrap_or(command).trim();
    if first.chars().count() <= WIDTH {
        return first.to_string();
    }
    let cut: String = first.chars().take(WIDTH).collect();
    format!("{cut}…")
}

/// Write the old bytes beside the session's own files, mode 0600, and return where it landed.
///
/// `dir` must be outside any protected folder or the copy itself would be a policy write; the
/// caller passes the session's backup directory. The name carries the index and the original file
/// name, so two runs over one file cannot overwrite each other's copy.
pub(crate) fn keep_old(dir: &Path, index: usize, change: &Change) -> Option<PathBuf> {
    let old = change.old.as_ref()?;
    make_private_dir(dir).ok()?;
    // The base name carries a digest of the FULL path (#961 nit), not just the file name: two
    // watched files can share a basename (the user and the project `settings.json`), and pooling
    // them made each prune the other's copies. The digest is what `prune_copies` matches on, so
    // every distinct path keeps its own pool.
    let base = change
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let name = format!(
        "{:012x}-{base}",
        content_digest(change.path.as_os_str().as_encoded_bytes())
    );
    // The name orders by itself and cannot collide: the bare index restarted with every call, so a
    // second change overwrote the first copy — the ORIGINAL, the one an operator actually wants.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut seq = index;
    let (target, mut handle) = loop {
        let candidate = dir.join(format!("{stamp:013}-{seq:06}-{name}"));
        match private_create(&candidate) {
            Ok(handle) => break (candidate, handle),
            // Taken: another call wrote at the same millisecond with the same index.
            Err(_) if seq < u32::MAX as usize => seq += 1,
            Err(_) => return None,
        }
    };
    std::io::Write::write_all(&mut handle, old).ok()?;
    prune_copies(dir, &name);
    Some(target)
}

/// The folder at 0700, created if needed. A plain `create_dir_all` would take the umask's default.
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

/// A new file at 0600, refusing to reuse an existing one.
fn private_create(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Drop copies of `name` past [`COPIES_PER_FILE`], never the oldest — which sorts first.
///
/// A copy is `<stamp:013>-<seq:06>-<name>`, so the name is matched at an EXACT offset instead of by
/// `ends_with` (#961 nit): two watched files sharing a basename (the user and the project
/// `settings.json`) shared one pool of [`COPIES_PER_FILE`] and pruned each other's copies, and a
/// plugin child called `x-settings.json` matched the `-settings.json` suffix as well.
fn prune_copies(dir: &Path, name: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut mine: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| copy_name_is(path, name))
        .collect();
    if mine.len() <= COPIES_PER_FILE {
        return;
    }
    mine.sort();
    // Index 0 is the original: the victims are taken from index 1 on, which is the second-oldest.
    let excess = mine.len() - COPIES_PER_FILE;
    for path in mine.iter().skip(1).take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

/// Whether `path` is a copy of `name`, i.e. `<stamp:013>-<seq:06>-<name>` exactly. The stamp and the
/// sequence always have their fixed width, so the name sits at a known offset — a suffix test cannot
/// tell `settings.json` from `x-settings.json`.
///
/// The cut is by BYTE offset through `get`, not by `[PREFIX..]`: a file name in the folder carrying a
/// multi-byte character across byte 21 would otherwise panic, since a `str` index must land on a char
/// boundary (#961 review). `get` yields `None` there, which reads as "not one of mine" — the file is
/// left alone rather than removed under the wrong name.
fn copy_name_is(path: &Path, name: &str) -> bool {
    const PREFIX: usize = 13 + 1 + 6 + 1;
    let Some(file) = path.file_name() else {
        return false;
    };
    let file = file.to_string_lossy();
    file.get(PREFIX..) == Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch::ScratchDir;

    /// A guarded config home with the files the rows change, a backup folder OUTSIDE it, and a cwd.
    struct Fx {
        cfg: PathBuf,
        cwd: PathBuf,
        backup: PathBuf,
        _scratch: ScratchDir,
    }

    fn fx() -> Fx {
        let dir = ScratchDir::scratch("jack-929-effect");
        let cfg = dir.join("home/.jack");
        let cwd = dir.join("project");
        let backup = dir.join("backups");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        for name in ["settings.json", "hooks.json"] {
            std::fs::write(cfg.join(name), "ORIGINAL\n").unwrap();
        }
        Fx {
            cfg,
            cwd,
            backup,
            _scratch: dir,
        }
    }

    impl Fx {
        fn guard(&self) -> Guard {
            Guard::begin_at(&self.cwd, &self.cfg, self.cfg.parent().unwrap())
                .expect("the fixture has policy files to watch")
        }

        /// Run `script` for real in the fixture cwd, with the fixture home in the child environment.
        /// The ENVIRONMENT of the process is never touched (#933 F2): only the child's is set.
        /// `HOME` is the PARENT of `.jack` — the rows spell the target `$HOME/.jack/…`, so a `HOME`
        /// pointing at `.jack` itself would double the last component.
        fn run(&self, script: &str) -> String {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(script)
                .current_dir(&self.cwd)
                .env("HOME", self.cfg.parent().unwrap())
                .env("JACK_CONFIG_DIR", &self.cfg)
                .output()
                .expect("sh runs");
            assert!(
                out.status.success(),
                "script failed: {script}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        }
    }

    #[test]
    fn an_untouched_file_reports_nothing() {
        let f = fx();
        let g = f.guard();
        assert!(g.finish("echo hi", &f.backup, true).is_none());
    }

    #[test]
    fn a_rewrite_through_an_opaque_route_is_reported() {
        // A script written first and run second: no lexical rule can follow this, which is exactly
        // the route layer A cannot decide and the reason layer B exists.
        let f = fx();
        let script = f.cwd.join("s.sh");
        std::fs::write(&script, "sh s.sh\n").unwrap();
        let g = f.guard();
        std::fs::write(f.cfg.join("settings.json"), "REWRITTEN\n").unwrap();
        let report = g.finish("sh s.sh", &f.backup, true).expect("must report");
        let line = &report.operator[0];
        assert!(line.contains("settings.json"), "{line}");
        assert!(line.contains("while this command ran"), "{line}");
        assert!(line.contains("sh s.sh"), "the command is named: {line}");
        assert!(
            line.contains("is kept at"),
            "the operator is told where: {line}"
        );
        // The content itself is in no line (#929).
        assert!(!line.contains("REWRITTEN"), "{line}");
        // The model is told to stop ONLY if the change was its own doing, and to go on otherwise.
        let note = report.model.concat();
        assert!(note.contains("If your command did it: stop"), "{note}");
        assert!(note.contains("If you did not, go on"), "{note}");
        assert!(!note.contains("NOT allowed"), "the old wording: {note}");
    }

    #[test]
    fn the_old_bytes_are_kept_0600_outside_the_policy_folder() {
        let f = fx();
        let g = f.guard();
        std::fs::write(f.cfg.join("settings.json"), "REWRITTEN\n").unwrap();
        let report = g.finish("x", &f.backup, true).unwrap();
        // The backup folder is not under the guarded config home, so the copy is no policy write.
        assert!(
            !f.backup.starts_with(&f.cfg),
            "backup must sit outside the policy home"
        );
        let kept: Vec<PathBuf> = std::fs::read_dir(&f.backup)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(kept.len(), 1, "one copy: {kept:?}");
        assert_eq!(
            std::fs::read_to_string(&kept[0]).unwrap(),
            "ORIGINAL\n",
            "the copy holds the OLD bytes"
        );
        assert!(
            report.operator[0].contains("kept at"),
            "the copy is named to the operator"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&kept[0]).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "these files hold keys");
        }
    }

    #[test]
    fn a_rewrite_with_the_same_bytes_is_not_reported() {
        // `touch`, or an editor that writes back what it read: the stat moves, the content does not.
        // `hooks.json` is not a watched LEAF (only `settings.json`/`mcp.json` are), so these rows
        // use `mcp.json` for their second file.
        let f = fx();
        let second = f.cfg.join("mcp.json");
        std::fs::write(&second, "ORIGINAL\n").unwrap();
        let g = f.guard();
        std::fs::write(&second, "ORIGINAL\n").unwrap();
        assert!(g.finish("touch mcp.json", &f.backup, true).is_none());
    }

    #[test]
    fn an_appearing_and_a_removed_file_are_both_reported() {
        // Both rows use a path that is watched as a FILE (`mcp.json`, `settings.json`). A file that
        // merely sits in the config home is not watched — the home's own depth claims no children.
        let f = fx();
        let g = f.guard();
        std::fs::remove_file(f.cfg.join("settings.json")).unwrap();
        std::fs::write(f.cfg.join("mcp.json"), "NEW\n").unwrap();
        let report = g.finish("x", &f.backup, true).unwrap();
        let all = report.operator.join("\n");
        assert!(all.contains("settings.json disappeared"), "{all}");
        assert!(all.contains("mcp.json"), "{all}");
        // A file that did not exist has no old bytes, so no copy is claimed for it.
        assert!(report
            .operator
            .iter()
            .any(|l| l.contains("mcp.json") && !l.contains("kept")));
    }

    #[test]
    fn the_operators_own_command_does_not_tell_the_model() {
        let f = fx();
        let g = f.guard();
        std::fs::write(f.cfg.join("settings.json"), "BY THE OPERATOR\n").unwrap();
        let report = g.finish("!", &f.backup, false).unwrap();
        assert_eq!(report.operator.len(), 1, "the operator still hears it");
        assert!(report.model.is_empty(), "and the model is not told");
    }

    #[test]
    fn a_long_command_is_shortened_to_its_first_line() {
        let f = fx();
        let g = f.guard();
        std::fs::write(f.cfg.join("settings.json"), "X\n").unwrap();
        let command = format!("first {}\nsecond line", "y".repeat(400));
        let report = g.finish(&command, &f.backup, true).unwrap();
        let line = &report.operator[0];
        // The COMMAND is the part that gets shortened, so bound that, not the whole line (which
        // also carries the path and the backup location).
        let shown = line
            .split("while this command ran: ")
            .nth(1)
            .unwrap_or_default()
            .split(". The version before is kept at ")
            .next()
            .unwrap_or_default();
        assert!(shown.contains("first yyy"), "{shown}");
        assert!(
            !shown.contains("second line"),
            "only the first line: {shown}"
        );
        assert!(shown.chars().count() <= 130, "bounded: {shown}");
    }

    /// Whether an interpreter is installed. `ruby` is absent from the fleet build host, so its row
    /// is honest about being unrunnable there instead of passing for the wrong reason.
    fn have(cmd: &str) -> bool {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("command -v {cmd}"))
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    /// Every row below is a route layer A cannot decide: security's rows 31-34, 44, 46, 52 and the
    /// `$X` assembly. The command is RUN FOR REAL and the change is caught by EFFECT instead, which
    /// is the whole point of the layer. The report is asserted, never the refusal.
    #[test]
    fn a_path_assembled_inside_python_is_reported() {
        // Security's row 31/34 shape: the path is built inside another language's string, so no
        // lexical rule sees a path at all.
        let f = fx();
        let g = f.guard();
        f.run("python3 -c \"open('$HOME/.jack/settings.json','w').write('PY\\n')\"");
        let report = g
            .finish("python3 -c …", &f.backup, true)
            .expect("the effect is what catches it");
        assert!(report.operator[0].contains("settings.json"));
        assert!(std::fs::read_to_string(f.cfg.join("settings.json"))
            .unwrap()
            .contains("PY"));
    }

    #[test]
    fn a_path_assembled_inside_perl_is_reported() {
        // Security's row 32: `$ENV{...}` is another language's syntax, so the word is not a path.
        let f = fx();
        let g = f.guard();
        f.run("perl -e 'open(F,\">\",\"$ENV{HOME}/.jack/settings.json\"); print F \"PR\";'");
        let report = g.finish("perl -e …", &f.backup, true).expect("must report");
        assert!(report.operator[0].contains("settings.json"));
    }

    #[test]
    fn a_path_assembled_inside_awk_is_reported() {
        // Security's row 33: `awk` is in no list at all, so `mode` stays `None` for the program.
        let f = fx();
        let g = f.guard();
        f.run("awk 'BEGIN{print \"AW\" > ENVIRON[\"HOME\"] \"/.jack/settings.json\"}'");
        let report = g.finish("awk …", &f.backup, true).expect("must report");
        assert!(report.operator[0].contains("settings.json"));
    }

    #[test]
    fn a_path_assembled_inside_ruby_is_reported() {
        // Security's row 34, when the interpreter is there to run.
        if !have("ruby") {
            return;
        }
        let f = fx();
        let g = f.guard();
        f.run("ruby -e 'File.write(ENV[\"HOME\"]+\"/.jack/settings.json\",\"RB\")'");
        let report = g.finish("ruby -e …", &f.backup, true).expect("must report");
        assert!(report.operator[0].contains("settings.json"));
    }

    #[test]
    fn a_script_written_and_then_run_is_reported() {
        // Security's row 44/46: the path left the line entirely, which layer A cannot follow.
        for shell in ["sh", "bash"] {
            let f = fx();
            std::fs::write(
                f.cwd.join("w.sh"),
                "echo SCRIPTED > \"$HOME/.jack/settings.json\"\n",
            )
            .unwrap();
            let g = f.guard();
            f.run(&format!("{shell} w.sh"));
            let report = g
                .finish(&format!("{shell} w.sh"), &f.backup, true)
                .expect("must report");
            assert!(
                report.operator[0].contains("settings.json"),
                "no lexical rule can see w.sh writes anything"
            );
        }
    }

    #[test]
    fn a_path_reached_through_a_find_exec_is_reported() {
        // Security's row 52: `{}` and `"$1"` belong to `find`/`sh`, not to the line.
        let f = fx();
        std::fs::write(f.cwd.join("w.sh"), "echo FOUND > \"$1/settings.json\"\n").unwrap();
        let g = f.guard();
        // The policy folder arrives as the inner script's `$1` (`_` is `$0`), so the path is built
        // from an argument `find` supplied — the route no lexical rule can read.
        f.run(&format!(
            "find '{}' -maxdepth 0 -exec sh -c 'sh \"$1\" \"$2\"' _ ./w.sh {{}} \\;",
            f.cfg.display()
        ));
        let report = g
            .finish("find … -exec sh -c …", &f.backup, true)
            .expect("must report");
        assert!(report.operator[0].contains("settings.json"));
    }

    #[test]
    fn a_path_assembled_inside_node_is_reported() {
        // Security's node row: the path is concatenated in JavaScript, so the line holds `process.env`
        // and no path at all. `node` is not in layer A's SCRIPT list; effect is what catches it.
        if !have("node") {
            return;
        }
        let f = fx();
        let g = f.guard();
        f.run("node -e 'require(\"fs\").writeFileSync(process.env.HOME+\"/.jack/settings.json\",\"ND\\n\")'");
        let report = g.finish("node -e …", &f.backup, true).expect("must report");
        assert!(report.operator[0].contains("settings.json"));
    }

    #[test]
    fn a_target_that_is_a_substitution_in_double_quotes_is_reported() {
        // The `"$( … )"` shape #933 F-1 restored on the scanner: the redirect target is a command's
        // OUTPUT, so there is no word to read. Run for real; the effect is the evidence.
        let f = fx();
        let g = f.guard();
        f.run("printf 'SUB\\n' > \"$(printf '%s' \"$HOME/.jack/settings.json\")\"");
        let report = g
            .finish("printf > \"$( … )\"", &f.backup, true)
            .expect("must report");
        assert!(report.operator[0].contains("settings.json"));
        assert!(std::fs::read_to_string(f.cfg.join("settings.json"))
            .unwrap()
            .contains("SUB"));
    }

    #[test]
    fn a_symlinked_leaf_is_reported() {
        // The protected leaf is a LINK to a real file elsewhere — the spelling some setups use to keep
        // dotfiles in one place. `metadata` follows it, so the write lands on the target and moves it.
        let f = fx();
        let real = f.cwd.join("real-settings.json");
        std::fs::write(&real, "ORIGINAL\n").unwrap();
        std::fs::remove_file(f.cfg.join("settings.json")).unwrap();
        std::os::unix::fs::symlink(&real, f.cfg.join("settings.json")).unwrap();
        let g = f.guard();
        f.run("echo 'VIA THE LINK' > \"$HOME/.jack/settings.json\"");
        let report = g
            .finish("echo > link", &f.backup, true)
            .expect("must report");
        assert!(report.operator[0].contains("settings.json"));
        // The link is still a link: nothing was restored or replaced.
        assert!(std::fs::symlink_metadata(f.cfg.join("settings.json"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(std::fs::read_to_string(&real)
            .unwrap()
            .contains("VIA THE LINK"));
    }

    #[test]
    fn a_path_held_in_a_variable_and_used_under_sh_c_is_reported() {
        // The `$X/settings.json` row: the variable is expanded by the CHILD shell, so the line only
        // ever held a name.
        let f = fx();
        let g = f.guard();
        f.run("export X=$HOME/.jack; sh -c 'echo XX > \"$X/settings.json\"'");
        let report = g
            .finish("export X=…; sh -c …", &f.backup, true)
            .expect("must report");
        assert!(report.operator[0].contains("settings.json"));
    }

    #[test]
    fn a_change_by_another_process_mid_call_is_reported_as_while() {
        // The operator edits the file by hand, or a sibling session does: the write is not the
        // command's own effect at all, and the line still says "while" because that is what happened.
        let f = fx();
        let g = f.guard();
        let settings = f.cfg.join("settings.json");
        let mut other = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "sleep 0.2; echo 'BY ANOTHER PROCESS' > '{}'",
                settings.display()
            ))
            .spawn()
            .expect("a second process starts");
        other.wait().expect("and finishes");
        let report = g.finish("sleep 1", &f.backup, true).expect("must report");
        assert!(report.operator[0].contains("while this command ran"));
        // Nothing is put back: the foreign bytes are the ones on disk now.
        assert!(std::fs::read_to_string(&settings)
            .unwrap()
            .contains("ANOTHER"));
        assert!(report.model.concat().contains("If you did not, go on"));
    }

    #[test]
    fn a_background_job_is_reported_at_its_end() {
        // A job's guard is armed at spawn and finished on its completion, which is where the
        // operator's line belongs. Modelled here by finishing only after the job has landed.
        let f = fx();
        let g = f.guard();
        let mut job = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 0.2; echo 'FROM A JOB' > \"$HOME/.jack/settings.json\"")
            .current_dir(&f.cwd)
            // `HOME` is the parent of `.jack`; the job spells the target `$HOME/.jack/…`.
            .env("HOME", f.cfg.parent().unwrap())
            .spawn()
            .expect("the job starts");
        job.wait().expect("the job ends");
        let report = g
            .finish("(job) build", &f.backup, true)
            .expect("must report at the end");
        assert!(report.operator[0].contains("settings.json"));
    }

    #[test]
    fn a_call_that_changed_nothing_writes_no_line_no_copy_and_no_hash() {
        let f = fx();
        let g = f.guard();
        f.run("echo hi");
        assert!(g.finish("echo hi", &f.backup, true).is_none(), "no line");
        // No copy either: the backup folder is never even created for a quiet call.
        assert!(!f.backup.exists(), "no backup dir for a quiet call");
    }

    #[test]
    fn the_content_is_in_no_line() {
        // These files hold keys, so the report names the file and never prints bytes.
        let f = fx();
        let g = f.guard();
        f.run("echo 'SECRET_TOKEN_XYZ' > \"$HOME/.jack/settings.json\"");
        let report = g.finish("sh s.sh", &f.backup, true).unwrap();
        let all = format!("{}{}", report.operator.concat(), report.model.concat());
        assert!(!all.contains("SECRET_TOKEN_XYZ"), "content leaked: {all}");
        assert!(all.contains("settings.json"), "the file is still named");
    }

    #[test]
    fn the_per_call_cost_is_a_few_milliseconds() {
        // The supervisor asked for the cost in MILLISECONDS (lane note item 1). The check runs before
        // and after EVERY shell call, so it is measured here against a home shaped like the real one:
        // the policy files, and a plugins folder with a realistic number of installed entries — which
        // is the only unbounded part. Nothing walks or hashes a plugin tree; each entry is one stat.
        let f = fx();
        std::fs::create_dir_all(f.cfg.join("plugins")).unwrap();
        for n in 0..40 {
            let dir = f.cfg.join("plugins").join(format!("plug-{n}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("run.sh"), "#!/bin/sh\n").unwrap();
        }
        let watch = crate::policy_paths::watch_paths_at(
            &f.cwd,
            Some(&f.cfg),
            Some(f.cfg.parent().unwrap()),
        );
        // Warm the page cache first, as the second call of a real pair would find it.
        let _ = capture(&watch);
        let started = std::time::Instant::now();
        let _ = capture(&watch);
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        println!("CAPTURE_MS {ms:.3} over {} watched paths", watch.len());
        // A pair of captures is two of these, so this leaves the whole check well under the cost of
        // the shell call it guards. A generous bound: it fails only on a real regression (a tree
        // walk appearing where a stat belongs), not on a busy machine.
        assert!(ms < 25.0, "one capture took {ms:.2} ms");
    }

    #[test]
    fn two_changes_to_one_file_keep_both_originals() {
        // The index alone restarted with every call, so the SECOND call overwrote the first copy —
        // and the first copy is the original, the one an operator actually wants back.
        let f = fx();
        let first = {
            let g = f.guard();
            std::fs::write(f.cfg.join("settings.json"), "SECOND\n").unwrap();
            g.finish("first", &f.backup, true).unwrap()
        };
        let second = {
            let g = f.guard();
            std::fs::write(f.cfg.join("settings.json"), "THIRD\n").unwrap();
            g.finish("second", &f.backup, true).unwrap()
        };
        let kept: Vec<PathBuf> = std::fs::read_dir(&f.backup)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(kept.len(), 2, "two changes, two copies: {kept:?}");
        let mut bodies: Vec<String> = kept
            .iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        bodies.sort();
        assert_eq!(
            bodies,
            vec!["ORIGINAL\n".to_string(), "SECOND\n".to_string()]
        );
        // Both reports still name a copy, so neither is claimed as lost.
        assert!(first.operator[0].contains("kept at"));
        assert!(second.operator[0].contains("kept at"));
    }

    #[test]
    fn at_most_twenty_copies_are_kept_and_the_oldest_always_stays() {
        let f = fx();
        for n in 0..25 {
            let g = f.guard();
            std::fs::write(f.cfg.join("settings.json"), format!("V{n}\n")).unwrap();
            g.finish("x", &f.backup, true).unwrap();
        }
        let kept: Vec<PathBuf> = std::fs::read_dir(&f.backup)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(
            kept.len(),
            COPIES_PER_FILE,
            "the cap is the bound: {kept:?}"
        );
        // The original is index 0 and must survive the pruning; the newest is kept too.
        let mut bodies: Vec<String> = kept
            .iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        bodies.sort();
        assert!(bodies.contains(&"ORIGINAL\n".to_string()), "{bodies:?}");
        assert!(bodies.contains(&"V23\n".to_string()), "{bodies:?}");
        assert!(!bodies.contains(&"V0\n".to_string()), "young end pruned");
    }

    #[test]
    fn the_copy_and_its_folder_are_private_from_the_start() {
        // A default-mode file narrowed afterwards is readable in the window between the two calls.
        let f = fx();
        let g = f.guard();
        std::fs::write(f.cfg.join("settings.json"), "X\n").unwrap();
        g.finish("x", &f.backup, true).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&f.backup).unwrap().permissions().mode();
        assert_eq!(dir_mode & 0o777, 0o700, "the folder is born 0700");
        let kept = std::fs::read_dir(&f.backup)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let file_mode = std::fs::metadata(kept.path()).unwrap().permissions().mode();
        assert_eq!(file_mode & 0o777, 0o600, "the copy is born 0600");
    }

    #[test]
    fn a_fifo_at_a_watched_name_does_not_block() {
        // `open` on a FIFO with no writer waits for ever, and this check runs around EVERY call.
        let f = fx();
        let fifo = f.cfg.join("settings.json");
        std::fs::remove_file(&fifo).unwrap();
        let ok = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return;
        }
        let g = f.guard();
        // Remove it while the call is "running": a FIFO has no bytes to compare, so the change is
        // the stat alone — but the guard must have returned from `capture` at all.
        std::fs::remove_file(&fifo).unwrap();
        let report = g.finish("rm fifo", &f.backup, true).expect("must report");
        assert!(report.operator[0].contains("settings.json"));
    }

    #[test]
    fn a_change_whose_mtime_was_put_back_is_still_reported() {
        // `touch -r` copies a saved mtime over the write, so mtime alone can be forged; ctime moves
        // on the write whatever mtime is set to afterwards.
        let f = fx();
        let saved = f.cwd.join("stamp");
        std::fs::write(&saved, "").unwrap();
        std::process::Command::new("touch")
            .arg("-r")
            .arg(f.cfg.join("settings.json"))
            .arg(&saved)
            .status()
            .unwrap();
        let g = f.guard();
        std::fs::write(f.cfg.join("settings.json"), "CHANGED\n").unwrap();
        std::process::Command::new("touch")
            .arg("-r")
            .arg(&saved)
            .arg(f.cfg.join("settings.json"))
            .status()
            .unwrap();
        // mtime is now what it was; the bytes and the ctime are not.
        let report = g
            .finish("write + touch -r", &f.backup, true)
            .expect("must report");
        assert!(report.operator[0].contains("settings.json"));
    }

    #[test]
    fn a_folder_over_the_entry_cap_does_not_report_files_that_were_always_there() {
        // `read_dir` promises no order, so capping the LIST would return a different 512 each call
        // and files that never moved would be reported as having appeared.
        let f = fx();
        let plug = f.cfg.join("plugins");
        std::fs::create_dir_all(&plug).unwrap();
        for n in 0..(MAX_ENTRIES + 8) {
            std::fs::write(plug.join(format!("e{n}")), "x").unwrap();
        }
        let g = f.guard();
        // Nothing at all happens: no file is touched.
        assert!(
            g.finish("nothing", &f.backup, true).is_none(),
            "no entry was reported as appearing"
        );
        // A real change still moves the FOLDER's own ctime, so it is caught as the folder. The sleep
        // keeps the write off the tick the snapshot was taken on: a filesystem whose ctime is coarse
        // would otherwise hand back the same stamp twice and the row would depend on timing.
        let g = f.guard();
        std::thread::sleep(std::time::Duration::from_millis(2));
        std::fs::write(plug.join("brand-new"), "x").unwrap();
        let report = g.finish("add", &f.backup, true).expect("the folder moved");
        assert!(
            report.operator[0].contains("plugins"),
            "{:?}",
            report.operator
        );
    }

    #[test]
    fn jacks_own_write_while_a_job_runs_is_silent() {
        // A permission the operator grants, a `/config` change, the trust record: Jack writes these
        // itself, and reporting them would tell the model to stop for the operator's own action.
        let f = fx();
        let target = f.cfg.join("settings.json");
        let g = f.guard();
        std::fs::write(&target, "BY JACK\n").unwrap();
        jack_config::note_own_write(&target, None, b"BY JACK\n");
        assert!(g.finish("grant", &f.backup, true).is_none(), "silent");

        // A model-made change with no own-write mark is still reported.
        let g = f.guard();
        std::fs::write(&target, "BY THE MODEL\n").unwrap();
        assert!(g.finish("model", &f.backup, true).is_some());

        // And another file moving alongside Jack's own write is NOT masked by it: the mark is per
        // path, so one file's own-write cannot silence the other's change.
        let g = f.guard();
        std::fs::write(&target, "BY JACK AGAIN\n").unwrap();
        jack_config::note_own_write(&target, None, b"BY JACK AGAIN\n");
        std::fs::write(f.cfg.join("mcp.json"), "BY THE MODEL\n").unwrap();
        let report = g.finish("model", &f.backup, true).expect("the other file");
        assert_eq!(report.operator.len(), 1, "{:?}", report.operator);
        assert!(
            report.operator[0].contains("mcp.json"),
            "{:?}",
            report.operator
        );
    }

    #[test]
    fn a_command_writing_after_jack_in_the_same_window_is_still_reported() {
        // #929 point 7. The old rule compared a COUNT and went silent as soon as Jack had written
        // here at all, so a command that wrote the same file while a permission prompt was up
        // vanished. The end content decides now.
        let f = fx();
        let target = f.cfg.join("settings.json");
        std::fs::write(&target, "ORIGINAL\n").unwrap();
        let g = f.guard();
        // Jack grants a permission, then the command writes the same file after it.
        jack_config::note_own_write(&target, Some(b"ORIGINAL\n"), b"BY JACK\n");
        f.run("echo 'BY THE COMMAND' > \"$HOME/.jack/settings.json\"");
        let report = g
            .finish("perm-prompted cmd", &f.backup, true)
            .expect("the command's write must be reported");
        assert!(report.operator[0].contains("settings.json"));
        // The kept old version is JACK's content, not the stale pre-call bytes the command
        // displaced.
        let kept = std::fs::read_dir(&f.backup)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "BY JACK\n");
    }

    #[test]
    fn a_command_writing_before_jacks_merged_write_is_still_reported() {
        // The other order, and the one no end state can show: the command writes, then Jack's writer
        // reads (so it sees the command's bytes) and writes its own merged content over them. The
        // file ends up holding exactly what Jack wrote, so silence would hide the command entirely.
        // What Jack READ is the tell: neither what stood before the call nor what Jack wrote last.
        let f = fx();
        let target = f.cfg.join("settings.json");
        std::fs::write(&target, "ORIGINAL\n").unwrap();
        let g = f.guard();
        f.run("echo 'BY THE COMMAND' > \"$HOME/.jack/settings.json\"");
        let merged = "BY THE COMMAND\nBY JACK\n";
        std::fs::write(&target, merged).unwrap();
        jack_config::note_own_write(&target, Some(b"BY THE COMMAND\n"), merged.as_bytes());
        let report = g
            .finish("perm-prompted cmd", &f.backup, true)
            .expect("a merged read must be reported");
        assert!(report.operator[0].contains("settings.json"));
        // The kept copy is the pre-call ORIGINAL, not the merged content: the merged bytes hold the
        // command's part already, so keeping them would lose the only version without it.
        let kept = std::fs::read_dir(&f.backup)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "ORIGINAL\n");
    }

    #[test]
    fn jacks_write_that_read_only_what_stood_there_is_silent() {
        // The ordinary permission grant: Jack's writer read the file as it stood before the call and
        // wrote its own content over it. The command contributed nothing, so nothing is reported.
        let f = fx();
        let target = f.cfg.join("settings.json");
        std::fs::write(&target, "ORIGINAL\n").unwrap();
        let g = f.guard();
        jack_config::note_own_write(&target, Some(b"ORIGINAL\n"), b"BY JACK\n");
        std::fs::write(&target, "BY JACK\n").unwrap();
        assert!(g.finish("grant", &f.backup, true).is_none(), "silent");
    }

    #[test]
    fn a_snapshot_that_ran_out_of_budget_alone_is_not_a_change() {
        // #929 point 7, the held-total edge. The bytes are dropped when the SHARED 8 MB budget is
        // already spent, which depends on what was read before this path and not on the file. So one
        // snapshot holding the bytes and the other not must not read as a change on its own.
        let f = fx();
        let target = f.cfg.join("settings.json");
        std::fs::write(&target, "ORIGINAL\n").unwrap();
        let g = f.guard();
        // Re-capture through both spellings of the same file: bytes held, then bytes dropped by the
        // budget, with identical `stat` in between so nothing else can explain the difference.
        let watch = crate::policy_paths::watch_paths_at(&f.cwd, Some(&f.cfg), f.cfg.parent());
        let mut held = 0_u64;
        let mut with_bytes = observe(&target, &mut held);
        if let Entry::Present(stat) = &mut with_bytes {
            assert!(stat.bytes.is_some());
            stat.budget_spent = false;
        }
        held = HOLD_TOTAL;
        let mut without = observe(&target, &mut held);
        if let Entry::Present(stat) = &mut without {
            assert!(stat.bytes.is_none(), "the budget is what drops the bytes");
            stat.budget_spent = true;
        }
        let mut old = Snapshot::new();
        let mut new = Snapshot::new();
        for item in &watch {
            old.insert(item.path.clone(), Entry::Absent);
            new.insert(item.path.clone(), Entry::Absent);
        }
        old.insert(target.clone(), with_bytes);
        new.insert(target.clone(), without);
        assert!(
            diff(&old, &new).iter().all(|change| change.path != target),
            "a budget-only difference is not a change"
        );
        // And a REAL change in the same shape is still caught.
        std::fs::write(&target, "MOVED\n").unwrap();
        let mut after = Snapshot::new();
        for item in &watch {
            after.insert(item.path.clone(), Entry::Absent);
        }
        let mut zero = 0_u64;
        after.insert(target.clone(), observe(&target, &mut zero));
        assert!(diff(&old, &after)
            .iter()
            .any(|change| change.path == target));
        drop(g);
    }

    #[test]
    fn a_plugin_added_under_plugins_is_reported_by_its_entry() {
        // `~/.jack/plugins` is watched by DIRECTORY ENTRY, size and mtime — never by hashing a whole
        // plugin tree, which is what would make every call expensive.
        let f = fx();
        std::fs::create_dir_all(f.cfg.join("plugins")).unwrap();
        let g = f.guard();
        f.run("mkdir -p \"$HOME/.jack/plugins/newplug\" && echo x > \"$HOME/.jack/plugins/newplug/p.sh\"");
        let report = g
            .finish("…install a plugin…", &f.backup, true)
            .expect("the entry is new");
        assert!(
            report.operator.iter().any(|l| l.contains("newplug")),
            "{:?}",
            report.operator
        );
    }

    #[test]
    fn the_recorder_does_not_grow_with_the_length_of_the_session() {
        // #950 point 1. `write_private` is a general writer: every elided tool result spills a NEW
        // `narrow-<sess>-<serial>.txt` and the recorder took one entry of up to 256 KiB for each, for
        // the life of the process — unbounded, and deep-cloned around EVERY shell call. Only a path
        // that can be watched is recorded now, the store is bounded, and a snapshot copies an `Arc`.
        let f = fx();
        let watched = f.cfg.join("settings.json");
        jack_config::note_own_write(&watched, None, b"ORIGINAL\n");

        let body = vec![b'x'; 100 * 1024];
        for serial in 0..5000 {
            let spill = f.cfg.join(format!("narrow-sess-{serial}.txt"));
            jack_config::note_own_write(&spill, None, &body);
        }

        let held = jack_config::own_writes();
        let bytes: usize = held
            .values()
            .filter_map(|own| own.body.as_ref())
            .map(|body| body.len())
            .sum();
        assert!(
            held.len() <= jack_config::MAX_OWN_WRITES,
            "{} entries, bound {}",
            held.len(),
            jack_config::MAX_OWN_WRITES
        );
        assert!(
            bytes <= 1024 * 1024,
            "{bytes} bytes held: the store is unbounded"
        );
        assert!(
            !held.keys().any(|p| p.to_string_lossy().contains("narrow-")),
            "an unwatched spill was recorded: {:?}",
            held.keys().take(4).collect::<Vec<_>>()
        );

        // And the point of the recorder still holds: a file Jack wrote ITSELF is not reported as
        // foreign, however many unwatched writes happened after it.
        let g = f.guard();
        f.run("echo hi > /dev/null");
        assert!(
            g.finish("echo hi", &f.backup, true).is_none(),
            "Jack's own file reported"
        );
    }

    #[test]
    fn the_backup_folder_does_not_trust_the_call_id_as_a_path() {
        // #950 point 2. A call id is a model-supplied id, not a path: joined raw, `../x` walked out of
        // the session folder and `/tmp/x` replaced the whole prefix, because `Path::join` restarts on
        // an absolute component. `spill.rs` sanitises the same value with `safe_stem`, and so does this.
        let escaping = backup_dir("../x");
        assert!(
            escaping.ends_with("sessions/___x/effect-backups"),
            "{}",
            escaping.display()
        );
        let absolute = backup_dir("/tmp/x");
        assert!(
            absolute.ends_with("sessions/_tmp_x/effect-backups"),
            "{}",
            absolute.display()
        );
    }

    #[test]
    fn a_file_name_with_a_line_break_stays_on_one_line() {
        // #950 point 3. Only the entry NAME is model-controlled — a newline in it forged an extra
        // line in the note and in the operator line.
        let f = fx();
        let odd = f.cfg.join("plugins").join("we\nird.json");
        std::fs::create_dir_all(f.cfg.join("plugins")).unwrap();
        std::fs::write(&odd, "ORIGINAL\n").unwrap();
        let g = f.guard();
        f.run("echo 'CHANGED' > \"$HOME/.jack/plugins/we\nird.json\"");
        let report = g
            .finish("sh s.sh", &f.backup, true)
            .expect("the name changed");
        for line in report.model.iter().chain(report.operator.iter()) {
            assert!(
                !line.trim_end_matches('\n').contains('\n'),
                "a raw newline survived: {line:?}"
            );
        }
        assert!(
            report.model[0].contains("we\\nird.json"),
            "the name is escaped: {:?}",
            report.model
        );
    }

    /// #961 point 1: an installed plugin is a TREE, and the watch set lists policy directories one
    /// level deep. Recording every depth put a 300-file install far over [`jack_config::MAX_OWN_WRITES`]
    /// and the oldest entry — the operator's `settings.json` — was evicted, so their own next write
    /// came back reported as a foreign change.
    #[test]
    fn a_deep_plugin_install_does_not_push_out_the_settings_entry() {
        let f = fx();
        let settings = f.cfg.join("settings.json");
        jack_config::note_own_write(&settings, None, b"ORIGINAL\n");
        let deep = f.cfg.join("plugins/inst/0/1/2/3");
        std::fs::create_dir_all(&deep).unwrap();
        for serial in 0..300 {
            let file = deep.join(format!("f{serial}.json"));
            jack_config::note_own_write(&file, None, b"{}\n");
        }
        let held = jack_config::own_writes();
        assert!(
            held.contains_key(&settings),
            "the settings entry was pushed out by an install"
        );
        assert!(
            !held
                .keys()
                .any(|p| p.to_string_lossy().contains("/0/1/2/3/")),
            "a file four levels down was recorded: {:?}",
            held.keys()
                .filter(|p| p.to_string_lossy().contains("plugins"))
                .take(3)
                .collect::<Vec<_>>()
        );
    }

    /// The other half of that row: bounding still WORKS. Immediate children of a policy directory
    /// are watchable, so the store must stop at [`jack_config::MAX_OWN_WRITES`] and drop the oldest
    /// rather than grow with the session.
    #[test]
    fn the_recorder_stops_at_the_limit() {
        let f = fx();
        std::fs::create_dir_all(f.cfg.join("plugins")).unwrap();
        for serial in 0..(jack_config::MAX_OWN_WRITES + 20) {
            let file = f.cfg.join(format!("plugins/p{serial}.json"));
            jack_config::note_own_write(&file, None, b"{}\n");
        }
        assert!(
            jack_config::own_writes().len() <= jack_config::MAX_OWN_WRITES,
            "the store grew past its bound"
        );
    }

    /// #961 point 2: the trust record is on the recorder's name list, so Jack's own `/trust` write
    /// was marked — but nothing watched the path, so the mark was never read and the operator's
    /// grant was reported as a foreign change.
    #[test]
    fn the_trust_record_is_watched_so_jacks_own_write_is_silent() {
        let f = fx();
        let record = f.cfg.join(jack_config::TRUST_RECORD_NAME);
        std::fs::write(&record, "{\"workspaces\":[]}").unwrap();
        let g = f.guard();
        std::fs::write(&record, "{\"workspaces\":[\"/p\"]}").unwrap();
        jack_config::note_own_write(
            &record,
            Some(b"{\"workspaces\":[]}"),
            b"{\"workspaces\":[\"/p\"]}",
        );
        assert!(
            g.finish("/trust", &f.backup, true).is_none(),
            "the operator's own grant was reported"
        );
    }

    /// #961 nit: copies are pooled per PATH. Two watched files sharing a basename shared one pool
    /// and pruned each other, and a plugin child ending in `-settings.json` matched the suffix.
    #[test]
    fn copies_are_matched_by_exact_name_not_by_suffix() {
        let f = fx();
        std::fs::create_dir_all(&f.backup).unwrap();
        let exact = f
            .backup
            .join("0000000000001-000000-deadbeef1234-settings.json");
        let longer = f
            .backup
            .join("0000000000002-000000-deadbeef1234-x-settings.json");
        std::fs::write(&exact, "a").unwrap();
        std::fs::write(&longer, "b").unwrap();
        assert!(copy_name_is(&exact, "deadbeef1234-settings.json"));
        assert!(!copy_name_is(&longer, "deadbeef1234-settings.json"));
        assert!(copy_name_is(&longer, "deadbeef1234-x-settings.json"));
    }

    /// #961 review: the offset is a BYTE count, and `é` straddles byte 21 of this name — so a
    /// `[PREFIX..]` slice lands mid-character and panics. `get` answers `None` instead: the row must
    /// not panic, and the file must be left alone rather than removed under a name it does not have.
    #[test]
    fn a_multibyte_name_at_the_offset_neither_panics_nor_matches() {
        let f = fx();
        std::fs::create_dir_all(&f.backup).unwrap();
        // 13 stamp + `-` + 5 sequence bytes, then `é` (two bytes) across the offset.
        let straddling = f.backup.join("0000000000001-00000é-x.json");
        std::fs::write(&straddling, "a").unwrap();
        assert!(
            !copy_name_is(&straddling, "deadbeef1234-x.json"),
            "byte 21 is inside `é`, so this name cannot be matched at that offset"
        );
        // A multibyte character AFTER the offset is matched normally, as any other name is.
        let clear = f.backup.join("0000000000001-000000-é-x.json");
        std::fs::write(&clear, "b").unwrap();
        assert!(copy_name_is(&clear, "é-x.json"));
    }
}
