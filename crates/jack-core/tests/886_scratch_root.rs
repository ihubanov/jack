//! #886: the session scratch root must not be tmpfs by default.
//!
//! A 4.4 GB `mktemp` file from one Bash child was charged to the lane's cgroup as shmem and the
//! 5 GB cap OOM-killed the session. The scratch root is chosen by
//! [`jack_core::scratch::scratch_root_with`]; these cases pin its decision order, with the probes
//! injected so no case depends on what the machine running the tests has mounted.

use std::path::{Path, PathBuf};

use jack_core::scratch::{on_tmpfs_mount, scratch_root_candidates_with};

/// A probe reporting a fixed set of tmpfs paths.
fn tmpfs_only(paths: &'static [&'static str]) -> impl Fn(&Path) -> bool {
    move |p| paths.iter().any(|t| p == Path::new(t))
}

fn exists_always() -> impl Fn(&Path) -> bool {
    |_| true
}

fn cache() -> Option<PathBuf> {
    Some(PathBuf::from("/home/u/.cache"))
}

/// The resolved root for one injected environment.
///
/// #905's port made `scratch_root_with` the one-argument production entry point, so the injected
/// probes go through the candidate builder instead. Taking the FIRST candidate is faithful rather
/// than a shortcut: the resolver skips a candidate only when its `jack-<uid>` is a symlink or a
/// proven foreign owner, and none of those directories exist under the paths these cases use, so the
/// first candidate is always the one the resolver would pick.
fn resolve_root(
    temp_dir: Option<PathBuf>,
    override_root: Option<PathBuf>,
    is_tmpfs: impl Fn(&Path) -> bool,
    exists: impl Fn(&Path) -> bool,
    cache_home: Option<PathBuf>,
) -> PathBuf {
    scratch_root_candidates_with(temp_dir, override_root, is_tmpfs, exists, cache_home)
        .first()
        .cloned()
        .expect("the candidate list is never empty")
}

/// The failure of #886 itself: a tmpfs temp dir must not become the scratch root.
#[test]
fn a_tmpfs_temp_dir_is_not_used_as_the_scratch_root() {
    let root = resolve_root(
        Some(PathBuf::from("/tmp")),
        None,
        tmpfs_only(&["/tmp", "/var/tmp"]),
        exists_always(),
        cache(),
    );
    assert!(
        !root.starts_with("/tmp"),
        "a tmpfs /tmp must not carry the scratch tree, got {}",
        root.display()
    );
    // Every candidate that exists here is tmpfs, so the disk-backed cache home is the answer.
    assert_eq!(root, Path::new("/home/u/.cache/jack/scratch"));
}

/// A temp dir that is already on disk keeps the pre-#886 behaviour, byte for byte.
#[test]
fn an_on_disk_temp_dir_is_kept() {
    let root = resolve_root(
        Some(PathBuf::from("/var/tmp")),
        None,
        tmpfs_only(&["/tmp"]),
        exists_always(),
        cache(),
    );
    assert_eq!(root, Path::new("/var/tmp"));
}

/// `/tmp` is used on a host where it is not tmpfs — the rule is about the mount, not the name.
#[test]
fn slash_tmp_is_used_when_it_is_not_tmpfs() {
    let root = resolve_root(
        Some(PathBuf::from("/tmp")),
        None,
        tmpfs_only(&[]),
        exists_always(),
        cache(),
    );
    assert_eq!(root, Path::new("/tmp"));
}

/// A tmpfs temp dir with `/var/tmp` available on disk: `/var/tmp` wins over the cache home, because
/// it is the conventional temporary directory and needs no new tree in the operator's home.
#[test]
fn an_on_disk_var_tmp_is_preferred_over_the_cache_home() {
    let root = resolve_root(
        Some(PathBuf::from("/tmp")),
        None,
        tmpfs_only(&["/tmp"]),
        exists_always(),
        cache(),
    );
    assert_eq!(root, Path::new("/var/tmp"));
}

/// With both `/var/tmp` and the cache home absent, the tmpfs temp dir is the fallback — a RAM
/// scratch beats no scratch.
#[test]
fn a_tmpfs_temp_dir_is_the_last_resort() {
    let root = resolve_root(
        Some(PathBuf::from("/tmp")),
        None,
        tmpfs_only(&["/tmp"]),
        |p| p != Path::new("/var/tmp"),
        None,
    );
    assert_eq!(root, Path::new("/tmp"));
}

/// An operator override is honoured as given, and on a tmpfs temp dir it is the only candidate
/// consulted.
#[test]
fn an_explicit_root_override_wins() {
    let root = resolve_root(
        Some(PathBuf::from("/tmp")),
        Some(PathBuf::from("/srv/jack-scratch")),
        tmpfs_only(&["/tmp", "/var/tmp"]),
        exists_always(),
        cache(),
    );
    assert_eq!(root, Path::new("/srv/jack-scratch"));
}

/// A relative override is refused rather than resolved against the test's cwd, so the scratch root
/// is always absolute.
#[test]
fn a_relative_override_is_ignored() {
    let root = resolve_root(
        Some(PathBuf::from("/tmp")),
        Some(PathBuf::from("relative/scratch")),
        tmpfs_only(&["/tmp"]),
        exists_always(),
        cache(),
    );
    assert_eq!(
        root,
        Path::new("/var/tmp"),
        "a relative override must not be used; got {}",
        root.display()
    );
}

/// The layout below the root is unchanged by #886: `<root>/jack-<uid>/s/<leaf>`, so the socket
/// shortening in `resolve` and the `jack gc` walk-up keep working against a new root.
#[test]
fn the_layout_below_the_root_is_unchanged() {
    let root = Path::new("/var/tmp");
    let dir = jack_core::scratch::resolve(root, "1000", Path::new("/w/project"), "sess-1");
    assert!(dir.starts_with("/var/tmp/jack-1000/s"));
    assert_eq!(dir.components().count(), 6);
}

/// The real probe, over genuine mounts: `/dev/shm` is tmpfs on every Linux host that has one, and
/// `/` is disk. Without this every injected case could pass while the probe itself was inert.
#[test]
fn the_real_probe_identifies_a_genuine_tmpfs() {
    let shm = Path::new("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    assert!(on_tmpfs_mount(shm), "/dev/shm must read as tmpfs");
    assert!(!on_tmpfs_mount(Path::new("/")), "/ must not read as tmpfs");
    // And with the REAL probe, a genuine tmpfs temp dir is refused.
    let root = resolve_root(
        Some(shm.to_path_buf()),
        None,
        on_tmpfs_mount,
        Path::exists,
        cache(),
    );
    assert!(
        !on_tmpfs_mount(&root),
        "the scratch root must land off tmpfs, got {}",
        root.display()
    );
}
