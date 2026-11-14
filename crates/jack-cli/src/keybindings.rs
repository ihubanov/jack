//! User keybinding overrides merged over the pinned defaults (**T-49**).
//!
//! The binding table itself lives in `jack_tui::keymap` ([`jack_tui::Keymap`]); this module only
//! reads the user's `keybindings` object out of Jack's layered settings and applies it. The schema
//! is deliberately **three**-sided — a **context** (`composer`, `dialog` or `pointer`) and an
//! **action** — because dialog keys, composer keys and pointer events are different actions even
//! when they share a name (`Esc` cancels a dialog *and* interrupts a turn; `press` is a pointer
//! kind and an action):
//!
//! ```json
//! {
//!   "keybindings": {
//!     "composer": { "cycle-mode": "ctrl+g", "exit-if-empty": "ctrl+x" },
//!     "dialog":   { "confirm": "ctrl+y", "explain": null },
//!     "pointer":  { "scroll-up": "press" }
//!   }
//! }
//! ```
//!
//! A `null` binding removes every key for that action. Precedence follows
//! `docs/spec/config/config-resolution.md`: **local → project → user**, first layer that names an
//! action decides it. Unknown contexts/actions/keys are reported on stderr and skipped — the
//! session still starts with the pinned default for that action (fail-open, the same posture the
//! session-facts reader takes; `--dump-config` remains the strict diagnostic path).

use jack_tui::Keymap;

/// Which binding row a `keybindings.<context>.*` entry addresses.
///
/// A `pointer` row cannot share the composer/dialog path: it is keyed by a **pointer kind** rather
/// than a [`jack_tui::Key`], deliberately, so a keyboard chord cannot forge a click (#289/T-48).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Context {
    Composer,
    Dialog,
    Pointer,
}

impl Context {
    /// The context named by a settings layer, or `None` with the caller responsible for warning.
    fn parse(name: &str) -> Option<Self> {
        match name {
            "composer" => Some(Self::Composer),
            "dialog" => Some(Self::Dialog),
            "pointer" => Some(Self::Pointer),
            _ => None,
        }
    }

    /// The spelling the user writes in `settings.json`. Warnings keep that spelling rather than
    /// the variant's `Debug` name, so a message points at the key the human actually typed.
    fn name(self) -> &'static str {
        match self {
            Self::Composer => "composer",
            Self::Dialog => "dialog",
            Self::Pointer => "pointer",
        }
    }
}

/// Resolve the session's key table: the pinned defaults with the user's overrides merged over
/// them. Read errors and malformed entries never abort the launch.
#[must_use]
pub fn resolve(layers: &jack_config::SettingsLayers) -> Keymap {
    let mut keymap = Keymap::defaults();
    let mut decided: std::collections::HashSet<(Context, String)> =
        std::collections::HashSet::new();
    for path in [&layers.local, &layers.project, &layers.user] {
        let value = match jack_config::read_layer(path) {
            Ok(Some(value)) => value,
            Ok(None) => continue,
            Err(err) => {
                eprintln!(
                    "warning: cannot read keybindings from {}: {err}",
                    path.display()
                );
                continue;
            }
        };
        for warning in apply(&mut keymap, &value, &mut decided) {
            eprintln!("warning: {warning}");
        }
    }
    keymap
}

/// Apply one settings layer's `keybindings` object. `decided` carries the actions a
/// higher-precedence layer already settled, so a lower layer cannot override them.
fn apply(
    keymap: &mut Keymap,
    value: &serde_json::Value,
    decided: &mut std::collections::HashSet<(Context, String)>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let Some(table) = value.get("keybindings") else {
        return warnings;
    };
    let Some(table) = table.as_object() else {
        warnings.push("keybindings must be an object".to_string());
        return warnings;
    };
    for (context, entries) in table {
        let Some(context) = Context::parse(context) else {
            warnings.push(format!(
                "keybindings: unknown context `{context}` (expected `composer`, `dialog` or `pointer`)"
            ));
            continue;
        };
        let Some(entries) = entries.as_object() else {
            warnings.push(format!("keybindings.{} must be an object", context.name()));
            continue;
        };
        for (action, binding) in entries {
            if !decided.insert((context, action.clone())) {
                continue; // a higher-precedence layer already decided this action
            }
            let key = match binding {
                serde_json::Value::String(text) => Some(text.as_str()),
                serde_json::Value::Null => None,
                other => {
                    warnings.push(format!(
                        "keybindings.{}.{action}: expected a key string or null, got {other}",
                        context.name()
                    ));
                    continue;
                }
            };
            let outcome = match context {
                Context::Composer => keymap.apply_composer_override(action, key),
                Context::Dialog => keymap.apply_dialog_override(action, key),
                Context::Pointer => keymap.apply_pointer_override(action, key),
            };
            if let Err(err) = outcome {
                warnings.push(format!("keybindings.{}.{action}: {err}", context.name()));
            }
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decided() -> std::collections::HashSet<(Context, String)> {
        std::collections::HashSet::new()
    }

    /// T-49: a composer override moves the action's key and leaves the other defaults alone.
    #[test]
    fn composer_override_is_merged_over_the_defaults() {
        let mut keymap = Keymap::defaults();
        let value = serde_json::json!({
            "keybindings": { "composer": { "cycle-mode": "ctrl+g" } }
        });
        let warnings = apply(&mut keymap, &value, &mut decided());
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        let ctrl_g = jack_tui::Key::parse("ctrl+g").expect("ctrl+g");
        assert_eq!(
            keymap.composer(ctrl_g),
            Some(jack_tui::ComposerKey::CycleMode)
        );
        assert_eq!(
            keymap.composer(jack_tui::Key::CTRL_D),
            Some(jack_tui::ComposerKey::ExitIfEmpty)
        );
        assert_eq!(keymap.composer(jack_tui::Key::SHIFT_TAB), None);
    }

    /// T-49: `null` unbinds; that action then has no hint.
    #[test]
    fn null_unbinds_the_action() {
        let mut keymap = Keymap::defaults();
        let value = serde_json::json!({ "keybindings": { "composer": { "exit-if-empty": null } } });
        apply(&mut keymap, &value, &mut decided());
        assert_eq!(keymap.composer(jack_tui::Key::CTRL_D), None);
        assert!(!keymap.composer_hints().contains("^D exit"));
    }

    /// T-49: the first layer to name an action wins (local → project → user); an action the local
    /// layer does not mention still comes from a lower layer.
    #[test]
    fn the_first_layer_to_name_an_action_wins() {
        let mut keymap = Keymap::defaults();
        let mut decided = decided();
        let local = serde_json::json!({
            "keybindings": { "composer": { "cycle-mode": "ctrl+g" } }
        });
        let user = serde_json::json!({
            "keybindings": { "composer": { "cycle-mode": "ctrl+h", "interrupt": "ctrl+i" } }
        });
        apply(&mut keymap, &local, &mut decided);
        apply(&mut keymap, &user, &mut decided);
        let ctrl_g = jack_tui::Key::parse("ctrl+g").expect("ctrl+g");
        let ctrl_h = jack_tui::Key::parse("ctrl+h").expect("ctrl+h");
        let ctrl_i = jack_tui::Key::parse("ctrl+i").expect("ctrl+i");
        assert_eq!(
            keymap.composer(ctrl_g),
            Some(jack_tui::ComposerKey::CycleMode)
        );
        assert_eq!(keymap.composer(ctrl_h), None);
        assert_eq!(
            keymap.composer(ctrl_i),
            Some(jack_tui::ComposerKey::Interrupt)
        );
    }

    /// T-49: dialog actions have their own context, and bad input is warned about — never a
    /// silent no-op and never a panic.
    #[test]
    fn dialog_overrides_and_bad_entries_are_reported() {
        let mut keymap = Keymap::defaults();
        let value = serde_json::json!({
            "keybindings": {
                "dialog": { "confirm": "ctrl+y" },
                "composer": { "fly": "ctrl+g", "cycle-mode": "f13" },
                "teleport": { "confirm": "enter" }
            }
        });
        let warnings = apply(&mut keymap, &value, &mut decided());
        let ctrl_y = jack_tui::Key::parse("ctrl+y").expect("ctrl+y");
        assert_eq!(keymap.dialog(ctrl_y), Some(jack_tui::DialogKey::Confirm));
        assert_eq!(warnings.len(), 3, "warnings: {warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("fly")));
        assert!(warnings.iter().any(|w| w.contains("f13")));
        assert!(warnings.iter().any(|w| w.contains("teleport")));
    }

    /// T-48: the pointer row is settable from `settings.json`, which it was not before — the table
    /// had `apply_pointer_override` but no context read it. A pointer action is keyed by a
    /// [`jack_tui::PointerKind`], not a `Key`, so it needs its own context rather than the
    /// composer path.
    #[test]
    fn pointer_overrides_reach_the_pointer_table() {
        let mut keymap = Keymap::defaults();
        let value = serde_json::json!({
            "keybindings": { "pointer": { "scroll-up": "press" } }
        });
        let warnings = apply(&mut keymap, &value, &mut decided());
        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(
            keymap.pointer(jack_tui::PointerKind::Press),
            Some(jack_tui::PointerAction::ScrollUp),
            "`scroll-up` moved onto the press kind"
        );
        // The old kind no longer resolves to it — one kind per action, the same rule the keys keep.
        assert_eq!(keymap.pointer(jack_tui::PointerKind::ScrollUp), None);
    }

    /// T-48: `null` unbinds a pointer action, and a bad kind is reported rather than swallowed.
    #[test]
    fn pointer_overrides_report_bad_input() {
        let mut keymap = Keymap::defaults();
        let value = serde_json::json!({
            "keybindings": { "pointer": { "release": null, "scroll-down": "click" } }
        });
        let warnings = apply(&mut keymap, &value, &mut decided());
        assert_eq!(keymap.pointer(jack_tui::PointerKind::Release), None);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        assert!(
            warnings[0].contains("click"),
            "the warning names the offending kind: {warnings:?}"
        );
    }
}
