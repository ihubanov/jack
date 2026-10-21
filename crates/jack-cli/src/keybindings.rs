//! User keybinding overrides merged over the pinned defaults (**T-49**).
//!
//! The binding table itself lives in `jack_tui::keymap` ([`jack_tui::Keymap`]); this module only
//! reads the user's `keybindings` object out of Jack's layered settings and applies it. The schema
//! is deliberately two-sided — a **context** (`composer` or `dialog`) and an **action** — because
//! dialog keys and composer keys are different actions even when they share a key name (`Esc`
//! cancels a dialog *and* interrupts a turn):
//!
//! ```json
//! {
//!   "keybindings": {
//!     "composer": { "cycle-mode": "ctrl+g", "exit-if-empty": "ctrl+x" },
//!     "dialog":   { "confirm": "ctrl+y", "explain": null }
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

/// Resolve the session's key table: the pinned defaults with the user's overrides merged over
/// them. Read errors and malformed entries never abort the launch.
#[must_use]
pub fn resolve(layers: &jack_config::SettingsLayers) -> Keymap {
    let mut keymap = Keymap::defaults();
    let mut decided: std::collections::HashSet<(bool, String)> = std::collections::HashSet::new();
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
    decided: &mut std::collections::HashSet<(bool, String)>,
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
        let is_dialog = match context.as_str() {
            "composer" => false,
            "dialog" => true,
            other => {
                warnings.push(format!(
                    "keybindings: unknown context `{other}` (expected `composer` or `dialog`)"
                ));
                continue;
            }
        };
        let Some(entries) = entries.as_object() else {
            warnings.push(format!("keybindings.{context} must be an object"));
            continue;
        };
        for (action, binding) in entries {
            if !decided.insert((is_dialog, action.clone())) {
                continue; // a higher-precedence layer already decided this action
            }
            let key = match binding {
                serde_json::Value::String(text) => Some(text.as_str()),
                serde_json::Value::Null => None,
                other => {
                    warnings.push(format!(
                        "keybindings.{context}.{action}: expected a key string or null, got {other}"
                    ));
                    continue;
                }
            };
            let outcome = if is_dialog {
                keymap.apply_dialog_override(action, key)
            } else {
                keymap.apply_composer_override(action, key)
            };
            if let Err(err) = outcome {
                warnings.push(format!("keybindings.{context}.{action}: {err}"));
            }
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decided() -> std::collections::HashSet<(bool, String)> {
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
}
