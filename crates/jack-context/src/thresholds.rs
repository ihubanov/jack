//! Token accounting and thresholds (spec §5.1).
//!
//! All numbers are derived from the model's **context window**:
//!
//! - a **summary reserve** of [`SUMMARY_RESERVE`] is withheld for the summary the compactor will
//!   produce;
//! - **effective window** = `context_window − min(model_max_output, SUMMARY_RESERVE)`, **clamped
//!   non-negative** — the clamp is load-bearing: an unclamped negative would make the threshold
//!   trip forever;
//! - **auto-compaction threshold** = `effective − AUTO_COMPACT_BUFFER`;
//! - **warning** and **error** are each `threshold − 20_000`; because [`WARNING_BUFFER`] and
//!   [`ERROR_BUFFER`] are **equal**, the error band never fires independently of the warning band.
//!   This is reproduced **as specified**, not "fixed" — giving the error band a smaller buffer
//!   would change when the user sees it, and the spec names the equality as known behaviour;
//! - **hard blocking limit** = `effective − BLOCKING_BUFFER`;
//! - **percent remaining** = `round((threshold − usage) / threshold × 100)`, **floored at 0**.
//!
//! The window ceiling, the threshold (as a percentage of the effective window), and the blocking
//! limit are each overridable via [`Overrides`] for tuning.

/// The summary reserve withheld for the compactor's summary (spec §5.1).
pub const SUMMARY_RESERVE: i64 = 20_000;

/// Distance below the effective window at which auto-compaction is triggered (spec §5.1).
pub const AUTO_COMPACT_BUFFER: i64 = 13_000;

/// Distance below the threshold at which the **warning** band fires (spec §5.1).
pub const WARNING_BUFFER: i64 = 20_000;

/// Distance below the threshold at which the **error** band fires. Equal to [`WARNING_BUFFER`] by
/// design — the two bands coincide (spec §5.1); do not "fix" this.
pub const ERROR_BUFFER: i64 = 20_000;

/// Distance below the effective window at which requests are refused until compaction (spec §5.1).
pub const BLOCKING_BUFFER: i64 = 3_000;

/// Optional tuning knobs (spec §5.1: "each overridable for tuning").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Overrides {
    /// Cap the context window from above before deriving anything.
    pub window_ceiling: Option<i64>,
    /// Express the auto-compaction threshold as a **percentage of the effective window**
    /// (`0..=100`), replacing the absolute `effective − 13_000`.
    pub threshold_percent: Option<u32>,
    /// Replace the derived hard blocking limit outright.
    pub blocking_limit: Option<i64>,
}

/// The derived thresholds for one model's context window (spec §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    /// The model's raw context window.
    pub context_window: i64,
    /// The model's raw maximum output tokens.
    pub model_max_output: i64,
    /// `context_window − min(model_max_output, SUMMARY_RESERVE)`, clamped non-negative.
    pub effective_window: i64,
    /// The auto-compaction threshold.
    pub auto_compact_threshold: i64,
    /// Usage at or above which the warning band fires.
    pub warning_at: i64,
    /// Usage at or above which the error band fires (equal to [`Self::warning_at`] by design).
    pub error_at: i64,
    /// Usage at or above which the request is refused until compaction.
    pub blocking_limit: i64,
}

impl Thresholds {
    /// Derive the thresholds for a model with no overrides.
    #[must_use]
    pub fn new(context_window: i64, model_max_output: i64) -> Self {
        Self::with_overrides(context_window, model_max_output, Overrides::default())
    }

    /// Derive the thresholds with [`Overrides`] applied.
    #[must_use]
    pub fn with_overrides(
        context_window: i64,
        model_max_output: i64,
        overrides: Overrides,
    ) -> Self {
        let window = match overrides.window_ceiling {
            Some(ceiling) => context_window.min(ceiling),
            None => context_window,
        };
        // The summary reserve, capped by what the model could actually emit.
        let reserve = model_max_output.min(SUMMARY_RESERVE);
        // LOAD-BEARING CLAMP: a negative effective window would make the threshold trip forever.
        let effective_window = (window - reserve).max(0);
        let auto_compact_threshold = match overrides.threshold_percent {
            Some(pct) => (effective_window * i64::from(pct) + 50) / 100,
            None => effective_window - AUTO_COMPACT_BUFFER,
        };
        let blocking_limit = match overrides.blocking_limit {
            Some(limit) => limit,
            None => effective_window - BLOCKING_BUFFER,
        };
        Self {
            context_window,
            model_max_output,
            effective_window,
            auto_compact_threshold,
            warning_at: auto_compact_threshold - WARNING_BUFFER,
            error_at: auto_compact_threshold - ERROR_BUFFER,
            blocking_limit,
        }
    }

    /// Whether auto-compaction should fire at `usage`.
    #[must_use]
    pub fn should_auto_compact(&self, usage: i64) -> bool {
        usage >= self.auto_compact_threshold
    }

    /// Whether the warning band is active at `usage`.
    #[must_use]
    pub fn is_warning(&self, usage: i64) -> bool {
        usage >= self.warning_at
    }

    /// Whether the error band is active at `usage`.
    #[must_use]
    pub fn is_error(&self, usage: i64) -> bool {
        usage >= self.error_at
    }

    /// Whether `usage` is at or above the hard blocking limit.
    #[must_use]
    pub fn is_blocking(&self, usage: i64) -> bool {
        usage >= self.blocking_limit
    }

    /// The percent-remaining the user is shown, floored at 0.
    #[must_use]
    pub fn percent_remaining(&self, usage: i64) -> i64 {
        let threshold = self.auto_compact_threshold;
        if threshold <= 0 {
            return 0;
        }
        let pct = ((threshold - usage) as f64 / threshold as f64 * 100.0).round() as i64;
        pct.max(0)
    }

    /// Jack's **own-voice refusal** for the §5.1 hard blocking limit.
    ///
    /// This is the one thing standing between the user and an unexplained dead session once
    /// virtualized requests are on (the virtualization is fail-open, so a recall miss hands the
    /// gateway a full transcript — the floor beneath it is what stops the turn dying at the
    /// prompt limit). It must **name the situation and what the user can do**; it is **not** a
    /// panic, **not** a silent truncation, and **not** a bare provider error.
    #[must_use]
    pub fn blocking_refusal(&self, usage: i64) -> String {
        format!(
            "Context window is full: this session reached the blocking limit (~{usage} of \
             {effective} tokens used; the limit is {limit}). Jack will not send another request, \
             because it would exceed the model's prompt limit. Start a new conversation to keep \
             working — this session's history is kept.",
            usage = usage,
            effective = self.effective_window,
            limit = self.blocking_limit,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A representative large window (200k window, 64k max output).
    fn big() -> Thresholds {
        Thresholds::new(200_000, 64_000)
    }

    #[test]
    fn derived_values_for_a_known_window() {
        let t = big();
        assert_eq!(t.effective_window, 180_000); // 200k - min(64k, 20k)
        assert_eq!(t.auto_compact_threshold, 167_000); // 180k - 13k
        assert_eq!(t.warning_at, 147_000); // 167k - 20k
        assert_eq!(t.error_at, 147_000);
        assert_eq!(t.blocking_limit, 177_000); // 180k - 3k
    }

    #[test]
    fn the_max_output_reserve_is_capped_by_the_summary_reserve() {
        // A model whose max output is SMALLER than the reserve uses its own max output.
        let t = Thresholds::new(200_000, 8_000);
        assert_eq!(t.effective_window, 192_000); // 200k - 8k
    }

    #[test]
    fn effective_window_is_clamped_non_negative() {
        // Load-bearing: window smaller than the reserve must clamp to 0, NOT go negative.
        assert_eq!(Thresholds::new(10_000, 64_000).effective_window, 0);
        assert_eq!(Thresholds::new(0, 64_000).effective_window, 0);
        assert_eq!(Thresholds::new(-5, 64_000).effective_window, 0);
    }

    #[test]
    fn every_threshold_boundary_is_asserted_at_one_below_and_one_above() {
        let t = big();

        // auto-compaction
        assert!(!t.should_auto_compact(t.auto_compact_threshold - 1));
        assert!(t.should_auto_compact(t.auto_compact_threshold));
        assert!(t.should_auto_compact(t.auto_compact_threshold + 1));

        // warning
        assert!(!t.is_warning(t.warning_at - 1));
        assert!(t.is_warning(t.warning_at));
        assert!(t.is_warning(t.warning_at + 1));

        // error
        assert!(!t.is_error(t.error_at - 1));
        assert!(t.is_error(t.error_at));
        assert!(t.is_error(t.error_at + 1));

        // hard blocking
        assert!(!t.is_blocking(t.blocking_limit - 1));
        assert!(t.is_blocking(t.blocking_limit));
        assert!(t.is_blocking(t.blocking_limit + 1));
    }

    #[test]
    fn the_warning_and_error_bands_coincide_by_design() {
        // Spec §5.1: equal buffers -> the error band never fires independently. Reproduced.
        assert_eq!(WARNING_BUFFER, ERROR_BUFFER);
        let t = big();
        assert_eq!(t.warning_at, t.error_at);
        for usage in [0, 100_000, t.warning_at - 1, t.warning_at, t.warning_at + 1] {
            assert_eq!(t.is_warning(usage), t.is_error(usage));
        }
    }

    #[test]
    fn percent_remaining_is_floored_at_zero() {
        let t = big();
        assert_eq!(t.percent_remaining(0), 100);
        assert_eq!(t.percent_remaining(t.auto_compact_threshold / 2), 50);
        assert_eq!(t.percent_remaining(t.auto_compact_threshold), 0);
        // Above the threshold would be negative; floored to 0.
        assert_eq!(t.percent_remaining(t.auto_compact_threshold + 1), 0);
        assert_eq!(t.percent_remaining(t.auto_compact_threshold * 2), 0);
    }

    #[test]
    fn overrides_tune_window_threshold_and_blocking_limit() {
        let t = Thresholds::with_overrides(
            200_000,
            64_000,
            Overrides {
                window_ceiling: Some(100_000),
                threshold_percent: Some(90),
                blocking_limit: Some(95_000),
            },
        );
        // effective = min(200k, ceiling 100k) - min(64k, 20k) = 80_000
        assert_eq!(t.effective_window, 80_000);
        // threshold = 90% of 80_000
        assert_eq!(t.auto_compact_threshold, 72_000);
        assert_eq!(t.blocking_limit, 95_000); // explicit
    }

    #[test]
    fn blocking_refusal_is_jacks_own_voice_and_names_an_action() {
        let t = big();
        let msg = t.blocking_refusal(t.blocking_limit);

        // Names the situation, not a bare provider error.
        assert!(msg.contains("blocking limit"), "must name the limit: {msg}");
        assert!(
            msg.contains(&t.blocking_limit.to_string()),
            "must name the number: {msg}"
        );
        // Names what the user can do.
        assert!(
            msg.to_lowercase().contains("new conversation"),
            "must name an action: {msg}"
        );
        // It is Jack's voice — not a panic, not a silent truncation, not a bare provider string.
        let lower = msg.to_lowercase();
        assert!(!lower.contains("panic"), "must not panic: {msg}");
        assert!(
            !lower.starts_with("error:"),
            "not a bare provider error: {msg}"
        );
        // Build the forbidden host from parts: this test guards the emitted-vendor-name gate, and
        // a literal here would itself trip that gate (same idiom as jack-provider/src/wire.rs).
        let vendor_host = concat!("api.an", "thropic.com");
        assert!(
            !msg.contains(vendor_host) && !msg.contains("prompt too long"),
            "must not surface the provider's wording: {msg}"
        );
    }
}
