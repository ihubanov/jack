//! The CUDA JIT cache Jack points every `llama-server` it launches at (#506).
//!
//! The shipped `libggml-cuda.so` embeds SASS only for some architectures; a compute-5.0 card
//! (the operator's MX130) has only `sm_50` PTX, so the driver JIT-compiles the kernel set on
//! module load. The supervisor's probe measured **144.8 s** from spawn to `/health==200` with an
//! EMPTY dedicated cache and **9.8 s** on the second start — a warm cache is inside Ollama's
//! hard-coded 30 s discovery watchdog, a true first-ever cold is not.
//!
//! The cache must therefore be (a) persistent across Jack processes and node restarts, and (b)
//! shared by the two consumers that load the same kernel set: SAGE's managed Ollama (the judge)
//! and Jack's own reranker engine. One directory under Jack's config home is that shared cache;
//! both spawn paths set [`CUDA_CACHE_PATH_ENV`] and [`CUDA_CACHE_MAXSIZE_ENV`].
//!
//! An operator's own value always wins: the pair is only supplied when the corresponding process
//! variable is absent, so setting either one is the documented way to redirect or disable it.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The directory name under the config home (`<config home>/cuda-cache`, e.g. `~/.jack/cuda-cache`).
pub const CUDA_CACHE_DIR: &str = "cuda-cache";

/// The CUDA driver's compute-cache directory variable.
pub const CUDA_CACHE_PATH_ENV: &str = "CUDA_CACHE_PATH";

/// The CUDA driver's compute-cache size cap variable (bytes).
pub const CUDA_CACHE_MAXSIZE_ENV: &str = "CUDA_CACHE_MAXSIZE";

/// 4 GiB, the cap the supervisor's probe used. The JIT cache for one `libggml-cuda` filled only
/// ~32 MB in that probe; the generous cap keeps eviction away from the working set without
/// changing anything on a disk that has room.
pub const CUDA_CACHE_MAXSIZE: &str = "4294967296";

/// `<config home>/cuda-cache`.
#[must_use]
pub fn cache_dir_under(config_home: &Path) -> PathBuf {
    config_home.join(CUDA_CACHE_DIR)
}

/// Resolve the cache directory **purely** — the testable core of [`cuda_cache_dir`].
///
/// An explicit `JACK_CONFIG_DIR` IS the config home and needs no `$HOME` to resolve (#377);
/// `$HOME` is only the fallback, resolved by the one `jack_config` rule (#153).
#[must_use]
pub fn cuda_cache_dir_from(dir: Option<&str>, home: Option<&Path>) -> Option<PathBuf> {
    match dir.map(str::trim).filter(|d| !d.is_empty()) {
        Some(dir) => Some(cache_dir_under(Path::new(dir))),
        None => home.map(|home| cache_dir_under(&jack_config::resolve_config_home(None, home))),
    }
}

/// The shared cache directory from the process environment.
///
/// `None` when neither `JACK_CONFIG_DIR` nor a home directory is resolvable; the engine then keeps
/// the driver's default cache. The name is read through `jack_config`'s single chain, not a second
/// literal.
#[must_use]
pub fn cuda_cache_dir() -> Option<PathBuf> {
    let dir = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS);
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    cuda_cache_dir_from(dir.as_deref(), home.as_deref())
}

/// Best-effort: create the cache directory so the driver has a place to write.
///
/// One level only: the config home itself is the product's (created by the session/node paths),
/// so a unit test whose `HOME` has no `.jack` does not mint one. A failure is not fatal — the
/// variable still points where required and the driver falls back to its default if unusable.
/// Returns whether the directory exists after the attempt.
pub fn ensure_cache_dir(dir: &Path) -> bool {
    match std::fs::create_dir(dir) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => dir.is_dir(),
        Err(_) => false,
    }
}

/// Apply the cache pair to a spawn command.
///
/// `dir` is the resolved shared directory; `maxsize_override`/`path_override` are the operator's
/// own process values. A present override is left untouched (the child inherits it); the other
/// half is still supplied. Split from the process read so the policy is a unit test rather than a
/// race on the harness's environment.
pub fn apply_cuda_cache_env(
    cmd: &mut Command,
    dir: Option<&Path>,
    maxsize_override: Option<&OsStr>,
    path_override: Option<&OsStr>,
) {
    if maxsize_override.is_none() {
        cmd.env(CUDA_CACHE_MAXSIZE_ENV, CUDA_CACHE_MAXSIZE);
    }
    if let Some(dir) = dir.filter(|_| path_override.is_none()) {
        cmd.env(CUDA_CACHE_PATH_ENV, dir);
    }
}

/// Apply the cache pair, reading the operator's overrides from this process.
///
/// The one place the two override names are read, so both spawn paths (the node and Jack's own
/// reranker engine) follow the same precedence.
pub fn apply_cuda_cache_env_from_process(cmd: &mut Command, dir: Option<&Path>) {
    let maxsize = std::env::var_os(CUDA_CACHE_MAXSIZE_ENV);
    let path = std::env::var_os(CUDA_CACHE_PATH_ENV);
    apply_cuda_cache_env(cmd, dir, maxsize.as_deref(), path.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn env_of(cmd: &Command, key: &str) -> Option<OsString> {
        cmd.get_envs().find_map(|(k, v)| {
            if k == key {
                v.map(OsStr::to_os_string)
            } else {
                None
            }
        })
    }

    /// The path is the single config-home rule, not a second `$HOME` guess.
    #[test]
    fn the_cache_dir_follows_the_config_home_rule() {
        assert_eq!(
            cuda_cache_dir_from(Some("/scratch/cfg"), None),
            Some(PathBuf::from("/scratch/cfg/cuda-cache")),
            "an explicit JACK_CONFIG_DIR is the config home and needs no $HOME"
        );
        assert_eq!(
            cuda_cache_dir_from(None, Some(Path::new("/home/u"))),
            Some(PathBuf::from("/home/u/.jack/cuda-cache"))
        );
        assert_eq!(
            cuda_cache_dir_from(Some("   "), Some(Path::new("/home/u"))),
            Some(PathBuf::from("/home/u/.jack/cuda-cache")),
            "whitespace is not a config dir; the fallback home applies"
        );
        assert_eq!(
            cuda_cache_dir_from(None, None),
            None,
            "without a home there is no path to supply; the driver's default stands"
        );
        assert_eq!(
            cache_dir_under(Path::new("/cfg")),
            PathBuf::from("/cfg/cuda-cache")
        );
    }

    /// The pair the supervisor's probe used: 4 GiB and one shared directory.
    #[test]
    fn the_cache_pair_carries_the_measured_values() {
        let mut cmd = Command::new("/nonexistent/llama-server");
        apply_cuda_cache_env(
            &mut cmd,
            Some(Path::new("/home/u/.jack/cuda-cache")),
            None,
            None,
        );
        assert_eq!(
            env_of(&cmd, CUDA_CACHE_MAXSIZE_ENV).as_deref(),
            Some(OsStr::new(CUDA_CACHE_MAXSIZE))
        );
        assert_eq!(CUDA_CACHE_MAXSIZE, "4294967296");
        assert_eq!(
            env_of(&cmd, CUDA_CACHE_PATH_ENV).as_deref(),
            Some(OsStr::new("/home/u/.jack/cuda-cache"))
        );
        assert_eq!(CUDA_CACHE_PATH_ENV, "CUDA_CACHE_PATH");
        assert_eq!(CUDA_CACHE_MAXSIZE_ENV, "CUDA_CACHE_MAXSIZE");
    }

    /// The spawn path creates the cache directory one level under an existing config home; it
    /// never mints the config home itself (a unit test's bare `HOME` stays untouched).
    #[test]
    fn the_cache_dir_is_created_under_an_existing_config_home_only() {
        let parent = std::env::temp_dir().join(format!("jack-cuda-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&parent);
        let dir = parent.join(CUDA_CACHE_DIR);
        assert!(
            !ensure_cache_dir(&dir),
            "an absent config home must not be created by the cache helper"
        );
        std::fs::create_dir_all(&parent).expect("scratch config home");
        assert!(ensure_cache_dir(&dir), "the cache dir is created under it");
        assert!(ensure_cache_dir(&dir), "a second call is a no-op");
        let _ = std::fs::remove_dir_all(&parent);
    }

    /// An operator's existing value is respected; the other half is still supplied, so a half
    /// override does not disable the shared cache.
    #[test]
    fn an_operators_value_wins_over_the_default() {
        let mut both = Command::new("/nonexistent/llama-server");
        apply_cuda_cache_env(
            &mut both,
            Some(Path::new("/home/u/.jack/cuda-cache")),
            Some(OsStr::new("1048576")),
            Some(OsStr::new("/opt/op-cache")),
        );
        assert!(
            env_of(&both, CUDA_CACHE_MAXSIZE_ENV).is_none(),
            "an explicit CUDA_CACHE_MAXSIZE must not be overridden"
        );
        assert!(
            env_of(&both, CUDA_CACHE_PATH_ENV).is_none(),
            "an explicit CUDA_CACHE_PATH must not be overridden"
        );

        let mut size_only = Command::new("/nonexistent/llama-server");
        apply_cuda_cache_env(
            &mut size_only,
            Some(Path::new("/home/u/.jack/cuda-cache")),
            Some(OsStr::new("1048576")),
            None,
        );
        assert!(env_of(&size_only, CUDA_CACHE_MAXSIZE_ENV).is_none());
        assert_eq!(
            env_of(&size_only, CUDA_CACHE_PATH_ENV).as_deref(),
            Some(OsStr::new("/home/u/.jack/cuda-cache")),
            "the un-overridden half is still shared by both consumers"
        );
    }
}
