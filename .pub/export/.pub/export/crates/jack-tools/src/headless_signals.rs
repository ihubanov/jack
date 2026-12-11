//! The headless tells a page can see (#555), and the verdict on them.
//!
//! This lives apart from `browser_display` **because it is pure data with no browser in it**: the
//! display module starts an Xvfb, which a build with no HTTP client has no caller for, while this
//! check is the thing the operator's ruling actually asserts. Keeping it ungated means the verdict
//! and its tests run in every build, including the default one.
//!
//! It is also the single field list shared with the Python instrument: a check that exists twice
//! with two field lists drifts, and the one that drifts silently is the one that stops catching a
//! regression.

/// The headless tells, as a page sees them — the values the live check asserts on.
///
/// Kept as data so the Rust test and the Python instrument assert the same set: a check that exists
/// in two places with two field lists drifts, and the one that drifts silently is the one that
/// stops catching a regression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadlessSignals {
    /// `navigator.webdriver`. Headless Chromium says `true` unless automation flags are stripped.
    pub webdriver: bool,
    /// The `HeadlessChrome` token in the user agent, if present.
    pub user_agent_headless: bool,
    /// `navigator.plugins.length`. Headless reports 0.
    pub plugins: u32,
    /// `navigator.languages.length`. Headless reports 0.
    pub languages: u32,
    /// The reported outer window size.
    pub outer_width: u32,
    pub outer_height: u32,
}

impl HeadlessSignals {
    /// The 800x600 default headless reports when no viewport was asked for.
    const HEADLESS_DEFAULT: (u32, u32) = (800, 600);

    /// Every tell a headless browser shows, as a list of `(problem)` strings — empty means clean.
    ///
    /// Ordered by how strongly each one identifies headless, so the first reported reason is the
    /// most useful one.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.webdriver {
            problems.push("navigator.webdriver is true".to_string());
        }
        if self.user_agent_headless {
            problems.push("the user agent contains HeadlessChrome".to_string());
        }
        if self.plugins == 0 {
            problems.push("navigator.plugins is empty".to_string());
        }
        if self.languages == 0 {
            problems.push("navigator.languages is empty".to_string());
        }
        if self.outer_width == 0 || self.outer_height == 0 {
            problems.push("the window reports no size".to_string());
        } else if (self.outer_width, self.outer_height) == Self::HEADLESS_DEFAULT {
            problems.push(format!(
                "the window is the {}x{} headless default",
                Self::HEADLESS_DEFAULT.0,
                Self::HEADLESS_DEFAULT.1
            ));
        }
        problems
    }

    /// The failure text when the browser shows headless tells.
    ///
    /// Named per signal, because "the browser looked headless" is not actionable while "plugins is
    /// empty" points straight at what to fix.
    #[must_use]
    pub fn failure(&self) -> Option<String> {
        let problems = self.problems();
        (!problems.is_empty()).then(|| {
            format!(
                "WebSearch: the browser is detectable as headless, so this search was abandoned \
                 rather than sent as a bot: {}. Jack runs a real headed browser behind a private \
                 display and never spoofs headers, so this normally means the display or the \
                 browser launch is wrong — not that the page is at fault.",
                problems.join("; ")
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_headed_browser_has_no_problems() {
        let clean = HeadlessSignals {
            webdriver: false,
            user_agent_headless: false,
            plugins: 5,
            languages: 2,
            outer_width: 1920,
            outer_height: 1080,
        };
        assert!(clean.problems().is_empty());
        assert_eq!(clean.problems(), Vec::<String>::new());
        assert!(clean.failure().is_none());
    }

    #[test]
    fn every_headless_tell_is_caught_and_named() {
        // Each case differs from a clean browser in exactly one field, so a passing test cannot
        // hide a signal the check forgot.
        let cases = [
            (
                "navigator.webdriver",
                HeadlessSignals {
                    webdriver: true,
                    ..clean_browser()
                },
                "webdriver",
            ),
            (
                "HeadlessChrome",
                HeadlessSignals {
                    user_agent_headless: true,
                    ..clean_browser()
                },
                "HeadlessChrome",
            ),
            (
                "plugins",
                HeadlessSignals {
                    plugins: 0,
                    ..clean_browser()
                },
                "plugins",
            ),
            (
                "languages",
                HeadlessSignals {
                    languages: 0,
                    ..clean_browser()
                },
                "languages",
            ),
            (
                "no size",
                HeadlessSignals {
                    outer_width: 0,
                    ..clean_browser()
                },
                "no size",
            ),
            (
                "the headless default size",
                HeadlessSignals {
                    outer_width: 800,
                    outer_height: 600,
                    ..clean_browser()
                },
                "headless default",
            ),
        ];
        for (what, signals, expected) in cases {
            let problems = signals.problems();
            assert!(!problems.is_empty(), "{what} was not caught: {signals:?}");
            assert!(
                problems.iter().any(|p| p.contains(expected)),
                "{what} must be named as `{expected}`: {problems:?}"
            );
            let failure = signals.failure().expect("a tell must produce a failure");
            assert!(
                failure.contains("abandoned"),
                "the search is refused: {failure}"
            );
            assert!(failure.contains("never spoofs"), "{failure}");
        }
    }

    #[test]
    fn a_headed_window_at_the_operator_s_own_size_is_not_mistaken_for_headless() {
        // A real monitor can legitimately be any size; only the specific 800x600 headless default
        // and a zero size are tells. 1024x768 is a real desktop mode and must pass.
        let signals = HeadlessSignals {
            outer_width: 1024,
            outer_height: 768,
            ..clean_browser()
        };
        assert!(signals.problems().is_empty(), "{:?}", signals.problems());
    }

    fn clean_browser() -> HeadlessSignals {
        HeadlessSignals {
            webdriver: false,
            user_agent_headless: false,
            plugins: 5,
            languages: 2,
            outer_width: 1920,
            outer_height: 1080,
        }
    }
}
