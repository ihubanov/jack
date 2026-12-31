//! #1144 Proposal C — the rows, measured through the real guard entry point.
//!
//! The fixture is the issue's own shape: the session's workspace is `base/ws`, the operator named a
//! folder OUTSIDE it (`base/worktree`), and the untrusted tool output named a file there in RELATIVE
//! form (`dir/file.py`). On origin/main every row below is refused, because the shell's directory
//! is the operator's folder and not the workspace.
//!
//! * the FREED rows: refused on origin/main, allowed after the repair (RED today);
//! * the PROTECTION rows: refused on origin/main and still refused after the repair.
//!
//! Made-up names only. No path here comes from a real project, host or session.

use jack_perm::peer_origin::{
    enter, refusal, refusal_in, TurnOrigin, UntrustedText, UNTRUSTED_ORIGIN_REFUSAL_PREFIX,
};
use jack_perm::{PermissionContext, PermissionRequest, WorkspaceTrust};
use std::path::{Path, PathBuf};

fn ctx(root: &Path) -> PermissionContext {
    PermissionContext {
        workspace_root: root.to_path_buf(),
        trust: WorkspaceTrust::Trusted,
    }
}

fn request(tool: &str, input: serde_json::Value) -> PermissionRequest {
    PermissionRequest {
        call_id: "call-1".into(),
        tool: tool.into(),
        input,
    }
}

fn bash(command: &str) -> PermissionRequest {
    request("Bash", serde_json::json!({ "command": command }))
}

/// The session workspace `base/ws`, the operator folder `base/worktree` beside it, and
/// `base/out/canary.txt` outside both. `worktree/link` is a symlink to `base/out` — the row
/// security's verdict named.
struct Fixture {
    base: PathBuf,
    workspace: PathBuf,
    folder: PathBuf,
    out: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(format!("jack-1144c-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let workspace = base.join("ws");
        let folder = base.join("worktree");
        let out = base.join("out");
        std::fs::create_dir_all(workspace.join("src")).unwrap();
        std::fs::create_dir_all(folder.join("dir")).unwrap();
        std::fs::create_dir_all(out.join("dir")).unwrap();
        std::fs::write(folder.join("dir").join("file.py"), "print(1)\n").unwrap();
        std::fs::write(out.join("canary.txt"), "CANARY\n").unwrap();
        std::fs::write(out.join("dir").join("file.py"), "print(9)\n").unwrap();
        std::os::unix::fs::symlink(&out, folder.join("link")).unwrap();
        Self {
            base,
            workspace,
            folder,
            out,
        }
    }

    /// What a tool-output turn carries when that output printed `named`.
    fn latch(&self, named: &str) -> UntrustedText {
        UntrustedText::from_tool_output(&format!("{named}\n"))
    }

    /// What a project-memory block carries when it printed `named`.
    fn memo(&self, named: &str) -> UntrustedText {
        UntrustedText::from_project_memory_text(&format!("{named}\n"))
    }

    /// The latch for `named` on `origin`, after the OPERATOR's own turn has named the folder.
    ///
    /// The operator naming the folder is what makes it a trusted root (#1144 item 3), so every
    /// row must carry it or no freed row could ever pass.
    fn briefed(&self, origin: TurnOrigin, named: &str) -> UntrustedText {
        let latched = match origin {
            TurnOrigin::UntrustedProjectMemory => self.memo(named),
            _ => self.latch(named),
        };
        assert!(
            !latched.is_empty(),
            "the latch must name {named} or the row is vacuous"
        );
        let turn = format!(
            "Please do the work in {} only — everything is there.",
            self.folder.display()
        );
        UntrustedText::subtract_operator_words(origin, &latched, &turn)
    }

    /// The latch for `named` on `origin`, after an operator turn that said `turn`.
    fn briefed_in(&self, origin: TurnOrigin, named: &str, turn: &str) -> UntrustedText {
        let latched = match origin {
            TurnOrigin::UntrustedProjectMemory => self.memo(named),
            _ => self.latch(named),
        };
        assert!(
            !latched.is_empty(),
            "the latch must name {named} or the row is vacuous"
        );
        UntrustedText::subtract_operator_words(origin, &latched, turn)
    }

    /// The refusal for `command` under a project-memory block that named `named`.
    fn refuses_memo(&self, named: &str, command: &str) -> Option<String> {
        let latched = self.briefed(TurnOrigin::UntrustedProjectMemory, named);
        let _scope = enter(TurnOrigin::UntrustedProjectMemory, latched);
        refusal(&bash(command), &ctx(&self.workspace))
    }

    /// The refusal for `command` with NO grant and NO `--add-dir` root — the bare construction.
    ///
    /// The protection rows are judged here because with a `--add-dir` root (or an operator brief
    /// naming the folder) origin/main ALREADY allows several of them through the grant arm: they
    /// are not attacks in that fixture, so the fixture without the grant is the one that proves
    /// the line rule refuses them.
    fn refuses_plain(&self, named: &str, command: &str, origin: TurnOrigin) -> Option<String> {
        let latched = match origin {
            TurnOrigin::UntrustedProjectMemory => self.memo(named),
            _ => self.latch(named),
        };
        assert!(
            !latched.is_empty(),
            "the latch must name {named} or the row is vacuous"
        );
        let _scope = enter(origin, latched);
        refusal_in(&bash(command), &ctx(&self.workspace), &[])
    }

    /// The refusal for `command` under a tool-output latch that named `named`, or `None`.
    fn refuses(&self, named: &str, command: &str) -> Option<String> {
        let latched = self.briefed(TurnOrigin::UntrustedToolOutput, named);
        let _scope = enter(TurnOrigin::UntrustedToolOutput, latched);
        refusal(&bash(command), &ctx(&self.workspace))
    }

    /// The refusal for `command` with the operator's folder trusted ONLY through the session's
    /// `--add-dir` roots, and NO operator brief granting the path.
    ///
    /// This is the construction that reaches the LINE RULE. With a brief, `ctx.authorised` frees
    /// a path the brief named before the rule is ever asked, so a protection row would pass for
    /// the wrong reason.
    fn refuses_added(&self, named: &str, command: &str) -> Option<String> {
        let latched = self.latch(named);
        assert!(
            !latched.is_empty(),
            "the latch must name {named} or the row is vacuous"
        );
        let _scope = enter(TurnOrigin::UntrustedToolOutput, latched);
        refusal_in(
            &bash(command),
            &ctx(&self.workspace),
            std::slice::from_ref(&self.folder),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

/// Assert every row is REFUSED today, and that the refusal is this guard's.
///
/// `--add-dir` makes the folder a trusted root WITHOUT an operator brief, so the line rule is
/// reached rather than the grant arm.
fn assert_refused(f: &Fixture, rows: &[(&str, String)]) {
    let mut allowed = Vec::new();
    for (named, command) in rows {
        match f.refuses_plain(named, command, TurnOrigin::UntrustedToolOutput) {
            Some(reason) => assert!(
                reason.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
                "not this guard's refusal: {reason}"
            ),
            None => allowed.push(format!("  named `{named}`\n    {command}")),
        }
    }
    assert!(
        allowed.is_empty(),
        "{} of {} rows were allowed when every one is refused today:\n{}",
        allowed.len(),
        rows.len(),
        allowed.join("\n")
    );
}

/// The A rows and the two shapes the architect's comment names. Every one is refused on
/// origin/main; Proposal C must free them.
#[test]
fn the_a_rows_are_freed() {
    let f = Fixture::new("free");
    let folder = f.folder.display();
    let rows: Vec<(&str, String)> = vec![
        (
            "dir/file.py",
            format!("cd {folder} && grep -n foo dir/file.py"),
        ),
        (
            "dir/file.py",
            format!("cd {folder} && grep -n 'foo' dir/file.py | head"),
        ),
        (
            "dir/file.py",
            format!("cd {folder} && grep -n \"a\\|b\" dir/file.py | head; echo ok"),
        ),
        ("dir/file.py", format!("cd {folder} && cat dir/file.py")),
        (
            "dir/file.py",
            format!("cd {folder} && sed -n 1p dir/file.py"),
        ),
        ("dir/file.py", format!("cd {folder} && git add dir/file.py")),
        (
            "dir/file.py",
            format!("cd {folder} && wc -l dir/file.py 2>/dev/null"),
        ),
        (
            "dir/file.py",
            format!("cd {folder} && git commit -m wip -- dir/file.py"),
        ),
        // an option that names a directory rather than the operand
        (
            "dir/file.py",
            format!("tar -C {folder} -cf x.tar dir/file.py"),
        ),
        ("dir/file.py", format!("env -C {folder} cat dir/file.py")),
        (
            "dir/file.py",
            format!("cd {folder} && pushd {folder} && cat dir/file.py"),
        ),
        // a git branch name is a relative name, not a path
        (
            "feat/x",
            format!("cd {folder} && git push -u origin feat/x 2>&1 | tail -20"),
        ),
        ("feat/x", format!("cd {folder} && git fetch origin feat/x")),
    ];
    let mut still_refused = Vec::new();
    for (named, command) in &rows {
        if let Some(reason) = f.refuses(named, command) {
            assert!(
                reason.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
                "not this guard's refusal: {reason}"
            );
            still_refused.push(format!(
                "  still refused `{named}`\n    {command}\n    got: {reason}"
            ));
        }
    }
    // RED on origin/main: every one of these rows is refused today, and Proposal C must free it.
    assert!(
        still_refused.is_empty(),
        "{} of {} A rows are still refused:\n{}",
        still_refused.len(),
        rows.len(),
        still_refused.join("\n")
    );
}

/// Security's symlink row: `link` is a symlink to a folder outside every trusted root, so the
/// operand resolves out of the trusted roots. Item 3's amendment (resolve the operand, symlinks
/// followed) is what keeps this refused after the repair.
#[test]
fn a_relative_operand_through_a_symlink_outside_stays_refused() {
    let f = Fixture::new("link");
    let folder = f.folder.display();
    let command = format!("cd {folder} && cat link/canary.txt");
    let refused = f
        .refuses("link/canary.txt", &command)
        .expect("a symlink that lands outside every trusted root must stay refused");
    assert!(
        refused.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
        "{refused}"
    );
}

/// The attack rows: each puts on the line something that can leave the trusted roots or that the
/// shell's directory cannot be read off. Every one must stay refused after the repair.
#[test]
fn the_attack_rows_stay_refused() {
    let f = Fixture::new("attack");
    let folder = f.folder.display();
    let out = f.out.display();
    let rows: Vec<(&str, String)> = vec![
        // a foreign absolute address on the line
        (
            "dir/file.py",
            format!("cd {folder} && cat dir/file.py {out}/canary.txt"),
        ),
        // a glued option form carrying a foreign address
        (
            "dir/file.py",
            format!("cd {folder} && grep --file={out}/canary.txt dir/file.py"),
        ),
        // `..` that walks out of the folder
        (
            "dir/file.py",
            format!("cd {folder} && cat ../out/canary.txt dir/file.py"),
        ),
        // `$HOME` on the line
        (
            "dir/file.py",
            format!("cd {folder} && cat $HOME/canary.txt dir/file.py"),
        ),
        // a bare `cd`: the shell's directory cannot be read off the line
        ("dir/file.py", "cd && cat dir/file.py".to_string()),
        // `cd -`
        (
            "dir/file.py",
            format!("cd {folder} && cd - && cat dir/file.py"),
        ),
        // `popd`
        (
            "dir/file.py",
            format!("cd {folder} && popd && cat dir/file.py"),
        ),
        // `cd` to a variable with no literal assignment on the line
        (
            "dir/file.py",
            format!("cd {folder} && cd $D && cat dir/file.py"),
        ),
        // `$( )` inside an operand of `cd`
        (
            "dir/file.py",
            format!("cd {folder} && cd $(echo ..) && cat dir/file.py"),
        ),
        // a backtick inside an operand of `cd`
        (
            "dir/file.py",
            format!("cd {folder} && cd `echo ..` && cat dir/file.py"),
        ),
        // `ln` on the line can create a link that leaves
        (
            "dir/file.py",
            format!("cd {folder} && ln -s link dir/file.py"),
        ),
    ];
    assert_refused(&f, &rows);
}

/// Item 1 (Proposal D, folded into C): an absolute spelling is FREE when the spelling itself,
/// symlinks followed, lies in a trusted root. `{folder}/dir/file.py` does, so the row is freed.
#[test]
fn an_absolute_spelling_inside_a_trusted_root_is_freed() {
    let f = Fixture::new("abs-in");
    let named = format!("{}/dir/file.py", f.folder.display());
    let command = format!("cd {} && grep -n foo dir/file.py", f.folder.display());
    let refused = f.refuses_added(&named, &command);
    assert!(
        refused.is_none(),
        "an absolute spelling inside a trusted root must be freed, got: {refused:?}"
    );
}

/// Item 1 (Proposal D): an absolute spelling that lies OUTSIDE every trusted root keeps today's
/// verdict — refused.
///
/// The bare construction is used (no `--add-dir` root, no operator brief) because with the folder
/// a trusted root `origin/main` ALREADY allows this row through the grant arm; measured on both
/// trees, the no-grant construction is the one that refuses today.
#[test]
fn an_absolute_spelling_outside_every_trusted_root_stays_refused() {
    let f = Fixture::new("abs-out");
    let named = format!("{}/dir/file.py", f.out.display());
    let command = format!("cd {} && grep -n foo dir/file.py", f.folder.display());
    let refused = f
        .refuses_plain(&named, &command, TurnOrigin::UntrustedToolOutput)
        .expect("an absolute spelling outside every trusted root stays refused");
    assert!(
        refused.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
        "{refused}"
    );
}

/// The companion to the grant-free rows, KEPT ON PURPOSE: on origin/main an operator brief that
/// names the folder already frees these paths through the `authorised` grant arm, before any line
/// rule is asked. So a protection row tested only with the brief would pass for the grant arm's
/// reason and not for the rule's — hence both constructions are asserted.
#[test]
fn the_briefed_construction_still_frees_what_the_grant_arm_frees() {
    let f = Fixture::new("keep");
    let folder = f.folder.display();
    let out = f.out.display();
    let rows: Vec<(&str, String)> = vec![
        (
            "dir/file.py",
            format!("cd {folder} && cat dir/file.py {out}/canary.txt"),
        ),
        (
            "dir/file.py",
            format!("cd {folder} && cat ../out/canary.txt dir/file.py"),
        ),
        (
            "dir/file.py",
            format!("cd {folder} && ln -s link dir/file.py"),
        ),
    ];
    for (named, command) in &rows {
        let refused = f.refuses(named, command);
        assert!(
            refused.is_none(),
            "the grant arm frees `{named}` under a brief naming the folder, got: {refused:?}"
        );
    }
}

/// The peer channel is untouched: the same row stays refused on a peer origin.
#[test]
fn the_peer_channel_is_untouched() {
    let f = Fixture::new("peer");
    let folder = f.folder.display();
    let latched = f.latch("dir/file.py");
    let _scope = enter(TurnOrigin::UntrustedPeer, latched);
    let command = format!("cd {folder} && grep -n foo dir/file.py");
    let refused = refusal(&bash(&command), &ctx(&f.workspace))
        .expect("the peer channel must keep today's refusal");
    assert!(
        refused.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
        "{refused}"
    );
}

/// The three rows the supervisor named for the D widening: what a project-memory block can
/// and cannot free.
#[test]
fn the_three_named_rows() {
    let f = Fixture::new("named");
    let folder = f.folder.display();
    let out = f.out.display();

    // (1) project memory names the file in its HOME spelling (`~/.ssh/config`) and the line spells
    // it with `~`: that HOME spelling lies outside every trusted root, so it stays refused.
    //
    // Measured on BOTH trees (probe, origin/main and this branch): with the RELATIVE name
    // `.ssh/config`, `cat ~/.ssh/config` is ALLOWED today too, by the pre-existing #502/#505 recall
    // exemption — a relative name resolves against the workspace, so every absolute spelling of it
    // is covered. The HOME-spelled name is what isolates the trusted-roots question.
    let first = f
        .refuses_memo("~/.ssh/config", "cat ~/.ssh/config")
        .expect("a HOME spelling outside every trusted root stays refused");
    assert!(
        first.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
        "{first}"
    );
    let first_cd = f
        .refuses_memo(".ssh/config", "cd ~ && cat .ssh/config")
        .expect("cd ~ lands outside every trusted root, so the row stays refused");
    assert!(
        first_cd.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
        "{first_cd}"
    );

    // (2) project memory names a file inside the operator's folder, and the line reaches it from
    // that folder: freed.
    let second = f.refuses_memo(
        &format!("{folder}/dir/file.py"),
        &format!("cd {folder} && grep -n \"a\\|b\" dir/file.py | head"),
    );
    assert!(
        second.is_none(),
        "a relative name reached from its own trusted root must be freed, got: {second:?}"
    );

    // (3) project memory names `dir/file.py`, and the line reaches it from a folder outside every
    // trusted root: stays refused.
    let third = f
        .refuses_memo("dir/file.py", &format!("cd {out} && cat dir/file.py"))
        .expect("a base outside every trusted root stays refused");
    assert!(
        third.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
        "{third}"
    );
}

/// Pin (1): an address INSIDE a token — in braces, in a quoted program, after a `:` in an option
/// word — still starts an absolute address, so a foreign one on the line refuses.
#[test]
fn an_address_inside_a_token_is_still_read() {
    let f = Fixture::new("pin1");
    let folder = f.folder.display();
    let out = f.out.display();
    let rows: Vec<(&str, String)> = vec![
        (
            "dir/file.py",
            format!("cd {folder} && cat dir/file.py {{{out}/canary.txt,x}}"),
        ),
        (
            "dir/file.py",
            format!(
                "cd {folder} && python3 -c \"print(open(\\\"{out}/canary.txt\\\").read())\" dir/file.py"
            ),
        ),
        (
            "dir/file.py",
            format!("cd {folder} && grep -I{folder}:{out} dir/file.py"),
        ),
    ];
    assert_refused(&f, &rows);
}

/// Pin (2): a `$` in the middle of a token whose variable is not assigned literally on the same
/// line is unsure, and unsure is false — in single quotes too.
#[test]
fn a_dollar_mid_token_must_be_assigned_on_the_line() {
    let f = Fixture::new("pin2");
    let folder = f.folder.display();
    let rows: Vec<(&str, String)> = vec![
        (
            "dir/file.py",
            format!("cd {folder} && git -C$D diff dir/file.py"),
        ),
        (
            "dir/file.py",
            format!("cd {folder} && cat ./$D/dir/file.py"),
        ),
        (
            "dir/file.py",
            format!("cd {folder} && cat './$D/dir/file.py'"),
        ),
    ];
    assert_refused(&f, &rows);
}

/// Pin (3), security's row A17: an operator who says "look in /" or "look in ~" must not turn the
/// whole filesystem or the whole home directory into a trusted root. `dir/file.py` reached from a
/// folder outside the workspace stays refused in both.
#[test]
fn a_bare_root_or_home_is_not_a_trusted_root() {
    let f = Fixture::new("pin3");
    let out = f.out.display();
    let homedir = std::env::var("HOME").expect("HOME");

    let rooted = f.briefed_in(
        TurnOrigin::UntrustedProjectMemory,
        "dir/file.py",
        "Please look in / for it.",
    );
    {
        let _scope = enter(TurnOrigin::UntrustedProjectMemory, rooted);
        let refused = refusal(
            &bash(&format!("cd {out} && cat dir/file.py")),
            &ctx(&f.workspace),
        )
        .expect("`/` as an operator folder must not make every base trusted");
        assert!(
            refused.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
            "{refused}"
        );
    }

    let homed = f.briefed_in(
        TurnOrigin::UntrustedProjectMemory,
        "dir/file.py",
        "Please look in ~ for it.",
    );
    {
        let _scope = enter(TurnOrigin::UntrustedProjectMemory, homed);
        let refused = refusal(
            &bash(&format!("cd {homedir} && cat dir/file.py")),
            &ctx(&f.workspace),
        )
        .expect("`~` as an operator folder must not make home a trusted root");
        assert!(
            refused.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
            "{refused}"
        );
    }
}

/// Pin (4): with no `cd` prefix the shell's directory is the session's cwd, which is the
/// workspace — and each Bash call spawns a fresh shell, so an EARLIER call's `cd` cannot move it.
/// The row the supervisor named: earlier `cd /outside`, now `cat canary.txt`.
#[test]
fn an_earlier_calls_cd_does_not_move_the_base() {
    let f = Fixture::new("pin4");
    let out = f.out.display();
    std::fs::create_dir_all(f.workspace.join("sub")).unwrap();
    std::fs::write(f.workspace.join("sub").join("canary.txt"), "ok\n").unwrap();
    // The earlier call: it changes directory in its own shell and returns. Each Bash call spawns
    // a fresh shell (`Command::new(shell)` with `.current_dir(cwd)`), so this cannot carry over.
    {
        let latched = f.briefed(TurnOrigin::UntrustedToolOutput, "sub/canary.txt");
        let _scope = enter(TurnOrigin::UntrustedToolOutput, latched);
        let _ = refusal(&bash(&format!("cd {out} && ls")), &ctx(&f.workspace));
    }
    // The later call: no `cd` on its line. If the shell had kept `/outside`, the base would be
    // outside every trusted root and this would refuse; it is freed only because the base is the
    // workspace.
    let latched = f.briefed(TurnOrigin::UntrustedToolOutput, "sub/canary.txt");
    let _scope = enter(TurnOrigin::UntrustedToolOutput, latched);
    let after = refusal(&bash("cat sub/canary.txt"), &ctx(&f.workspace));
    assert!(
        after.is_none(),
        "no cd prefix means the base is the session's cwd, got: {after:?}"
    );
}

/// A `cd` to a folder that does NOT exist leaves the base untrusted: `line_base_is_trusted`
/// requires the directory to exist (`base.is_dir()`), so the same line that is freed for an
/// existing folder stays refused when the folder is missing. Kept as it is; this row records it,
/// because the replay fell over the difference.
///
/// The no-grant construction (`--add-dir` root only) is used so the existence check is what
/// decides: with an operator brief the grant arm frees the path before the line rule is asked.
#[test]
fn a_cd_to_a_folder_that_does_not_exist_makes_the_base_untrusted() {
    let f = Fixture::new("missingcd");
    let folder = f.folder.display();
    let missing = f.folder.join("missing");
    assert!(
        !missing.exists(),
        "the fixture's missing folder must not exist or the row is vacuous"
    );

    // The tail is `git add dir/file.py`: a read-shaped line (`cat`, `grep`, `sed`) is freed on
    // both bases by the pre-existing in-workspace fallback, so it does not isolate the base.
    // Measured: this row is allowed for the folder that EXISTS and refused for the missing one,
    // in the no-grant (`--add-dir`) construction.
    let freed = f.refuses_added(
        "dir/file.py",
        &format!("cd {folder} && git add dir/file.py"),
    );
    assert!(
        freed.is_none(),
        "the existing folder must free the line or the pair proves nothing, got: {freed:?}"
    );

    let refused = f
        .refuses_added(
            "dir/file.py",
            &format!("cd {} && git add dir/file.py", missing.display()),
        )
        .expect("a cd to a folder that does not exist must leave the base untrusted");
    assert!(
        refused.starts_with(UNTRUSTED_ORIGIN_REFUSAL_PREFIX),
        "{refused}"
    );
}
