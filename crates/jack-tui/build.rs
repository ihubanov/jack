//! Build script for `jack-tui` (#687): forward the BUILD STAMP to the compiled crate.
//!
//! `jack --version` and the `stream-json` init frame must name the build they came from.
//!
//! WHY A BUILD SCRIPT rather than `option_env!` alone: cargo does **not** include `option_env!`
//! values in its fingerprint, so a cached `target/` would happily keep an EARLIER commit's stamp on
//! a binary built from a later tree — a confident WRONG sha, which is the one outcome the issue
//! forbids. `rerun-if-env-changed` is what makes the cache correct; `cargo:rustc-env` is what hands
//! the value to `env!`/`option_env!` in this crate.
//!
//! Each name is forwarded ONLY when it is set and non-empty. An absent one stays absent, so the
//! crate reads `None` and reports `unknown` instead of a fabricated value.

use std::env;

/// The three names the stamp is made of. Kept in one place so the `rerun-if-env-changed` set and
/// the forwarded set can never drift apart.
const VARS: [&str; 3] = ["JACK_BUILD_COMMIT", "JACK_BUILD_DATE", "JACK_BUILD_DIRTY"];

fn main() {
    for name in VARS {
        println!("cargo:rerun-if-env-changed={name}");
        if let Ok(value) = env::var(name) {
            let value = value.trim();
            if !value.is_empty() {
                println!("cargo:rustc-env={name}={value}");
            }
        }
    }
}
