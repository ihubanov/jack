//! `Schedule`'s two bounds, driven through the real binary (#626).
//!
//! The cap and the expiry are the difference between "a turn can arm a later run" and "a turn can
//! leave a wake nobody remembers adding". Both are graded here through `--invoke-tool Schedule` and
//! a real `--fire-schedules` pass over the same store, so the row the model writes is the row a
//! later tick reads — not a copy inside a unit test.
//!
//! The store lives at `$JACK_CONFIG_DIR/schedules.json`, and the fire pass takes the same
//! `config_home()` the tool does, so the tests never touch the operator's own home. A row is made
//! due by rewriting its own timing rather than by sleeping a minute of wall clock.

use serde_json::Value;
use std::process::Command;

/// A scratch config home, distinct by pid and label so sibling tests cannot share a store.
struct Home(std::path::PathBuf);

impl std::ops::Deref for Home {
    type Target = std::path::Path;

    fn deref(&self) -> &std::path::Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for Home {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn home(label: &str) -> Home {
    let dir = std::env::temp_dir().join(format!("jack-626-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch home");
    Home(dir)
}

/// The tool's own JSON outcome. Exit 0 is a completed call; the status field carries the verdict.
fn schedule(home: &Home, input: Value) -> Value {
    schedule_as(home, None, input)
}

/// #820: the same call, made AS `session`, so the row it arms carries that owner.
fn schedule_as(home: &Home, session: Option<&str>, input: Value) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(["--invoke-tool", "Schedule", "--input"])
        .arg(input.to_string())
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home);
    if let Some(session) = session {
        cmd.args(["--schedule-owner", session]);
    }
    let out = cmd.output().expect("run jack");
    assert!(
        out.status.success(),
        "a completed tool call must exit 0: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("a JSON outcome")
}

/// One idle-tick pass: the lines of every row that came due, with the exit code.
fn fire(home: &Home) -> (bool, String) {
    fire_as(home, None)
}

/// #820: one idle-tick pass AS a session, or identity-free when `session` is `None`.
fn fire_as(home: &Home, session: Option<&str>) -> (bool, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("--fire-schedules")
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home);
    if let Some(session) = session {
        cmd.args(["--schedule-owner", session]);
    }
    let out = cmd.output().expect("run jack --fire-schedules");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

/// The stored row, read straight off the disk the binary wrote.
fn store(home: &Home) -> Value {
    let raw = std::fs::read_to_string(home.join("schedules.json")).expect("a store was written");
    serde_json::from_str(&raw).expect("a JSON store")
}

/// The id `add` reported, so a test addresses the row it just made rather than assuming a position.
fn id_of(added: &Value) -> String {
    added["data"]["id"]
        .as_str()
        .expect("add reports the id")
        .to_string()
}

/// Rewrite one stored row's fields by id, so a test can place that row in time without a sleep.
///
/// Addressed by id, not by position: patching index 0 is what reddened three gate runs — a test
/// that patched AFTER removing the row met an empty array and panicked there, nowhere near the
/// assertion it was about.
fn patch(home: &Home, id: &str, fields: &[(&str, u64)]) {
    let path = home.join("schedules.json");
    let mut store: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let row = store["schedules"]
        .as_array_mut()
        .expect("a schedules array")
        .iter_mut()
        .find(|row| row["id"] == serde_json::json!(id))
        .unwrap_or_else(|| panic!("no schedule '{id}' in the store"));
    for (field, value) in fields {
        row[*field] = serde_json::json!(value);
    }
    std::fs::write(&path, store.to_string()).unwrap();
}

/// Now, in the epoch milliseconds the store keeps.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// The `maxFires` cap: reported on `add`, listed against the count, and honoured — the cap's own
/// last firing is served, the row is dropped after it, and a later pass fires nothing.
#[test]
fn a_cap_is_reported_listed_and_stops_the_row_on_its_last_fire() {
    let home = home("cap");

    let added = schedule(
        &home,
        serde_json::json!({"action": "add", "prompt": "poll the pipeline", "everyMinutes": 1, "maxFires": 2}),
    );
    assert_eq!(added["status"], "ok", "{added}");
    assert!(
        added["content"].as_str().unwrap().contains("up to 2 times"),
        "the cap must be named back: {added}"
    );
    assert_eq!(added["data"]["max_fires"], 2);
    let id = id_of(&added);

    let listed = schedule(&home, serde_json::json!({"action": "list"}));
    assert!(
        listed["content"].as_str().unwrap().contains("0/2 fired"),
        "the list must show the count against the cap: {listed}"
    );

    // First firing: not the last, so the row stays.
    patch(&home, &id, &[("next_fire_ms", 1)]);
    let (ok, first) = fire(&home);
    assert!(ok, "an idle pass exits 0");
    assert!(first.contains("poll the pipeline"), "{first}");
    assert_eq!(store(&home)["schedules"].as_array().unwrap().len(), 1);

    // Second firing is the cap's last: served, then the row is gone for good.
    patch(&home, &id, &[("next_fire_ms", 1)]);
    let (ok, second) = fire(&home);
    assert!(ok);
    assert!(second.contains("poll the pipeline"), "{second}");
    assert!(
        store(&home)["schedules"].as_array().unwrap().is_empty(),
        "the second firing was the cap's last, so the row is gone"
    );
    let (ok, third) = fire(&home);
    assert!(ok);
    assert_eq!(third.trim(), "", "nothing is left to fire");
}

/// The `expiresInMinutes` expiry: stored as reported, and a row whose next fire is past it is
/// served one last time and then dropped.
#[test]
fn an_expiry_is_stored_and_stops_the_row_at_its_last_fire_inside_it() {
    let home = home("expiry");
    let added = schedule(
        &home,
        serde_json::json!({"action": "add", "prompt": "watch CI", "everyMinutes": 1, "expiresInMinutes": 10}),
    );
    assert_eq!(added["status"], "ok", "{added}");
    assert!(added["content"].as_str().unwrap().contains("expiring"));
    let id = id_of(&added);
    assert_eq!(
        store(&home)["schedules"][0]["expires_at_ms"],
        added["data"]["expires_at_ms"],
        "the add's report and the store must agree on the expiry"
    );

    // Place the expiry in the past and the fire before it: due, but with no next fire inside the
    // window, so this pass is the row's one last turn.
    let at = now();
    patch(
        &home,
        &id,
        &[("next_fire_ms", at - 2), ("expires_at_ms", at - 1)],
    );
    let listed = schedule(&home, serde_json::json!({"action": "list"}));
    assert!(
        listed["content"].as_str().unwrap().contains("expired"),
        "a passed expiry is visible in the list: {listed}"
    );
    let (ok, first) = fire(&home);
    assert!(ok);
    assert!(first.contains("watch CI"), "{first}");
    assert!(
        store(&home)["schedules"].as_array().unwrap().is_empty(),
        "the next fire is past the expiry, so the row stops"
    );
    let (ok, second) = fire(&home);
    assert!(ok);
    assert_eq!(second.trim(), "");
}

/// A one-shot fires exactly once across two passes — the acceptance's "fires once, not twice" at the
/// store seam, with no terminal involved.
#[test]
fn a_one_shot_fires_on_one_pass_only() {
    let home = home("once");
    let added = schedule(
        &home,
        serde_json::json!({"action": "add", "prompt": "look again", "inMinutes": 1}),
    );
    assert_eq!(added["status"], "ok", "{added}");
    assert!(
        added["data"]["max_fires"].is_null(),
        "a one-shot has no cap"
    );

    patch(&home, &id_of(&added), &[("next_fire_ms", 1)]);
    let (ok, first) = fire(&home);
    assert!(ok);
    assert_eq!(first.matches("[schedule s1: once]").count(), 1, "{first}");
    let (ok, second) = fire(&home);
    assert!(ok);
    assert_eq!(second.trim(), "", "a second pass must find nothing");
}

/// A removed row never fires — the cancel half, through the tool that removes it.
#[test]
fn a_removed_row_never_fires() {
    let home = home("cancel");
    let added = schedule(
        &home,
        serde_json::json!({"action": "add", "prompt": "doomed", "inMinutes": 1}),
    );
    assert_eq!(added["status"], "ok", "{added}");
    // Make the row due FIRST — the store patch needs the row to still exist — then remove it.
    let id = id_of(&added);
    patch(&home, &id, &[("next_fire_ms", 1)]);
    let removed = schedule(&home, serde_json::json!({"action": "remove", "id": id}));
    assert_eq!(removed["status"], "ok", "{removed}");
    let (ok, fired) = fire(&home);
    assert!(ok);
    assert_eq!(fired.trim(), "", "a removed row is not fired");
}

/// A cap above the ceiling is a named refusal, and a cap below the floor is raised rather than
/// silently accepted into a one-firing repeat.
#[test]
fn the_cap_bounds_are_enforced() {
    let home = home("bounds");
    let too_high = schedule(
        &home,
        serde_json::json!({"action": "add", "prompt": "p", "everyMinutes": 1, "maxFires": 1000}),
    );
    assert_eq!(too_high["status"], "error", "{too_high}");
    assert!(too_high["content"].as_str().unwrap().contains("96"));

    let raised = schedule(
        &home,
        serde_json::json!({"action": "add", "prompt": "p", "everyMinutes": 1, "maxFires": 1}),
    );
    assert_eq!(raised["data"]["max_fires"], 2, "{raised}");
}

/// #820: a row armed by one session is held by another session's pass and fired by its own — the
/// s1 defect (a schedule armed in a BB84 lane ran in an unrelated one) at the binary seam.
#[test]
fn an_owned_row_is_held_for_another_session_and_fired_for_its_owner() {
    let home = home("owner");

    let added = schedule_as(
        &home,
        Some("x-downloads"),
        serde_json::json!({"action": "add", "prompt": "check the download", "everyMinutes": 1}),
    );
    assert_eq!(added["status"], "ok", "{added}");
    assert_eq!(added["data"]["owner"], "x-downloads", "{added}");
    let id = id_of(&added);

    // Readable in the record: the owner is durable, not a call-local detail.
    assert_eq!(store(&home)["schedules"][0]["owner_session"], "x-downloads");
    let listed = schedule(&home, serde_json::json!({"action": "list"}));
    assert!(
        listed["content"].as_str().unwrap().contains("owner"),
        "the list names the owner: {listed}"
    );

    // A different session sees it due and leaves it alone; it stays stored and still due.
    patch(&home, &id, &[("next_fire_ms", 1)]);
    let (ok, other) = fire_as(&home, Some("some-other-lane"));
    assert!(ok);
    assert!(
        other.contains("held for another session"),
        "the non-owner reports it as held: {other}"
    );
    assert!(
        !other.contains("check the download]"),
        "and does not run it: {other}"
    );
    assert_eq!(store(&home)["schedules"].as_array().unwrap().len(), 1);

    // Its own session fires it, with no further patching — held, not consumed or rescheduled.
    let (ok, mine) = fire_as(&home, Some("x-downloads"));
    assert!(ok);
    assert!(mine.contains("check the download"), "{mine}");
}
