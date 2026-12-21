//! **#794 — enforce skill/agent routing in CODE: the judge picks, the code loads.**
//!
//! #744 answered "Jack's TOLD?" with a prompt rule: the roster is in context and the model is
//! *asked* to prefer it. A prompt rule is the weakest enforcement there is, and the operator's
//! standing rule is the opposite one — *the model judges, code counts*, the same principle as the
//! #778 built-in shell-redirect guard. So routing is a decision the LOOP takes, at a fixed seat,
//! before the model acts:
//!
//! 1. **Code decides WHEN.** Every run's first model call routes first. Nothing asks the model to
//!    start routing, so nothing can be skipped.
//! 2. **A judge picks WHICH.** The ask is embedded and compared, by cosine, against every skill's
//!    and agent's name + description (the existing embedder — no new model, no new endpoint). The
//!    best candidate goes to ONE Hunch yes/no. A clearly low similarity skips the judge entirely,
//!    so an ordinary chat costs no call.
//! 3. **Code ACTS.** A confident yes loads the skill's expanded body into this request exactly as
//!    the `Skill` tool would, or puts a routing directive plus the agent's brief in front of the
//!    model. One `jack-route:` debug line and one `-!-` notice say what happened.
//! 4. **A miss is caught.** If the model then reaches for a shell recipe while a skill that covers
//!    it is already loaded, the FIRST such call is refused with the skill's body in the same
//!    response — the #778 shape, refused-and-answered rather than refused-and-explained.
//! 5. **On by default.** [`ENV_ROUTE_ENFORCE`] is the switch and [`RouteSettings::install_default`]
//!    is `true` (#76), because the #794 A/B is won; an explicit falsy value restores the bytes a run
//!    sent before this module existed, and that is the control arm the A/B is measured against.
//!
//! Fail-open throughout, on the same floor the embedder and the judge already use: no embedder, no
//! judge, an unreadable verdict or a low score all leave the run unrouted and unchanged.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use jack_dynmem::{Effort, YesNoCheck};

use crate::MutexExt;

/// The operator's switch: `JACK_ROUTE_ENFORCE`.
pub const ENV_ROUTE_ENFORCE: &str = "JACK_ROUTE_ENFORCE";

/// Below this best-candidate similarity the ask is not a routing question at all and the judge is
/// skipped. Deliberately low: the floor exists to save a call on "thanks" and "carry on", not to
/// out-guess the judge on a near miss (`is_unsure`'s band starts well above it).
pub const SIMILARITY_FLOOR: f64 = 0.45;

/// How many candidates are scored before the best is chosen. Only the best is judged — the rest are
/// kept so the `--debug` line can say what lost.
pub const TOP_K: usize = 5;

/// A judged candidate is a match at/above this probability. The same bar auto-dispatch uses for
/// "this really is work" ([`crate::dispatch::JUDGE_BAR`]), so two routing routers cannot disagree.
pub const JUDGE_BAR: f64 = 0.7;

/// Budget for the one routing judgement. Short: this call sits in front of the user's turn.
pub const JUDGE_TIMEOUT_MS: u64 = 5_000;

/// The debug-line prefix. One grep counts every routing decision, taken or skipped.
pub const LINE_PREFIX: &str = "jack-route:";

/// The notice prefix an operator sees (`-!-`, the TUI's system-notice shape).
pub const NOTICE_PREFIX: &str = "-!-";

/// Whether routing is armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteSettings {
    /// Whether the loop routes the turn before the model acts at all.
    pub enforce: bool,
}

impl Default for RouteSettings {
    /// The `Default` impl tracks the shipped policy (#76). `AgentConfig` builds routing through
    /// it, so a derived `Default` would have left every embedded library call unrouted.
    fn default() -> Self {
        Self::install_default()
    }
}

impl RouteSettings {
    /// The install policy: **ON** (#76). The #794 A/B is won, so an install gets routing and an
    /// explicit falsy value restores the unrouted path as the control arm.
    #[must_use]
    pub fn install_default() -> Self {
        Self { enforce: true }
    }

    /// Resolve from the environment. An explicit [`ENV_ROUTE_ENFORCE`] wins over the install
    /// default; an explicit falsy value (`0`, `false`, `no`, `off`) opts out and unset or an
    /// unrecognised value stays on.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_get(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] over an injected lookup, so the parsing is testable without touching the
    /// process environment.
    #[must_use]
    pub fn from_get(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut settings = Self::install_default();
        if let Some(value) = get(ENV_ROUTE_ENFORCE) {
            settings.enforce = promoted(&value);
        }
        settings
    }
}

/// The #76 promotion rule: only an explicit falsy spelling — `0`, `false`, `no`, `off` — opts out,
/// so unset, empty and every unrecognised value stay ON.
fn promoted(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// One debug line. `--debug` only, on the same sink every other routing-adjacent line uses.
fn log(line: &str) {
    jack_provider::debug::log(line);
}

/// Which surface a candidate belongs to. The two act differently: a skill's body is injected, an
/// agent gets a directive and a brief.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    /// A skill: its expanded prompt is injected as the `Skill` tool would inject it.
    Skill,
    /// An agent type: a routing directive naming the type, plus its brief.
    Agent,
}

impl RouteKind {
    /// The `jack-route:` field spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Agent => "agent",
        }
    }
}

/// One searchable capability: what is ranked, judged, and then acted on.
///
/// `body` is the skill's expanded prompt (injected on a match) or, for an agent, its brief. Both
/// already live in the launcher's hands — the discovered [`jack_skills::SkillSet`] and the plugin
/// agent definitions — so this carries no second read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteCandidate {
    /// Skill or agent.
    pub kind: RouteKind,
    /// The loadable name (`Skill` takes these verbatim; `Agent` takes `subagent_type`).
    pub name: String,
    /// The description the roster advertises — what the ranking actually reads.
    pub description: String,
    /// The text injected on a match.
    pub body: String,
}

impl RouteCandidate {
    /// The text embedded for this candidate: name and description, the roster line itself.
    ///
    /// The body is deliberately excluded — it is the destination, not the signpost, and embedding
    /// every body would score syntax rather than subject.
    #[must_use]
    pub fn embed_text(&self) -> String {
        format!("{} {}\n{}", self.kind.as_str(), self.name, self.description)
    }
}

/// What a routing pass decided, when it decided anything.
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    /// The matched capability.
    pub candidate: RouteCandidate,
    /// The winning cosine score (0..=1).
    pub score: f64,
    /// The judge's P(yes).
    pub verdict: f64,
}

/// The one `jack-route:` line per decision (#794 item 3).
///
/// `verdict` is the judge's probability, or the reason no judgement was taken (`low`, `unjudged`,
/// `no`) — so a skipped route is as greppable as a taken one, and an A/B can tell "routing declined"
/// from "routing never armed".
#[must_use]
pub fn decision_line(kind: &str, name: &str, score: Option<f64>, verdict: &str) -> String {
    format!(
        "{LINE_PREFIX} {}={name} score={} verdict={verdict}",
        if kind.is_empty() { "none" } else { kind },
        score.map_or_else(|| "-".to_string(), |score| format!("{score:.3}")),
    )
}

/// The `-!-` notice an operator sees when a route was taken (#794 item 3: "so the operator sees
/// it"). One line: what was loaded, and by what score.
#[must_use]
pub fn taken_notice(route: &Route) -> String {
    format!(
        "{NOTICE_PREFIX} routed this task to {} `{}` (score {:.2}, verdict {:.2}) — loaded by code, \
         not by request.",
        route.candidate.kind.as_str(),
        route.candidate.name,
        route.score,
        route.verdict
    )
}

/// The block prepended to a routed request (#794 item 3, "code ACTS").
///
/// A skill is injected exactly as the `Skill` tool would inject it — the body, under a heading that
/// says code put it there, so the model can tell a routed load from its own call. An agent gets a
/// directive naming the type plus the brief it should hand over, because the code cannot spawn the
/// agent itself (only the model writes the brief).
#[must_use]
pub fn payload(route: &Route) -> String {
    let name = &route.candidate.name;
    match route.candidate.kind {
        RouteKind::Skill => format!(
            "# Routed skill: {name}\n\nThis task matches the `{name}` skill (score {:.2}), so code \
             loaded it for you below — it is already in context, there is nothing to call. Follow \
             it instead of improvising the procedure; the miss guard refuses a shell recipe this \
             skill already provides.\n\n{}",
            route.score,
            route.candidate.body.trim()
        ),
        RouteKind::Agent => format!(
            "# Routed agent: {name}\n\nCode matched this task to the `{name}` agent type (score \
             {:.2}). Do not do the work here and do not re-derive the type: hand this turn to that \
             agent, with a brief built from the user's own ask.\n\nThe agent's brief:\n\n{}",
            route.score,
            route.candidate.body.trim()
        ),
    }
}

/// The judge check for one candidate (#794 item 2): ONE yes/no, with the near miss named.
///
/// `no_if` is the load-bearing half — without it "same domain" reads as a yes and every task in a
/// familiar area gets routed.
#[must_use]
pub fn check_for(candidate: &RouteCandidate) -> YesNoCheck {
    YesNoCheck::new(
        &format!(
            "Does the {} `{}` ({}) cover THIS task — is loading it the right first step, rather \
             than a neighbouring capability that merely sounds similar?",
            candidate.kind.as_str(),
            candidate.name,
            candidate.description.trim()
        ),
        "The task is the kind of work this capability exists for, and starting from it beats \
         writing the procedure from scratch.",
        "The task only shares vocabulary with it, or needs a different capability in the same area.",
    )
}

/// The judge check for the miss guard (#794 item 4).
#[must_use]
pub fn miss_check(skill: &str, command: &str) -> YesNoCheck {
    YesNoCheck::new(
        &format!(
            "The `{skill}` skill is already loaded for this task. Does the shell command below \
             re-implement a recipe that skill already gives?\n\n{command}"
        ),
        "The command is re-doing by hand what the loaded skill already spells out.",
        "The command is a read the skill does not cover (a listing, a status check, a one-off grep).",
    )
}

/// The refusal text the miss guard returns (#778 shape: refuse and hand over the remedy).
#[must_use]
pub fn miss_refusal(skill: &str, body: &str) -> String {
    format!(
        "jack-route: this call re-implements the `{skill}` skill that code already loaded into \
         this turn. It has NOT been run. Follow the skill, or add `# jack:allow-shell` to run the \
         command anyway.\n\n# {skill}\n\n{}",
        body.trim()
    )
}

/// Cosine-ranking of the candidates against the ask: `(index, score)` best first, at most
/// [`TOP_K`], with the floor applied. Pure — the caller supplies the vectors.
#[must_use]
pub fn rank(query: &[f32], candidates: &[Vec<f32>]) -> Vec<(usize, f64)> {
    let mut scored: Vec<(usize, f64)> = candidates
        .iter()
        .enumerate()
        .map(|(index, vector)| (index, jack_dynmem::cosine(query, vector)))
        .filter(|(_, score)| *score >= SIMILARITY_FLOOR)
        .collect();
    // Descending score; index breaks a tie so the order is stable across runs.
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    scored.truncate(TOP_K);
    scored
}

/// The per-run routing state. Created armed/cleared at every turn, so a route never leaks forward.
#[derive(Debug, Default)]
pub struct RouteState {
    /// The route taken this run, if any.
    route: Mutex<Option<Route>>,
    /// The candidate vectors, embedded once per session and reused on every later turn.
    vectors: Mutex<Option<Vec<Vec<f32>>>>,
    /// Whether the miss guard has already spoken this run — it fires once, cheaply.
    guarded: AtomicBool,
}

impl RouteState {
    /// Clear the per-run half (the cached vectors survive: they are a session fact).
    pub fn reset(&self) {
        *self.route.lock_ok() = None;
        self.guarded.store(false, Ordering::Relaxed);
    }

    /// The route taken this run.
    #[must_use]
    pub fn route(&self) -> Option<Route> {
        self.route.lock_ok().clone()
    }

    /// Record the route taken.
    pub fn set(&self, route: Route) {
        *self.route.lock_ok() = Some(route);
    }

    /// The cached candidate vectors, taking them if they are already embedded.
    #[must_use]
    pub fn cached_vectors(&self) -> Option<Vec<Vec<f32>>> {
        self.vectors.lock_ok().clone()
    }

    /// Cache the candidate vectors for the rest of the session.
    pub fn cache_vectors(&self, vectors: Vec<Vec<f32>>) {
        *self.vectors.lock_ok() = Some(vectors);
    }

    /// `true` the first time it is called, `false` after — the miss guard's once-per-run latch.
    pub fn first_miss_call(&self) -> bool {
        !self.guarded.swap(true, Ordering::Relaxed)
    }
}

/// The routing engine's transport-neutral core, split out from [`crate::Agent`] so both the turn
/// and the interactive launch drive one implementation.
///
/// It owns only what is pure here: what to embed, what to ask, and what to do with the answer.
/// The two transports (embedder, judge) are passed in, both fail-open.
pub struct Router<'a> {
    settings: RouteSettings,
    candidates: &'a [RouteCandidate],
    state: &'a RouteState,
}

impl<'a> Router<'a> {
    /// A router over this run's settings, candidates and state.
    #[must_use]
    pub fn new(
        settings: RouteSettings,
        candidates: &'a [RouteCandidate],
        state: &'a RouteState,
    ) -> Self {
        Self {
            settings,
            candidates,
            state,
        }
    }

    /// Whether routing runs at all this turn: armed, with something to route to.
    #[must_use]
    pub fn armed(&self) -> bool {
        self.settings.enforce && !self.candidates.is_empty()
    }

    /// Embed the ask and this session's candidates, returning the ask's vector and the per-index
    /// candidate vectors. Candidates are cached on the state after the first call.
    async fn embed(&self, ask: &str) -> Option<(Vec<f32>, Vec<Vec<f32>>)> {
        let cfg = jack_dynmem::embed_config()?;
        let candidates = match self.state.cached_vectors() {
            Some(vectors) => vectors,
            None => {
                let texts: Vec<String> = self
                    .candidates
                    .iter()
                    .map(RouteCandidate::embed_text)
                    .collect();
                let vectors = jack_dynmem::embed_texts(&texts, &cfg).await?;
                if vectors.len() != texts.len() {
                    return None;
                }
                self.state.cache_vectors(vectors.clone());
                vectors
            }
        };
        let query = jack_dynmem::embed_texts(&[ask.to_string()], &cfg).await?;
        Some((query.into_iter().next()?, candidates))
    }

    /// Route `ask`: embed, rank, judge the best, and return the route when the judge is confident.
    ///
    /// Every failure is `None` with a [`decision_line`] already logged, so an unrouted turn is
    /// diagnosable rather than silent.
    pub async fn route(
        &self,
        ask: &str,
        judge: Option<&dyn jack_dynmem::JudgeTransport>,
    ) -> Option<Route> {
        if !self.armed() {
            return None;
        }
        let Some((query, vectors)) = self.embed(ask).await else {
            log(&decision_line("", "", None, "no-embedder"));
            return None;
        };
        let ranked = rank(&query, &vectors);
        let Some(&(best, score)) = ranked.first() else {
            log(&decision_line("", "", None, "low"));
            return None;
        };
        let candidate = &self.candidates[best];
        let Some(judge) = judge else {
            log(&decision_line(
                candidate.kind.as_str(),
                &candidate.name,
                Some(score),
                "unjudged",
            ));
            return None;
        };
        let mut checks = BTreeMap::new();
        checks.insert("covers".to_string(), check_for(candidate));
        let verdict = judge
            .judge(
                &serde_json::json!({ "task": ask }),
                &checks,
                Some(Effort::Low),
                JUDGE_TIMEOUT_MS,
            )
            .and_then(|map| map.get("covers").copied());
        let Some(verdict) = verdict else {
            log(&decision_line(
                candidate.kind.as_str(),
                &candidate.name,
                Some(score),
                "unjudged",
            ));
            return None;
        };
        let taken = verdict >= JUDGE_BAR;
        // Bound rather than inlined in the argument: the `format!` in the yes arm is a temporary
        // that would drop at the end of the expression while `decision_line` still borrows it.
        let rendered = if taken {
            format!("{verdict:.2}")
        } else {
            "no".to_string()
        };
        log(&decision_line(
            candidate.kind.as_str(),
            &candidate.name,
            Some(score),
            &rendered,
        ));
        taken.then(|| Route {
            candidate: candidate.clone(),
            score,
            verdict,
        })
    }
}

/// The maximum number of verbs kept per action. Two covers `jack plugin validate`, and stopping
/// there keeps a positional argument (`wg0`, `./my-plugin`) out of the signature.
const MAX_VERBS: usize = 2;

/// Programs that wrap another command; skipped so `sudo jack plugin install` still names `jack`.
const WRAPPERS: &[&str] = &[
    "sudo", "env", "nohup", "time", "command", "exec", "nice", "ionice",
];

/// Shell keywords that open a control structure rather than running a program.
const SHELL_KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "function", "return", "exit",
];

/// One shell action a skill's body spells out: the program plus up to [`MAX_VERBS`] leading
/// plain-word verbs that say what it does.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecipeAction {
    program: String,
    verbs: Vec<String>,
}

/// Split a shell line into its simple commands, honouring quotes and splitting on `&&`, `||`,
/// `;`, `|` and newlines. A `#` outside quotes starts a comment and ends the line.
fn shell_segments(line: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                } else if c == '&' || c == '|' {
                    // `&&` and `||` collapse into one separator; a lone `&`/`|` separates too.
                    if chars.peek() == Some(&c) {
                        chars.next();
                    }
                    segments.push(std::mem::take(&mut current));
                } else if c == '#' {
                    break;
                } else if c == ';' || c == '\n' {
                    segments.push(std::mem::take(&mut current));
                } else {
                    current.push(c);
                }
            }
        }
    }
    if !current.trim().is_empty() {
        segments.push(current);
    }
    segments.retain(|segment| !segment.trim().is_empty());
    segments
}

/// Whether a token is a plain word (a verb or a name) rather than a flag, path or placeholder.
fn plain_word(token: &str) -> bool {
    !token.is_empty()
        && !token.starts_with('-')
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The action one simple command names: its program (basename; leading assignments and wrappers
/// skipped) plus up to [`MAX_VERBS`] leading plain-word verbs. `None` when the segment names no
/// runnable program (a placeholder, a keyword, a bare redirection).
fn segment_action(segment: &str) -> Option<RecipeAction> {
    let tokens: Vec<String> = segment
        .split_whitespace()
        .map(|token| token.trim_matches(|c| c == '\'' || c == '"').to_string())
        .filter(|token| !token.is_empty())
        .collect();
    let mut index = 0usize;
    while let Some(token) = tokens.get(index) {
        // A leading `FOO=bar` says nothing about the action; a wrapper delegates it.
        if token.contains('=') || WRAPPERS.iter().any(|w| w.eq_ignore_ascii_case(token)) {
            index += 1;
            continue;
        }
        break;
    }
    let program_token = tokens.get(index)?;
    let program = program_token.rsplit('/').next().unwrap_or(program_token);
    if !plain_word(program)
        || SHELL_KEYWORDS
            .iter()
            .any(|k| k.eq_ignore_ascii_case(program))
    {
        return None;
    }
    let verbs: Vec<String> = tokens[index + 1..]
        .iter()
        .filter(|token| plain_word(token))
        .take(MAX_VERBS)
        .map(|token| token.to_ascii_lowercase())
        .collect();
    Some(RecipeAction {
        program: program.to_ascii_lowercase(),
        verbs,
    })
}

/// The action vocabulary a skill's body spells out: one [`RecipeAction`] per simple command inside
/// a fenced code block. Prose is never read, because that is the whole of #737 — path words in the
/// prose (`.jack/plugin`, `plugin.json`) say nothing about what the skill's steps DO.
fn recipe_actions(body: &str) -> Vec<RecipeAction> {
    let mut actions = Vec::new();
    let mut fenced = false;
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if !fenced || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for segment in shell_segments(trimmed) {
            if let Some(action) = segment_action(&segment) {
                if !actions.contains(&action) {
                    actions.push(action);
                }
            }
        }
    }
    actions
}

/// Whether the command's ACTION overlaps what the loaded skill's steps actually do (#737).
///
/// Shared path vocabulary is not a re-implementation: `mv .jack/plugin .jack/plugin.old` shares
/// `.jack/plugin` with `plugin-layout` and shares no action with it. The gate is deterministic and
/// fail-open: `false` when the body spells out no recipe at all, because if the skill's action
/// cannot be determined the guard must not speak.
#[must_use]
pub fn action_overlaps_skill(body: &str, command: &str) -> bool {
    let recipes = recipe_actions(body);
    if recipes.is_empty() {
        return false;
    }
    shell_segments(command)
        .iter()
        .filter_map(|segment| segment_action(segment))
        .any(|acted| {
            recipes.iter().any(|recipe| {
                recipe.program == acted.program
                    && recipe.verbs.iter().all(|verb| acted.verbs.contains(verb))
            })
        })
}

/// Whether the loaded skill already covers this `Bash` call — the guard's one question (#794 item
/// 4). `None` when the guard does not apply: not armed, no skill routed, already spoken, a command
/// carrying the #778 escape marker, a read-only probe, or a command whose ACTION does not overlap
/// the skill's steps (#737).
#[must_use]
pub fn should_guard(
    route: Option<&Route>,
    tool: &str,
    input: &serde_json::Value,
) -> Option<String> {
    let route = route?;
    // Only a routed SKILL is guarded: an agent route hands over a brief, not executable code.
    if route.candidate.kind != RouteKind::Skill {
        return None;
    }
    if tool != "Bash" {
        return None;
    }
    let command = input.get("command")?.as_str()?.trim().to_string();
    if command.is_empty() || command.contains(jack_perm_marker()) {
        return None;
    }
    // #837: a read-only probe is looking at STATE, not re-implementing the skill's action. The
    // miss guard exists for "you wrote the skill's recipe by hand again"; `glab mr view` or
    // `git status` is the thing an operator asking "where are we?" needs answered in seconds, and
    // refusing it was the measured defect. Deliberately the SAME predicate the #383 dispatch guard
    // uses rather than a second list beside it — two lists would drift, and the two sites are
    // asking one question.
    if crate::dispatch::is_status_check(tool, input) {
        return None;
    }
    // #737: sharing a path with the skill is not re-implementing it. The command's ACTION must
    // overlap a recipe the skill's steps spell out (`jack plugin validate`, `jack plugin install`)
    // before the judge is even asked; a plain `mv .jack/plugin .jack/plugin.old` is a folder move
    // the skill never prescribes and must never be refused for naming the same directory. Fail-open:
    // a skill whose body spells out no recipe at all cannot overlap, so no call is refused on it.
    if !action_overlaps_skill(&route.candidate.body, &command) {
        return None;
    }
    Some(command)
}

/// The #778 escape marker, restated here because `jack-core` cannot depend on `jack-perm`
/// (perm depends on core). One string, greppable in both places.
#[must_use]
pub fn jack_perm_marker() -> &'static str {
    "# jack:allow-shell"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(kind: RouteKind, name: &str, description: &str) -> RouteCandidate {
        RouteCandidate {
            kind,
            name: name.to_string(),
            description: description.to_string(),
            body: format!("{name} body"),
        }
    }

    /// A candidate with an explicit body, so a test can hand the guard the real skill text the
    /// action gate reads (#737).
    fn candidate_with_body(
        kind: RouteKind,
        name: &str,
        description: &str,
        body: &str,
    ) -> RouteCandidate {
        RouteCandidate {
            kind,
            name: name.to_string(),
            description: description.to_string(),
            body: body.to_string(),
        }
    }

    /// #794 item 5: the switch is ON unless an explicit falsy value says otherwise (#76).
    #[test]
    fn the_switch_is_on_by_default_and_parses_like_its_siblings() {
        assert!(RouteSettings::install_default().enforce);
        assert!(
            RouteSettings::default().enforce,
            "Default tracks the policy"
        );
        assert!(RouteSettings::from_get(|_| None).enforce);
        for off in ["0", "false", "no", "off", "FALSE", " OFF "] {
            assert!(
                !RouteSettings::from_get(|_| Some(off.to_string())).enforce,
                "{off:?} must be off"
            );
        }
        for on in ["", "1", "true", "yes", "on", "disabled", "nonsense"] {
            assert!(
                RouteSettings::from_get(|_| Some(on.to_string())).enforce,
                "{on:?} must be on"
            );
        }
        assert_eq!(ENV_ROUTE_ENFORCE, "JACK_ROUTE_ENFORCE");
    }

    /// The ranking is descending by cosine, drops what is under the floor, and stops at `TOP_K`.
    #[test]
    fn ranking_is_best_first_floored_and_capped() {
        let query = [1.0f32, 0.0];
        let mut vectors: Vec<Vec<f32>> = vec![
            vec![1.0, 0.0], // 1.0
            vec![0.0, 1.0], // 0.0 — under the floor
            vec![0.9, 0.1], // high
            vec![0.5, 0.5], // middling
        ];
        let ranked = rank(&query, &vectors);
        assert_eq!(ranked[0].0, 0);
        assert!(
            !ranked.iter().any(|(index, _)| *index == 1),
            "0.0 is floored out"
        );
        // A tie keeps the lower index first, so the order does not flap between runs.
        vectors.push(vec![1.0, 0.0]);
        let tied = rank(&query, &vectors);
        assert_eq!((tied[0].0, tied[1].0), (0, 4));
        // Above TOP_K entries, the tail is dropped.
        let many: Vec<Vec<f32>> = (0..TOP_K + 3).map(|_| vec![1.0, 0.0]).collect();
        assert_eq!(rank(&query, &many).len(), TOP_K);
    }

    /// The debug line is the issue's own shape, and a skip carries its reason in the verdict slot.
    #[test]
    fn the_decision_line_is_the_issues_shape() {
        assert_eq!(
            decision_line("skill", "vpn-setup", Some(0.91234), "0.88"),
            "jack-route: skill=vpn-setup score=0.912 verdict=0.88"
        );
        assert_eq!(
            decision_line("", "", None, "low"),
            "jack-route: none= score=- verdict=low"
        );
    }

    /// A skill match injects the body; an agent match states the directive AND the brief.
    #[test]
    fn a_payload_injects_a_skill_body_or_states_an_agent_directive() {
        let skill = Route {
            candidate: candidate(RouteKind::Skill, "vpn", "sets up a vpn"),
            score: 0.9,
            verdict: 0.8,
        };
        let text = payload(&skill);
        assert!(text.contains("Routed skill: vpn"), "{text}");
        assert!(text.contains("vpn body"), "the body is injected: {text}");
        assert!(text.contains("nothing to call"), "{text}");

        let agent = Route {
            candidate: candidate(RouteKind::Agent, "deploy", "ships a build"),
            score: 0.8,
            verdict: 0.9,
        };
        let text = payload(&agent);
        assert!(text.contains("Routed agent"), "{text}");
        assert!(text.contains("hand this turn to that agent"), "{text}");
        assert!(
            text.contains("deploy body"),
            "the brief rides along: {text}"
        );
    }

    /// The miss guard applies to a routed SKILL and a Bash call, once, and respects the marker.
    #[test]
    fn the_guard_only_covers_a_routed_skill_and_a_bare_bash_call() {
        let route = Route {
            candidate: candidate_with_body(
                RouteKind::Skill,
                "vpn",
                "d",
                "```sh\nwg-quick up wg0\n```\n",
            ),
            score: 0.9,
            verdict: 0.9,
        };
        let bash = serde_json::json!({ "command": "wg-quick up wg0" });
        assert_eq!(
            should_guard(Some(&route), "Bash", &bash).as_deref(),
            Some("wg-quick up wg0")
        );
        // The escape marker opts the command out.
        let marked = serde_json::json!({ "command": "wg-quick up wg0  # jack:allow-shell" });
        assert_eq!(should_guard(Some(&route), "Bash", &marked), None);
        // Other tools, no route, and an agent route are out of scope.
        assert_eq!(should_guard(Some(&route), "Read", &bash), None);
        assert_eq!(should_guard(None, "Bash", &bash), None);
        let agent = Route {
            candidate: candidate(RouteKind::Agent, "deploy", "d"),
            score: 0.9,
            verdict: 0.9,
        };
        assert_eq!(should_guard(Some(&agent), "Bash", &bash), None);
    }

    /// The loaded `plugin-layout` body, from the crate that bundles it — the real prose the issue
    /// was about, not a paraphrase.
    fn plugin_layout_body() -> String {
        jack_skills::discover_bundled()
            .get("plugin-layout")
            .expect("plugin-layout is a bundled skill")
            .body
            .clone()
    }

    /// **#737.** A route matching on path vocabulary alone must NOT refuse a call. The issue's own
    /// command shares `.jack/plugin` with `plugin-layout` and does none of the skill's actions.
    #[test]
    fn a_path_word_shared_with_the_skill_never_refuses_a_folder_move() {
        let route = Route {
            candidate: candidate_with_body(
                RouteKind::Skill,
                "plugin-layout",
                "d",
                &plugin_layout_body(),
            ),
            score: 0.9,
            verdict: 0.9,
        };
        let issue = serde_json::json!({
            "command": "ls -d .jack/plugin; mv .jack/plugin .jack/plugin.old-20261221 && echo moved; ls -la .jack"
        });
        assert_eq!(
            should_guard(Some(&route), "Bash", &issue),
            None,
            "sharing `.jack/plugin` is not re-implementing the skill — the action must overlap"
        );
        // And the action gate itself: the skill's recipes are `jack plugin <verb>`, not path words.
        assert!(!action_overlaps_skill(
            &route.candidate.body,
            issue["command"].as_str().unwrap()
        ));
    }

    /// **#737.** The guard still fires on a command that really re-does the skill's recipe.
    #[test]
    fn an_action_the_skill_spells_out_still_reaches_the_judge() {
        let route = Route {
            candidate: candidate_with_body(
                RouteKind::Skill,
                "plugin-layout",
                "d",
                &plugin_layout_body(),
            ),
            score: 0.9,
            verdict: 0.9,
        };
        let hand_run = serde_json::json!({ "command": "jack plugin validate ./my-plugin" });
        assert_eq!(
            should_guard(Some(&route), "Bash", &hand_run).as_deref(),
            Some("jack plugin validate ./my-plugin")
        );
        // The second verb is what carries the action: `jack plugin list` is also the skill's step.
        let listed = serde_json::json!({ "command": "jack plugin list" });
        assert_eq!(
            should_guard(Some(&route), "Bash", &listed).as_deref(),
            Some("jack plugin list")
        );
        // A different `jack` verb is a different action — it shares the program, not the recipe.
        let unrelated = serde_json::json!({ "command": "jack --version" });
        assert_eq!(should_guard(Some(&route), "Bash", &unrelated), None);
    }

    /// **#737.** Fail-open: a skill body that spells out no recipe cannot overlap, so the guard
    /// stays silent rather than guessing.
    #[test]
    fn a_skill_with_no_recipe_cannot_overlap_anything() {
        let prose = "This skill is all prose about manifest layout.\n\nUse `plugin.json`.\n";
        assert!(!action_overlaps_skill(
            prose,
            "jack plugin validate ./my-plugin"
        ));
        let route = Route {
            candidate: candidate_with_body(RouteKind::Skill, "plugin-layout", "d", prose),
            score: 0.9,
            verdict: 0.9,
        };
        let command = serde_json::json!({ "command": "jack plugin validate ./my-plugin" });
        assert_eq!(should_guard(Some(&route), "Bash", &command), None);
    }

    /// The refusal hands the remedy over in the same string — the #778 property.
    #[test]
    fn the_refusal_carries_the_loaded_skill_not_just_a_verdict() {
        let text = miss_refusal("vpn", "run wg-quick up wg0");
        assert!(text.contains("jack-route:"), "{text}");
        assert!(text.contains("# jack:allow-shell"), "{text}");
        assert!(text.contains("run wg-quick up wg0"), "{text}");
    }

    /// The once-per-run latch is a latch, and a reset re-arms it.
    #[test]
    fn the_miss_latch_fires_once_and_the_reset_rearms_it() {
        let state = RouteState::default();
        assert!(state.first_miss_call());
        assert!(!state.first_miss_call());
        state.reset();
        assert!(state.first_miss_call());
    }

    /// The ask is embedded against name + description, never the body.
    #[test]
    fn a_candidate_embeds_its_roster_line_not_its_body() {
        let text = candidate(RouteKind::Skill, "vpn", "sets up a tunnel").embed_text();
        assert!(text.contains("vpn"), "{text}");
        assert!(text.contains("sets up a tunnel"), "{text}");
        assert!(!text.contains("vpn body"), "{text}");
    }
}
