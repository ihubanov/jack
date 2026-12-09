//! #822: the **reasoning-effort vocabulary** the target model actually reads.
//!
//! Jack's own ladder (`low`/`medium`/`high`/`max`) is a neutral level. How that level reaches a
//! model is **not** neutral, and the three shapes in play here are not interchangeable:
//!
//! - **DeepSeek** goes through the chat template, which reads a NUMBER (`Reasoning Effort: N`), and
//!   `low` is **25**. A level with no measured number emits nothing rather than inventing one.
//! - **Qwen** goes through the very same chat-template key but validates it as an enum — the
//!   rejected trial's backend answered `unsupported reasoning_effort value: 25, expected one of
//!   ('xhigh', 'high', 'low', 'off')`. So the value is the enum NAME, and Jack's `max` is the wire's
//!   `xhigh`.
//! - **OpenAI-style** models take the **top-level** `reasoning_effort` with OpenAI's own enum
//!   (`low`/`medium`/`high`, plus `minimal`/`none`), and on that shape the top-level field is the
//!   only one they read.
//!
//! The family is derived from the **request's model id**, never from a global: one session may
//! switch models (`/model`), and a value translated for one must never follow another. An
//! unrecognised model answers [`EffortWire::DeepSeek`], which is exactly today's behaviour, so a
//! model this table has never heard of cannot regress.
//!
//! Nothing here is a capability table in the #702 sense: it is a *shape* decision made before the
//! first request, and #702's learned remap still rides on top of it. When the two disagree the
//! backend's own 400 always wins — see [`refusal`] and `Agent::effort_repair`.

/// The effort vocabulary a target model reads (#822).
///
/// Derived from the model id by [`family_for`]; the value decides both *which field* an effort
/// rides and *which tokens* are legal in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffortWire {
    /// The DeepSeek chat template: a NUMERIC `chat_template_kwargs.reasoning_effort`, `low` = 25.
    ///
    /// Also the answer for every model this table does not recognise, so unknown models keep the
    /// behaviour that shipped before #822.
    DeepSeek,
    /// The Qwen chat template: an enum `chat_template_kwargs.reasoning_effort`.
    Qwen,
    /// An OpenAI-style model: the TOP-LEVEL `reasoning_effort`, with OpenAI's enum.
    OpenAi,
}

/// The numeric chat-template values measured for [`EffortWire::DeepSeek`].
///
/// `low` is the one rung with a measurement (`Reasoning Effort: 25` cut completion tokens 496 ->
/// 355, #640). The template renders `Reasoning Effort: N` as a percent, so the remaining rungs are
/// its own linear ladder — a value here is always something the template reads, unlike the level
/// NAME, which it would print verbatim.
const DEEPSEEK_NUMERIC: &[(&str, &str)] = &[
    ("low", "25"),
    ("medium", "50"),
    ("high", "75"),
    ("max", "100"),
];

/// Which vocabulary `model` reads (#822).
///
/// Matched case-insensitively on the id the request actually carries. The order matters: `deepseek`
/// is checked first because a routed id can name both (a gateway alias such as
/// `deepseek-r1@qwen`), and the numeric shape is the one an unknown id also gets, so that arm
/// cannot be widened by accident.
#[must_use]
pub fn family_for(model: &str) -> EffortWire {
    let model = model.to_ascii_lowercase();
    if model.contains("deepseek") {
        EffortWire::DeepSeek
    } else if model.contains("qwen") {
        EffortWire::Qwen
    } else if model.contains("gpt")
        || model.contains("openai")
        || model.starts_with("o1")
        || model.starts_with("o3")
        || model.starts_with("o4")
    {
        EffortWire::OpenAi
    } else {
        EffortWire::DeepSeek
    }
}

/// The token that states `level` on `wire`, or `None` when that family cannot express the level.
///
/// This is the single translation: a wire calls it on whatever level it is about to send and emits
/// nothing when it answers `None`, so an inexpressible level is never guessed at. A value already
/// native to the family (a numeric `"25"`, an enum name) comes back unchanged, which is what lets
/// a remap learned from the backend's own 400 pass straight through.
#[must_use]
pub fn translated(level: &str, wire: EffortWire) -> Option<String> {
    let lower = level.trim().to_ascii_lowercase();
    // #822: a NUMBER is first read back to the level it stands for, so a value that arrived in one
    // family's spelling can be re-spelled for another — the run-wide override `25` must not reach
    // Qwen as `25`. A number this table has not measured stays as it is, and only DeepSeek, whose
    // own template reads numbers, will then accept it.
    let canonical = match DEEPSEEK_NUMERIC
        .iter()
        .find(|(_, number)| **number == lower)
    {
        Some((name, _)) => (*name).to_string(),
        None => lower.clone(),
    };
    match wire {
        EffortWire::DeepSeek => {
            if let Some((_, number)) = DEEPSEEK_NUMERIC
                .iter()
                .find(|(name, _)| **name == canonical)
            {
                return Some((*number).to_string());
            }
            // A number the backend itself named is already in this family's spelling.
            is_number(&canonical).then(|| canonical.clone())
        }
        EffortWire::Qwen => Some(
            match canonical.as_str() {
                "low" => "low",
                "medium" => "medium",
                "high" => "high",
                "max" | "xhigh" => "xhigh",
                "off" | "none" => "off",
                _ => return None,
            }
            .to_string(),
        ),
        EffortWire::OpenAi => Some(
            match canonical.as_str() {
                "low" => "low",
                "medium" => "medium",
                "high" | "max" | "xhigh" => "high",
                "off" | "none" => "none",
                "minimal" => "minimal",
                _ => return None,
            }
            .to_string(),
        ),
    }
}

/// A non-empty run of ASCII digits.
fn is_number(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// What one wire call should do with the effort hint (#822).
///
/// Three states, because the encoders need all three: nothing to state, a level to state in Jack's
/// vocabulary (translated for the target), and a level the BACKEND itself named, which must go out
/// verbatim rather than being translated a second time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hint<'a> {
    /// The level to state, or `None` for none.
    pub level: Option<&'a str>,
    /// `level` is already in the target's own vocabulary — emit it as it stands.
    pub native: bool,
    /// Drop every effort hint for this call, the `#808` override included. The one-shot repair
    /// after a `400` sets this when the backend named no accepted value to translate into.
    pub suppress: bool,
}

impl<'a> Hint<'a> {
    /// State `level` in Jack's vocabulary, translated for the target.
    #[must_use]
    pub const fn level(level: &'a str) -> Self {
        Self {
            level: Some(level),
            native: false,
            suppress: false,
        }
    }

    /// State `level` verbatim: the backend named it, so it is already acceptable.
    #[must_use]
    pub const fn native(level: &'a str) -> Self {
        Self {
            level: Some(level),
            native: true,
            suppress: false,
        }
    }

    /// State nothing at all.
    #[must_use]
    pub const fn suppressed() -> Self {
        Self {
            level: None,
            native: false,
            suppress: true,
        }
    }

    /// The hint to send when `self` states a level and `over` is the run-wide override (#808), which
    /// always wins. The override is Jack's own vocabulary, so the winner is never native.
    ///
    /// A **suppressed** hint stays suppressed: the one-shot repair exists because a value the target
    /// rejected may be the override itself, so re-sending it would repeat the failure.
    #[must_use]
    pub fn or_override(self, over: Option<&'a str>) -> Self {
        match over {
            Some(level) if self.level.is_some() => Self::level(level),
            _ => self,
        }
    }

    /// The token to emit on `wire`, or `None` when there is nothing to emit.
    ///
    /// A native level is returned as stated; anything else is translated, and a level the family
    /// cannot express answers `None` so the field is dropped rather than filled with a guess.
    #[must_use]
    pub fn token(self, wire: EffortWire) -> Option<String> {
        let level = self.level?;
        if self.native || self.suppress {
            return Some(level.trim().to_ascii_lowercase());
        }
        translated(level, wire)
    }
}

/// The neutral level a value stands for, whoever spelled it: a measured numeric value (`25`) reads
/// back as its level (`low`), a level name comes back trimmed and lowercased, and anything else is
/// `None`.
///
/// This is what lets one family's spelling be re-expressed in another's (#822): the run-wide
/// override may arrive as a DeepSeek number and still has to reach a Qwen target as `low`.
#[must_use]
pub fn canonical_level(value: &str) -> Option<&'static str> {
    let lower = value.trim().to_ascii_lowercase();
    if let Some((name, _)) = DEEPSEEK_NUMERIC
        .iter()
        .find(|(_, number)| **number == lower)
    {
        return Some(name);
    }
    match lower.as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "max" | "xhigh" => Some("max"),
        "off" | "none" => Some("off"),
        "minimal" => Some("minimal"),
        _ => None,
    }
}

/// A level name stated for the Messages wire (`output_config.effort`), which reads a NAME and never
/// a number — so a numeric override (`25`) must come back as `low` rather than reach the wire as a
/// number it would reject.
#[must_use]
pub fn messages_level(value: &str) -> Option<String> {
    canonical_level(value).map(str::to_string)
}

/// Whether `value` is a token `wire` accepts **as stated** — no translation applied.
///
/// Used on the way OUT where the value is already family-native, and by the 400 handler to tell a
/// level the target can express from one it cannot. A level NAME that merely *translates* into the
/// family (say `low` for DeepSeek) is not "supported": sending it verbatim is what fails.
#[must_use]
pub fn is_supported(value: &str, wire: EffortWire) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    match wire {
        EffortWire::DeepSeek => is_number(&lower),
        EffortWire::Qwen => matches!(lower.as_str(), "low" | "medium" | "high" | "xhigh" | "off"),
        EffortWire::OpenAi => matches!(
            lower.as_str(),
            "low" | "medium" | "high" | "minimal" | "none"
        ),
    }
}

/// The one-line debug report for a level dropped because the target cannot express it.
///
/// Named here rather than at each call site so the encoders word it identically.
#[must_use]
pub fn drop_line(model: &str, value: &str, wire: EffortWire) -> String {
    format!(
        "effort: dropping reasoning_effort=`{value}` for model={model} ({} has no such value)",
        family_name(wire)
    )
}

/// The family's name, for log lines.
#[must_use]
pub const fn family_name(wire: EffortWire) -> &'static str {
    match wire {
        EffortWire::DeepSeek => "deepseek-family",
        EffortWire::Qwen => "qwen-family",
        EffortWire::OpenAi => "openai-family",
    }
}

/// A 400 that names an unsupported **value**, as far as Jack can parse one out of the sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The message names a parameter and the value it refused, e.g. `unsupported reasoning_effort
    /// value: 25`. `param` is what the backend called the field.
    Value {
        /// The parameter name the backend used (`reasoning_effort`, `output_config.effort`).
        param: String,
        /// The offending value, verbatim.
        value: String,
    },
    /// No parameter/value pair, but the sentence still states an effort set — the #702 shape,
    /// which `jack_core::effort` maps into.
    Message,
}

/// The params a value rejection may name, most specific first.
const VALUE_PARAMS: [&str; 3] = [
    "chat_template_kwargs.reasoning_effort",
    "output_config.effort",
    "reasoning_effort",
];

/// Parse a `400` body for an unsupported **parameter value** (#822).
///
/// Deliberately narrow: the sentence must be a value rejection (a `400`/`BadRequest` marker) AND
/// either name a parameter with its offending value after it, or state an effort set. An ordinary
/// schema or prompt rejection states neither and comes back `None`, so the transient classifier is
/// never widened by this.
#[must_use]
pub fn refusal(message: &str) -> Option<Refused> {
    let lower = message.to_ascii_lowercase();
    let is_bad_request = lower.contains("400")
        || lower.contains("badrequest")
        || lower.contains("invalid value")
        || lower.contains("unsupported");
    if !is_bad_request {
        return None;
    }
    // `<param> [value] <sep> <value>`: the separators are the backends' own wordings.
    for param in VALUE_PARAMS {
        let Some(at) = lower.find(param) else {
            continue;
        };
        let rest = lower[at + param.len()..].trim_start_matches([':', ' ', '=', '`', '\'']);
        let rest = match rest.strip_prefix("value") {
            Some(after) => after.trim_start_matches([':', ' ', '=', '`', '\'']),
            None => rest,
        };
        // The value ends at the first character that cannot be part of one.
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
            .unwrap_or(rest.len());
        let value = rest[..end].trim_matches(['`', '\'', '"']);
        if !value.is_empty() {
            return Some(Refused::Value {
                param: (*param).to_string(),
                value: value.to_string(),
            });
        }
    }
    // The #702 shape: an effort set stated, with no parameter/value pair in front of it.
    let states_set = ["supported", "allowed", "must be one of", "expected one of"]
        .iter()
        .any(|cue| lower.contains(cue));
    if states_set {
        return Some(Refused::Message);
    }
    None
}

/// Whether `param` names a reasoning-effort field, so a value rejection on it is Jack's business.
#[must_use]
pub fn is_effort_param(param: &str) -> bool {
    param.to_ascii_lowercase().contains("effort")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The backend sentence from the incident, verbatim, in the gateway's framing.
    const QWEN_400: &str = "provider: provider protocol error: provider error in a success body: \
                            unsupported reasoning_effort value: 25, expected one of ('xhigh', \
                            'high', 'low', 'off'); type: BadRequestError; code: 400";

    #[test]
    fn the_family_comes_from_the_model_id() {
        assert_eq!(family_for("Qwen4-35B-A3B-uncensored"), EffortWire::Qwen);
        assert_eq!(family_for("qwen3.8-flash-next"), EffortWire::Qwen);
        assert_eq!(
            family_for("nvidia/DeepSeek-V4.1-Flash-NVFP4"),
            EffortWire::DeepSeek
        );
        assert_eq!(family_for("gpt-5.1"), EffortWire::OpenAi);
        assert_eq!(family_for("o3-mini"), EffortWire::OpenAi);
        // An id nobody taught the table keeps today's numeric behaviour rather than changing shape.
        assert_eq!(family_for("llama-4-70b"), EffortWire::DeepSeek);
        assert_eq!(family_for("local-model"), EffortWire::DeepSeek);
        // A routed alias naming both families resolves to the numeric one.
        assert_eq!(family_for("deepseek-r1@qwen"), EffortWire::DeepSeek);
    }

    #[test]
    fn each_family_translates_into_its_own_vocabulary() {
        // Qwen: the enum name, `max` as the wire's own top rung.
        assert_eq!(translated("low", EffortWire::Qwen).as_deref(), Some("low"));
        assert_eq!(
            translated("max", EffortWire::Qwen).as_deref(),
            Some("xhigh")
        );
        assert_eq!(
            translated("xhigh", EffortWire::Qwen).as_deref(),
            Some("xhigh")
        );
        assert_eq!(translated("off", EffortWire::Qwen).as_deref(), Some("off"));
        // DeepSeek: every rung is its own percent ladder, and a number stays a number.
        assert_eq!(
            translated("low", EffortWire::DeepSeek).as_deref(),
            Some("25")
        );
        assert_eq!(
            translated("medium", EffortWire::DeepSeek).as_deref(),
            Some("50")
        );
        assert_eq!(
            translated("high", EffortWire::DeepSeek).as_deref(),
            Some("75")
        );
        assert_eq!(
            translated("max", EffortWire::DeepSeek).as_deref(),
            Some("100")
        );
        assert_eq!(
            translated("25", EffortWire::DeepSeek).as_deref(),
            Some("25")
        );
        // A number is still this family's own spelling even off the ladder…
        assert_eq!(translated("7", EffortWire::DeepSeek).as_deref(), Some("7"));
        // …but a level NAME with no number on the ladder cannot be stated.
        assert_eq!(translated("ultra", EffortWire::DeepSeek), None);
        // OpenAI: the top-level enum, its own top and off rungs.
        assert_eq!(
            translated("max", EffortWire::OpenAi).as_deref(),
            Some("high")
        );
        assert_eq!(
            translated("off", EffortWire::OpenAi).as_deref(),
            Some("none")
        );
        assert_eq!(
            translated("minimal", EffortWire::OpenAi).as_deref(),
            Some("minimal")
        );
    }

    #[test]
    fn supported_is_per_family_and_never_the_other_familys_string() {
        // The whole defect in one line: 25 is fine for DeepSeek and wrong for Qwen and OpenAI.
        assert!(is_supported("25", EffortWire::DeepSeek));
        assert!(!is_supported("25", EffortWire::Qwen));
        // `75` is a DeepSeek rung and no other family's: OpenAI's own SET is not a number either.
        assert!(is_supported("75", EffortWire::DeepSeek));
        assert!(!is_supported("75", EffortWire::Qwen));
        assert!(!is_supported("75", EffortWire::OpenAi));
        // And a level NAME is wrong for DeepSeek even though it translates into one.
        assert!(!is_supported("low", EffortWire::DeepSeek));
        assert!(is_supported("low", EffortWire::Qwen));
        assert!(is_supported("xhigh", EffortWire::Qwen));
        assert!(!is_supported("minimal", EffortWire::Qwen));
        assert!(is_supported("minimal", EffortWire::OpenAi));
        assert!(!is_supported("off", EffortWire::OpenAi));
    }

    #[test]
    fn the_incident_400_parses_to_the_offending_value() {
        assert_eq!(
            refusal(QWEN_400),
            Some(Refused::Value {
                param: "reasoning_effort".into(),
                value: "25".into(),
            })
        );
    }

    #[test]
    fn an_unrelated_400_parses_to_nothing() {
        // A prompt/schema rejection states no parameter value and no effort set.
        assert_eq!(
            refusal("HTTP 400: invalid tool schema: items must be an object"),
            None
        );
        // A transport symptom that never carried a status (or the word "unsupported") is not this.
        assert_eq!(refusal("connection reset by peer"), None);
    }

    #[test]
    fn the_702_message_shape_is_still_recognised() {
        let message = "HTTP 400: Unexpected reasoning effort `high`. Supported effort levels: \
                       xhigh, medium, low";
        assert_eq!(refusal(message), Some(Refused::Message));
    }
}
