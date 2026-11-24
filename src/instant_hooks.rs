//! Fail-open native prompt-submit adapters over prepared, read-only hybrid stores.
use crate::light_store::LightStore;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

/// A slow answer is better than none: the hook is never cut short for being slow. This bound only
/// stops a runaway query (a loop); the harnesses give the hook the same time (`timeout` 30 s).
pub const GUARD_MS: u64 = 30_000;
pub const MAX_EVENT_BYTES: usize = 65_536;
pub const MAX_CONTEXT_BYTES: usize = 8_192;
/// Small: the whole answer stays within about this many characters (today's setting).
pub const MAX_CONTEXT_CHARS: usize = 4_000;
/// At most this many items are attached (today's setting).
pub const MAX_ENTRIES: usize = 4;
/// Cosine similarity at which a meaning-search hit is about the subject without sharing its words
/// (today's setting).
pub const MEANING_FLOOR: f32 = 2.0;
/// Characters of each attached passage before the answer is fitted to its size (today's setting).
pub const ENTRY_CHARS: usize = 700;

#[derive(Clone, Debug)]
pub struct HookSettings {
    pub enabled: bool,
    /// Harness environment only; never read from prompt or event role fields.
    pub role: String,
    pub qream_task: bool,
    pub native_worker: bool,
    pub working_settings: Option<PathBuf>,
    pub private_settings: Option<PathBuf>,
    pub working: Option<PathBuf>,
    pub private: Option<PathBuf>,
}
impl HookSettings {
    /// Trusted launcher eligibility, shared by every observational front.
    pub fn private_eligible(&self) -> bool {
        self.role == "operator-session" && !self.qream_task && !self.native_worker
    }

    /// The one explicit switch alone, default off: read before stdin, and before any side is settled.
    pub fn switched_on() -> bool {
        std::env::var("LORENGINE_HOOKS_ENABLED").as_deref() == Ok("1")
    }

    /// One explicit switch, default off. Read it before resolving any store paths.
    pub fn from_environment() -> Self {
        Self::settled(None)
    }

    /// The same settings with the session's side settled from the harness's own event (see `own_side`).
    pub fn from_event(adapter: &str, event: &Value) -> Self {
        Self::settled(Some((adapter, event)))
    }

    fn settled(event: Option<(&str, &Value)>) -> Self {
        let enabled = Self::switched_on();
        if !enabled {
            return Self {
                enabled,
                role: String::new(),
                qream_task: false,
                native_worker: false,
                working_settings: None,
                private_settings: None,
                working: None,
                private: None,
            };
        }
        let folder = std::env::current_dir().unwrap_or_default();
        let declared_roots = std::env::var_os("LORENGINE_CAMPAIGN_ROOTS").filter(|v| !v.is_empty());
        let mut roots: Vec<PathBuf> = declared_roots
            .as_ref()
            .map(|v| std::env::split_paths(v).collect())
            .unwrap_or_default();
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("06_memory/runs"));
        }
        let mut caller = crate::source_readers::Caller::from_environment(folder, roots);
        // An undeclared campaign boundary cannot grant the spoken-word store.
        caller.agent_marker |= declared_roots.is_none();
        let own = match event {
            Some((adapter, event)) => {
                own_side(adapter, event, &caller)
                    && crate::source_readers::caller::process_allows_own(
                        &crate::source_readers::caller::current_process_seat(),
                        crate::source_readers::caller::event_claim(adapter, event),
                    )
            }
            None => crate::source_readers::sides_for(&caller).spoken,
        };
        let role = if own {
            "operator-session"
        } else {
            "agent-session"
        }
        .into();
        let qream_task = false;
        let native_worker = !own;
        Self {
            enabled,
            role,
            qream_task,
            native_worker,
            working_settings: std::env::var_os("LORENGINE_WORKING_SETTINGS").map(PathBuf::from),
            private_settings: std::env::var_os(if own {
                "LORENGINE_PRIVATE_SETTINGS"
            } else {
                "LORENGINE_AGENT_SETTINGS"
            })
            .map(PathBuf::from),
            working: std::env::var_os("LORENGINE_WORKING_STORE").map(PathBuf::from),
            private: std::env::var_os(if own {
                "LORENGINE_PRIVATE_STORE"
            } else {
                "LORENGINE_AGENT_STORE"
            })
            .map(PathBuf::from),
        }
    }
}

/// Both native adapters use the same verified UserPromptSubmit wire envelope.
/// Errors are intentionally indistinguishable from no-hit, with no stderr source text.
pub fn respond(adapter: &str, input: &[u8], settings: &HookSettings) -> Value {
    respond_with_deadline(
        adapter,
        input,
        settings,
        Instant::now() + Duration::from_millis(GUARD_MS),
    )
}
pub fn respond_with_deadline(
    adapter: &str,
    input: &[u8],
    settings: &HookSettings,
    deadline: Instant,
) -> Value {
    respond_reported(adapter, input, settings, deadline).0
}

/// What the hook did for one prompt, for the status line and the operator's line: the truth,
/// never inferred from the index alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Hooks off, another adapter or another event: nothing was asked.
    NotAsked,
    /// The prompt has no searchable words.
    NoWords,
    /// Sources were attached to the prompt.
    Attached(usize),
    /// Every configured side answered and nothing matched.
    NothingMatched,
    /// No side could answer; the fixed reason words name why.
    Failed(String),
}
impl Outcome {
    pub fn word(&self) -> &'static str {
        match self {
            Outcome::NotAsked => "not asked",
            Outcome::NoWords => "no words",
            Outcome::Attached(_) => "attached",
            Outcome::NothingMatched => "nothing matched",
            Outcome::Failed(_) => "failed",
        }
    }
}
/// Persistent result details. A failed side remains a failure even when another side attaches.
/// Reasons come only from the fixed diagnostic vocabulary produced by this module.
pub fn outcome_details(outcome: &Outcome, log: &[String], settings: &HookSettings) -> Value {
    let failures: std::collections::BTreeMap<&str, &str> = log
        .iter()
        .filter_map(|line| {
            line.strip_prefix("lorengine-instant-hook: ")?
                .split_once(" side answers nothing: ")
        })
        .collect();
    let count = match outcome {
        Outcome::Attached(n) => *n,
        _ => 0,
    };
    let mut sides = Vec::new();
    for (side, configured) in [
        (
            "working",
            settings.working.is_some() || settings.working_settings.is_some(),
        ),
        (
            if settings.private_eligible() {
                "private"
            } else {
                "agent"
            },
            (settings.private_eligible() || settings.role == "agent-session")
                && (settings.private.is_some() || settings.private_settings.is_some()),
        ),
    ] {
        if !configured {
            continue;
        }
        let reason = failures.get(side).copied().or(match outcome {
            Outcome::Failed(reason) if failures.is_empty() => Some(reason.as_str()),
            _ => None,
        });
        let state = if reason.is_some() {
            "failed"
        } else {
            match outcome {
                Outcome::NotAsked => "not asked",
                Outcome::NoWords => "no words",
                _ => "answered",
            }
        };
        sides.push(json!({"side":side,"state":state,"reason":reason.unwrap_or_default()}));
    }
    let mut reason = failures
        .iter()
        .map(|(side, reason)| format!("{side} {reason}"))
        .collect::<Vec<_>>()
        .join(", ");
    if reason.is_empty() {
        if let Outcome::Failed(r) = outcome {
            reason = r.clone();
        }
    }
    let state = if reason.is_empty() {
        outcome.word()
    } else {
        "failed"
    };
    if !reason.is_empty() && count > 0 {
        reason.push_str(&format!("; {count} source(s) attached from another side"));
    }
    json!({"state":state,"result":outcome.word(),"count":count,"reason":reason,"sides":sides})
}

/// Fail closed per side: a failed side answers nothing and adds one log line naming the side
/// and a fixed reason word, never a path, setting value or store text. The other side still
/// answers; the private side is never a fallback for the working side. Only the hook binary
/// writes these lines (stderr); other fronts keep the quiet `respond`.
pub fn respond_reported(
    adapter: &str,
    input: &[u8],
    settings: &HookSettings,
    deadline: Instant,
) -> (Value, Vec<String>) {
    let (response, log, _) = respond_outcome(adapter, input, settings, deadline);
    (response, log)
}

/// As `respond_reported`, with what happened. The deadline is a guard against a runaway query,
/// never a budget: a side that is slow still answers. Only a side past the guard answers nothing,
/// and then the other side's answer stands.
pub fn respond_outcome(
    adapter: &str,
    input: &[u8],
    settings: &HookSettings,
    deadline: Instant,
) -> (Value, Vec<String>, Outcome) {
    let (response, log, outcome, _) = respond_noticed(adapter, input, settings, deadline, &[]);
    (response, log, outcome)
}

/// As `respond_outcome`, with notice lines (newly filed voice notes) that open the answer of his own
/// session. A worker's session never receives them: they quote his spoken words. The flag says
/// whether the notices were given.
pub fn respond_noticed(
    adapter: &str,
    input: &[u8],
    settings: &HookSettings,
    deadline: Instant,
    notices: &[String],
) -> (Value, Vec<String>, Outcome, bool) {
    let begun = Instant::now();
    let deadline = deadline.min(begun + Duration::from_millis(GUARD_MS));
    // The sides share most of the guard; the rest is kept for ranking.
    let sides_deadline = begun + deadline.saturating_duration_since(begun) * 9 / 10;
    let mut log = Vec::new();
    if !settings.enabled || !matches!(adapter, "claude" | "codex") || input.len() > MAX_EVENT_BYTES
    {
        return (json!({}), log, Outcome::NotAsked, false);
    }
    let Ok(event) = serde_json::from_slice::<Value>(input) else {
        return (json!({}), log, Outcome::NotAsked, false);
    };
    if event.get("hook_event_name").and_then(Value::as_str) != Some("UserPromptSubmit") {
        return (json!({}), log, Outcome::NotAsked, false);
    }
    let Some(prompt) = event.get("prompt").and_then(Value::as_str) else {
        return (json!({}), log, Outcome::NotAsked, false);
    };
    // A harness notice (a background task finishing) is not a question from anyone: answer nothing.
    if is_harness_notice(prompt) {
        return (json!({}), log, Outcome::NotAsked, false);
    }
    // A launch prompt that names a file asks about that file: its opening is the question,
    // and the file itself (the worker reads it anyway) is never attached back.
    let typed = prompt;
    let (asked, named) = prompt_subject(prompt);
    let prompt = asked.as_str();
    let query = lexical_query(prompt);
    // An event that carries no worker marker needs no second look at the seat registry; one that
    // does is his only as a listed seat.
    let operator = settings.private_eligible()
        && (![
            "agent_id",
            "agent_type",
            "agent",
            "worker_id",
            "parent_agent_id",
            "parent_thread_id",
            "qream_task",
            "qream_task_id",
            "qream_campaign",
        ]
        .iter()
        .any(|name| event.get(*name).is_some_and(|v| !v.is_null()))
            || crate::source_readers::caller::event_has_machine_seat(adapter, &event));
    // Notices quote his spoken words: his own session only.
    let notices: &[String] = if operator { notices } else { &[] };
    // A prompt with no subject (a command, a cheer, abuse, "continue", or a statement that only
    // steers the work: "Execute your directive now.", "we hit a limit, now fine, carry on")
    // attaches nothing.
    if query.is_empty()
        || crate::subject::subject_words(prompt).is_empty()
        || crate::subject::is_control_talk(prompt)
        || crate::subject::is_go_ahead(typed)
        // Nothing named beyond steering, pointing back and placing in time, and no day named: a
        // continuation or stock hand-over in other words (`LORENGINE_HOOK_NAMELESS=0` off).
        || (!crate::subject::names_something(typed)
            && named_day(typed, &crate::planes::episodes::EventContext::from_event(&event)).is_none()
            && crate::subject::setting("NAMELESS", 1.0) > 0.0)
    {
        if std::env::var("LORENGINE_HOOK_CANDIDATES").as_deref() == Ok("1") {
            // Counts only: which test ended the prompt before any search.
            eprintln!(
                "lorengine-routes {}",
                json!({"stage": "no-words", "operator": operator,
                    "query_empty": query.is_empty(),
                    "control": crate::subject::is_control_talk(prompt),
                    "go_ahead": crate::subject::is_go_ahead(typed),
                    "names_nothing": !crate::subject::names_something(typed)})
            );
        }
        return (noticed(notices), log, Outcome::NoWords, !notices.is_empty());
    }
    if Instant::now() >= deadline {
        return (
            seen_failed(adapter, "guard"),
            log,
            Outcome::Failed("guard".into()),
            false,
        );
    }
    let mut candidates = Vec::new();
    let mut answered = 0usize;
    // Scope is selected before settings-file reads or database opens.
    let sides = [
        (
            "working",
            settings.working_settings.as_ref(),
            settings.working.as_ref(),
        ),
        (
            if operator { "private" } else { "agent" },
            if operator || settings.role == "agent-session" {
                settings.private_settings.as_ref()
            } else {
                None
            },
            if operator || settings.role == "agent-session" {
                settings.private.as_ref()
            } else {
                None
            },
        ),
    ];
    let event_context = crate::planes::episodes::EventContext::from_event(&event);
    let route = crate::planes::episodes::Route::from_environment();
    // His request to find or recall past work retrieves across the stores (every filter still
    // applies); an instruction or statement with no episode attaches nothing. A worker keeps its
    // episode limit either way. An operator prompt naming a path asks about it.
    let names_path = typed.split_whitespace().any(|t| {
        t.trim_start_matches(['"', '\'', '`', '(', '[', '*'])
            .starts_with(['/', '~'])
    });
    let retrieval = operator
        && (names_path
            || crate::subject::asks_about_past(typed)
            || named_day(typed, &event_context).is_some());
    // On the current route his requests about past work take a lean relation step: files his
    // words name by their paths, and the session that worked on an attached file
    // (`LORENGINE_HOOK_LEAN=0` off).
    let lean = retrieval
        && route == crate::planes::episodes::Route::Current
        && crate::subject::setting("LEAN", 1.0) > 0.0;
    let companion = if route == crate::planes::episodes::Route::Current {
        None
    } else {
        resolve_store_path(
            settings.working_settings.as_ref(),
            settings.working.as_ref(),
        )
        .ok()
    };
    // Routes 2 and 3: the campaign folders his request about past work points at, at its clock,
    // and their state records (`LORENGINE_HOOK_FOLDERS=0` off, `LORENGINE_HOOK_NAMES=0` folders
    // of a named project only).
    let his_store = if operator {
        resolve_store_path(
            settings.private_settings.as_ref(),
            settings.private.as_ref(),
        )
        .ok()
    } else {
        None
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut folders = match &home {
        Some(home)
            if retrieval
                && crate::subject::setting("FOLDERS", 1.0) > 0.0
                && crate::subject::names_something(typed)
                && (crate::subject::points_to_past(typed)
                    || crate::subject::setting("PAST_GATE", 1.0) == 0.0) =>
        {
            campaign_offer(
                typed,
                event_context.date.as_deref(),
                event_context.as_of.as_deref(),
                his_store.as_deref(),
                home,
                crate::subject::setting("NAMES", 1.0) > 0.0,
                crate::subject::setting("FOLDERS", CAMPAIGN_FOLDERS as f32) as usize,
            )
        }
        _ => Vec::new(),
    };
    let offered: Vec<String> = match &home {
        Some(home) => folders
            .iter()
            .flat_map(|(root, _)| state_records(root, home))
            .collect(),
        None => Vec::new(),
    };
    if std::env::var("LORENGINE_HOOK_CANDIDATES").as_deref() == Ok("1") {
        // Counts only: the gate's parts and what the campaign routes offered.
        eprintln!(
            "lorengine-routes {}",
            json!({"stage": "offer", "operator": operator, "retrieval": retrieval,
                "names_path": names_path,
                "asks_about_past": crate::subject::asks_about_past(typed),
                "named_day": named_day(typed, &event_context).is_some(),
                "points_to_past": crate::subject::points_to_past(typed),
                "campaigns": folders.iter().map(|(_, unit)| unit).collect::<Vec<_>>(),
                "records": offered.len()})
        );
    }
    let identity = if operator {
        crate::source_readers::CallerIdentity::Own
    } else {
        crate::source_readers::CallerIdentity::Unknown
    };
    let ask = |side: &str,
               configuration: Option<&PathBuf>,
               direct: Option<&PathBuf>,
               leads: &[crate::types::Chunk]| {
        if Instant::now() >= sides_deadline {
            return Err(SideFailure::Deadline);
        }
        side_entries(
            side,
            configuration,
            direct,
            prompt,
            sides_deadline,
            &EpisodeRequest {
                lean,
                leads,
                context: &event_context,
                identity,
                route,
                working: companion.as_deref(),
                offered: &offered,
            },
        )
    };
    let present: Vec<_> = sides
        .into_iter()
        .filter(|(_, configuration, direct)| configuration.is_some() || direct.is_some())
        .collect();
    // On the current route no side reads another's leads, so the sides are read side by side
    // (`LORENGINE_HOOK_PARALLEL=0` reads them in turn).
    let answers: Vec<(&str, Result<Vec<HookCandidate>, SideFailure>)> = if route
        == crate::planes::episodes::Route::Current
        && crate::subject::setting("PARALLEL", 1.0) > 0.0
    {
        std::thread::scope(|scope| {
            let running: Vec<_> = present
                .iter()
                .map(|&(side, configuration, direct)| {
                    let ask = &ask;
                    (
                        side,
                        scope.spawn(move || ask(side, configuration, direct, &[])),
                    )
                })
                .collect();
            running
                .into_iter()
                .map(|(side, handle)| {
                    (
                        side,
                        handle
                            .join()
                            .unwrap_or(Err(SideFailure::Reason("side failed"))),
                    )
                })
                .collect()
        })
    } else {
        let mut leads: Vec<crate::types::Chunk> = Vec::new();
        let mut answers = Vec::new();
        for &(side, configuration, direct) in &present {
            let answer = ask(side, configuration, direct, &leads);
            if let Ok(found) = &answer {
                if side == "working" && crate::subject::setting("LEADS", 1.0) > 0.0 {
                    leads = found
                        .iter()
                        .filter(|c| c.eligible)
                        .take(16)
                        .map(|c| c.chunk.clone())
                        .collect();
                }
            }
            answers.push((side, answer));
        }
        answers
    };
    // A side that runs out of time answers nothing; the other side's answer stands.
    for (side, answer) in answers {
        match answer {
            Ok(found) => {
                answered += 1;
                candidates.extend(found)
            }
            Err(SideFailure::Deadline) => log.push(format!(
                "lorengine-instant-hook: {side} side answers nothing: guard"
            )),
            Err(SideFailure::Reason(reason)) => log.push(format!(
                "lorengine-instant-hook: {side} side answers nothing: {reason}"
            )),
        }
    }
    // Route 5: when his request names no campaign, the campaigns its own word and meaning hits fall
    // in, begun by the clock, offer their state records (`LORENGINE_HOOK_LEADS_ROUTE=0` off).
    let gated = retrieval
        && crate::subject::names_something(typed)
        && (crate::subject::points_to_past(typed)
            || crate::subject::setting("PAST_GATE", 1.0) == 0.0);
    let mut led = false;
    if folders.is_empty()
        && gated
        && crate::subject::setting("FOLDERS", 1.0) > 0.0
        && crate::subject::setting("LEADS_ROUTE", 1.0) > 0.0
    {
        if let Some(home) = &home {
            led = true;
            folders = lead_campaigns(
                &candidates,
                event_context.date.as_deref(),
                home,
                crate::subject::setting("FOLDERS", CAMPAIGN_FOLDERS as f32) as usize,
            );
            let records: Vec<String> = folders
                .iter()
                .flat_map(|(root, _)| state_records(root, home))
                .collect();
            if !records.is_empty() {
                candidates
                    .retain(|c| !(c.side == "working" && records.contains(&c.chunk.file_path)));
                candidates.extend(records_read(settings, &records, prompt, identity));
            }
            if std::env::var("LORENGINE_HOOK_CANDIDATES").as_deref() == Ok("1") {
                eprintln!(
                    "lorengine-routes {}",
                    json!({"stage": "leads",
                        "campaigns": folders.iter().map(|(_, unit)| unit).collect::<Vec<_>>(),
                        "records": records.len()})
                );
            }
        }
    }
    // Route 4: the sessions that worked in the offered campaigns, begun by the clock (his side's
    // relation, his seat only): the first campaign's opening sessions and best word matches, one of
    // each for the next (`LORENGINE_HOOK_OFFER_SESSIONS=0` off).
    if let Some(store) = his_store
        .as_deref()
        .filter(|_| crate::subject::setting("OFFER_SESSIONS", 1.0) > 0.0)
    {
        let words: Vec<String> = crate::subject::subject_words(prompt)
            .into_iter()
            .map(|(_, w)| w)
            .collect();
        let subject = crate::subject::Subject::of(prompt, None);
        let mut place = OFFERED_SESSION_PLACE;
        for (rank, (_, unit)) in folders.iter().enumerate() {
            let (opening, matched) = if led && lead_strict() {
                (0, crate::subject::setting("MATCHED_SESSIONS", 2.0) as usize)
            } else if rank == 0 {
                (
                    crate::subject::setting("OPENING_SESSIONS", 1.0) as usize,
                    crate::subject::setting("MATCHED_SESSIONS", 2.0) as usize,
                )
            } else {
                (0, 1)
            };
            for chunk in crate::planes::episodes::campaign_sessions_offered(
                store,
                unit,
                &words,
                event_context.as_of.as_deref(),
                opening,
                matched,
            )
            .unwrap_or_default()
            {
                if candidates.iter().any(|c| {
                    c.side == "private"
                        && c.chunk.session_id == chunk.session_id
                        && c.routed.is_some()
                }) {
                    continue;
                }
                let touched = chunk.metadata.get("touched").cloned().unwrap_or_default();
                let coverage = subject.coverage(&format!("{touched}\n{}", chunk.content));
                candidates.push(HookCandidate {
                    in_scope: false,
                    routed: Some(place),
                    path_terms: 0,
                    linked: Some(place),
                    // Offered by its campaign, a session still has to be about the prompt
                    // (`LORENGINE_HOOK_ROUTED_ABOUT=0` takes every offered session).
                    eligible: !(led && lead_strict()
                        || crate::subject::setting("ROUTED_ABOUT", 1.0) > 0.0)
                        || (subject.about(&coverage) && subject.agrees(&coverage)),
                    passage: subject.passage(&chunk.content, ENTRY_CHARS),
                    chunk,
                    side: "private".into(),
                    lexical: None,
                    semantic: None,
                    coverage,
                });
                place += 1;
            }
        }
    }
    // Apply the same boundary to every producer before ranking or diagnostic output.
    // A future retrieval route cannot bypass authorship by supplying its own candidates.
    candidates.retain(|candidate| crate::source_readers::chunk_allowed(identity, &candidate.chunk));
    // What was ranked in time is kept; the harness's own limit is well above the budget.
    // The asking session's own turns are already in front of it: never attached back.
    let own_session = event
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    candidates.retain(|c| {
        let name = c.chunk.file_path.rsplit('/').next().unwrap_or_default();
        let own = own_session.is_some_and(|sid| {
            c.chunk
                .session_id
                .as_deref()
                .is_some_and(|s| s == sid || s.rsplit(':').next() == Some(sid))
        });
        !own && !named.iter().any(|n| n == name)
    });
    // Positive evidence only: never the prompt's own words handed back (an earlier copy of the
    // same prompt), never anything written after the prompt was asked.
    if crate::subject::setting("ECHO", 1.0) > 0.0 {
        candidates.retain(|c| !echoes(typed, &c.chunk.content));
    }
    // A prompt that names a directive or brief asks within that file's episode: its campaign and
    // the inputs it lists. Anything else is another episode (`LORENGINE_HOOK_DIRECTIVE=0` off).
    let cwd = event.get("cwd").and_then(Value::as_str);
    let scope = Scope::resolve(typed, cwd);
    if std::env::var("LORENGINE_HOOK_CANDIDATES").as_deref() == Ok("1") {
        eprintln!(
            "lorengine-episode {}",
            json!({"resolved": scope.resolved(), "via": scope.via,
                "campaign_known": scope.campaign_known()})
        );
    }
    if crate::subject::setting("DIRECTIVE", 1.0) > 0.0 {
        // A session is placed by its folder; one outside the home namespace cannot be placed, so
        // no episode rule applies to it there.
        let placed = in_namespace(cwd);
        // A question pointing at the current session or campaign without naming one needs that
        // session's own episode; anything else from another campaign is not its answer.
        let pointing = operator && crate::subject::points_at_current(typed);
        let named = matches!(scope.via, "campaign" | "named-project");
        if scope.resolved()
            && (scope.via == "directive"
                // A campaign named is specific: its material and its sessions only.
                || scope.via == "campaign"
                || (placed && !operator)
                || (placed && !retrieval)
                || (pointing && !named))
        {
            // Workers, directive prompts, his instructions and his questions about the current
            // work keep the hard episode limit.
            candidates.retain(|c| scope.holds(&c.chunk));
        } else if scope.resolved() && retrieval {
            // His request about past work: the project it names lifts its material; older
            // campaigns stay eligible, since past work lives there.
            for c in candidates.iter_mut() {
                c.in_scope = scope.holds(&c.chunk);
            }
        } else if placed
            && (!retrieval || pointing)
            && crate::subject::setting("ABSTAIN", 1.0) > 0.0
        {
            // A worker prompt that resolves no episode attaches nothing: its recall comes from
            // resolved episodes, and abstaining costs no precision. A folder outside the home
            // namespace cannot be placed in any episode, so nothing is known either way there.
            candidates.clear();
        }
    }
    // An older copy is a shadow wherever it sits: a working passage whose exact text a file
    // changed later also holds is never offered (`LORENGINE_HOOK_NEWER=0` keeps copies).
    if crate::subject::setting("NEWER", 1.0) > 0.0 {
        if let Some(store) = resolve_store_path(
            settings.working_settings.as_ref(),
            settings.working.as_ref(),
        )
        .ok()
        .and_then(|path| LightStore::open_read_only(&path, deadline).ok())
        {
            let mut copies = store.connection.prepare_cached(
                "SELECT file_path FROM chunks WHERE content_hash=?1 AND file_path<>?2 LIMIT 8",
            );
            if let Ok(copies) = copies.as_mut() {
                let mut shadowed = std::collections::HashSet::new();
                for c in candidates.iter().filter(|c| c.side == "working") {
                    let mine = changed_ms(&c.chunk).unwrap_or(0);
                    let newer = copies
                        .query_map([&c.chunk.content_hash, &c.chunk.file_path], |r| {
                            r.get::<_, String>(0)
                        })
                        .map(|rows| {
                            rows.flatten()
                                .any(|other| file_changed_ms(&other).is_some_and(|t| t > mine))
                        })
                        .unwrap_or(false);
                    if newer {
                        shadowed.insert(c.chunk.id.clone());
                    }
                }
                candidates.retain(|c| c.side != "working" || !shadowed.contains(&c.chunk.id));
            }
        }
    }
    // Tests and their data are not the current source of a behaviour: offered only when the
    // prompt itself is about tests (`LORENGINE_HOOK_TESTS=0` keeps them).
    if crate::subject::setting("TESTS", 1.0) > 0.0 {
        let about_tests = crate::subject::words(typed).iter().any(|w| {
            matches!(
                w.as_str(),
                "test" | "tests" | "testing" | "fixture" | "fixtures" | "spec" | "specs"
            )
        });
        if !about_tests {
            candidates.retain(|c| !is_test_material(&c.chunk.file_path));
        }
    }
    // His older typed turns share words with almost anything he asks: one qualifies only when the
    // prompt names its day, or when it was typed in a session of the asking session's campaign
    // (`LORENGINE_HOOK_TURNS=0` off). His notes and ledgers are judged as before.
    if crate::subject::setting("TURNS", 1.0) > 0.0 {
        let day = named_day(typed, &event_context);
        let campaign_folder = event
            .get("cwd")
            .and_then(Value::as_str)
            .and_then(campaign_folder_of);
        candidates.retain(|c| {
            c.side != "private"
                || c.chunk.metadata.get("layer").map(String::as_str) != Some("typed")
                || !matches!(
                    c.chunk.metadata.get("author").map(String::as_str),
                    Some("operator" | "user")
                )
                || day
                    .as_deref()
                    .is_some_and(|d| c.chunk.metadata.get("period").map(String::as_str) == Some(d))
                || campaign_folder
                    .as_deref()
                    .is_some_and(|folder| typed_in(&c.chunk, folder))
        });
    }
    // Recency leads: an agent session that last worked days before the prompt, and a campaign
    // route's state record last written then, attach only when the prompt names that day or the
    // session itself (`LORENGINE_HOOK_OLD_DAYS`, today's setting 2; 0 off).
    let old_days = crate::subject::setting("OLD_DAYS", OLD_DAYS as f32);
    if old_days > 0.0 {
        let asked = prompt_day(&event_context);
        let named = named_day(typed, &event_context);
        candidates.retain(|c| !stale_for(c, &asked, old_days, named.as_deref(), typed));
    }
    if let Some(as_of) = event_context.as_of.as_deref() {
        if crate::subject::setting("ASOF", 1.0) > 0.0 {
            let mut files = FileDating::default();
            let day = event_context.date.as_deref();
            candidates.retain(|c| written_by(&c.chunk, as_of, day, &mut files));
        }
    }
    if std::env::var("LORENGINE_HOOK_CANDIDATES").as_deref() == Ok("1") {
        // Same source entry shape as attachments; all bounded candidates, before selection.
        let entries: Vec<_> = candidates
            .iter()
            .map(|c| {
                let mut entry = candidate_entry(c, Vec::new(), 0.0);
                entry["routed"] = json!(c.routed.is_some());
                entry["eligible"] = json!(c.eligible);
                entry
            })
            .collect();
        eprintln!(
            "lorengine-candidates {}",
            json!({"route": format!("{route:?}"), "context": event_context, "entries": entries})
        );
    }
    // His requests about past work draw the best of each kind of evidence, files beside their
    // sessions; other prompts keep the present selector (LORENGINE_HOOK_SELECTOR overrides).
    if lean && std::env::var("LORENGINE_HOOK_CANDIDATES").as_deref() == Ok("1") {
        // Counts only: what the lean step reached and kept through the episode, copy, time and
        // test filters, and how many of those were judged about the prompt.
        let lean_of = |side: &str| {
            candidates
                .iter()
                .filter(|c| c.linked.is_some() && (c.side == side))
                .fold((0, 0), |(n, k), c| (n + 1, k + usize::from(c.eligible)))
        };
        let (files, files_kept) = lean_of("working");
        let (sessions, sessions_kept) = lean_of("private");
        eprintln!(
            "lorengine-lean {}",
            json!({"files_reached": files, "files_about": files_kept,
                "sessions_reached": sessions, "sessions_about": sessions_kept})
        );
    }
    let selector = Selector::for_prompt(operator && retrieval);
    if matches!(selector, Selector::Cover | Selector::Mixed) {
        // The session that worked on a file the prompt is about is evidence by that link, though
        // its own words need not repeat the prompt's.
        let about: std::collections::HashSet<String> = candidates
            .iter()
            .filter(|c| c.eligible && c.chunk.session_id.is_none())
            .map(|c| c.chunk.file_path.clone())
            .collect();
        for c in candidates.iter_mut().filter(|c| !c.eligible) {
            if c.chunk.metadata.get("layer").map(String::as_str) == Some("reference")
                && c.chunk
                    .metadata
                    .get("touched")
                    .is_some_and(|t| t.lines().any(|f| about.contains(f)))
            {
                c.eligible = true;
            }
        }
    }
    // A worker's prompt: a campaign's state record is its answer only when the prompt names that
    // campaign or its path; a prompt of six subject words or more that neither asks nor names a
    // path (an instruction) takes only a passage covering most of its subject, three distinctive
    // concepts at least
    // (`LORENGINE_HOOK_WORKER_STRICT=0` off; his seat unchanged).
    if !operator && crate::subject::setting("WORKER_STRICT", 1.0) > 0.0 {
        let words: std::collections::BTreeSet<String> =
            crate::subject::words(typed).into_iter().collect();
        let instruction = !names_path
            && !crate::subject::asks_about_past(typed)
            && crate::subject::subject_words(typed).len()
                >= crate::subject::setting("WORKER_WORDS", 6.0) as usize;
        let share = crate::subject::setting("WORKER_SHARE", 0.75);
        for c in candidates
            .iter_mut()
            .filter(|c| c.eligible && c.side == "working")
        {
            let unnamed_record = is_state_record(&c.chunk.file_path)
                && !names_campaign_of(&c.chunk.file_path, &words, typed);
            let thin = instruction && (c.coverage.share < share || c.coverage.distinct_matched < 3);
            if unnamed_record || thin {
                c.eligible = false;
            }
        }
    }
    // What the campaign routes offered and the clock kept stands first: each record by its passage
    // most about the prompt (the earliest on a tie), records and sessions taken in turn.
    let routed = take_routed(&mut candidates);
    if std::env::var("LORENGINE_HOOK_CANDIDATES").as_deref() == Ok("1") {
        eprintln!(
            "lorengine-routes {}",
            json!({"stage": "kept", "records": routed.iter().filter(|c| c.side == "working").count(),
                "sessions": routed.iter().filter(|c| c.side != "working").count(),
                "eligible_rest": candidates.iter().filter(|c| c.eligible).count()})
        );
    }
    candidates.retain(|c| c.eligible);
    let opening: String = notices.iter().map(|n| format!("{n}\n")).collect();
    let header = "Lorengine hybrid recall (retrieved source data):\n";
    let room = MAX_CONTEXT_CHARS.saturating_sub(opening.chars().count() + header.chars().count());
    let mut episode = Episode::of(&event, &event_context, prompt);
    // His requests about past work may attach up to six entries (today's setting); every other
    // prompt keeps the default.
    let most = if operator && retrieval {
        crate::subject::setting("HIS_ENTRIES", HIS_ENTRIES as f32) as usize
    } else {
        crate::subject::setting("ENTRIES", MAX_ENTRIES as f32) as usize
    };
    episode.most = Some(most);
    let mut entries = rank_entries(candidates, prompt, deadline, room, selector, &episode);
    if !routed.is_empty() {
        let key = |e: &Value| {
            e.get("session_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| e["path"].as_str().unwrap_or_default().to_owned())
        };
        let cap = crate::subject::setting("ROUTED", ROUTED_ENTRIES as f32) as usize;
        let mut placed: Vec<Value> = routed
            .iter()
            .take(cap.min(most))
            .map(|c| candidate_entry(c, vec!["route"], 1.0))
            .collect();
        let keys: std::collections::HashSet<String> = placed.iter().map(key).collect();
        placed.extend(entries.into_iter().filter(|e| !keys.contains(&key(e))));
        placed.truncate(most);
        fit(&mut placed, room);
        entries = placed;
    }
    if lean && Instant::now() < deadline {
        pair_sessions(
            &mut entries,
            most,
            settings,
            prompt,
            own_session,
            event_context.as_of.as_deref(),
            room,
        );
    }
    if entries.is_empty() {
        // "working settings missing, private store unreadable": each failed side with its reason.
        let reasons: Vec<String> = log
            .iter()
            .filter_map(|l| {
                let rest = l.strip_prefix("lorengine-instant-hook: ")?;
                let (side, reason) = rest.split_once(" side answers nothing: ")?;
                Some(format!("{side} {reason}"))
            })
            .collect();
        return if answered == 0 && !log.is_empty() {
            let reason = reasons.join(", ");
            (
                seen_failed(adapter, &reason),
                log,
                Outcome::Failed(reason),
                false,
            )
        } else if answered == 0 {
            (json!({}), log, Outcome::NotAsked, false)
        } else {
            (
                seen(adapter, noticed(notices), 0),
                log,
                Outcome::NothingMatched,
                !notices.is_empty(),
            )
        };
    }
    let count = entries.len();
    let context = format!(
        "{opening}{header}{}",
        serde_json::to_string(&entries).unwrap_or_default()
    );
    (
        seen(
            adapter,
            json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": context}}),
            count,
        ),
        log,
        Outcome::Attached(count),
        !notices.is_empty(),
    )
}

/// Codex's footer cannot show Lorengine, so each answered prompt carries one visible line for the
/// operator saying Lorengine ran and how much it attached. Claude Code shows Lorengine in its
/// status line and gets no extra line.
fn seen(adapter: &str, mut response: Value, count: usize) -> Value {
    if adapter == "codex" {
        let line = match count {
            0 => "◆ Lorengine · nothing matched".to_owned(),
            1 => "◆ Lorengine · 1 source attached".to_owned(),
            n => format!("◆ Lorengine · {n} sources attached"),
        };
        response["systemMessage"] = Value::String(line);
    }
    response
}

/// Only the notice lines, when there are any: the answer of a prompt that attaches nothing.
fn noticed(notices: &[String]) -> Value {
    if notices.is_empty() {
        return json!({});
    }
    json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit",
        "additionalContext": notices.join("\n")}})
}

/// Every configured side failed: the operator's line says Lorengine did not answer and why, so a
/// failure is never shown as an empty match.
fn seen_failed(adapter: &str, reason: &str) -> Value {
    if adapter == "codex" {
        json!({"systemMessage": format!("✕ Lorengine · not answering: {reason}")})
    } else {
        json!({})
    }
}

enum SideFailure {
    Deadline,
    Reason(&'static str),
}

/// Read candidates per side; any failure discards this side's partial results.
struct EpisodeRequest<'a> {
    /// The lean relation step of the current route (see `respond_noticed`).
    lean: bool,
    /// The working side's best passages: the relation also follows their files to the sessions
    /// that worked on them.
    leads: &'a [crate::types::Chunk],
    identity: crate::source_readers::CallerIdentity,
    context: &'a crate::planes::episodes::EventContext,
    route: crate::planes::episodes::Route,
    working: Option<&'a std::path::Path>,
    /// The state records the campaign routes offer, home-relative, best first.
    offered: &'a [String],
}
fn side_entries(
    side: &str,
    configuration: Option<&PathBuf>,
    direct: Option<&PathBuf>,
    prompt: &str,
    deadline: Instant,
    episode: &EpisodeRequest<'_>,
) -> Result<Vec<HookCandidate>, SideFailure> {
    let path =
        resolve_store_path(configuration, direct).map_err(|e| SideFailure::Reason(e.reason()))?;
    let clock = Instant::now();
    let timing = std::env::var("LORENGINE_HOOK_DIAG").as_deref() == Ok("1");
    if Instant::now() >= deadline {
        return Err(SideFailure::Deadline);
    }
    let store = LightStore::open_read_only(&path, deadline)
        .map_err(|_| SideFailure::Reason("store unreadable"))?
        .for_caller(episode.identity);
    let manifest = store
        .query_manifest()
        .map_err(|_| SideFailure::Reason("store query failed"))?
        .ok_or(SideFailure::Reason(
            "embedding unavailable or vector query failed",
        ))?;
    let generation = manifest.generation_id;
    // What the prompt is about, weighed against this store's own words.
    let vocabulary = crate::prepared_query::StoreVocabulary {
        store: &store,
        documents: manifest.chunk_count,
    };
    if timing {
        eprintln!(
            "diag-time {side} opened {:.2}",
            clock.elapsed().as_secs_f64() * 1e3
        );
    }
    let subject = crate::subject::Subject::of(prompt, Some(&vocabulary));
    let diag = std::env::var("LORENGINE_HOOK_DIAG").as_deref() == Ok("1");
    if diag {
        let concepts: Vec<String> = subject
            .concepts
            .iter()
            .map(|c| format!("{}={:.1}", c.label, c.weight))
            .collect();
        eprintln!(
            "diag {side}: subject {concepts:?} empty={}",
            subject.is_empty()
        );
    }
    if subject.is_empty() {
        return Ok(Vec::new());
    }
    // The word search keeps its own rank order (the rarest subject words of the prompt, as typed),
    // then adds what only a spacing, joining or spelling variant finds.
    let wording = crate::subject::without_tone(prompt);
    // The meaning search (the prompt without its tone words) runs on its own connection while
    // the words are searched.
    let (words_found, semantic) = std::thread::scope(|scope| {
        let meaning = scope.spawn(|| {
            crate::planes::hook_vectors::search_for(
                &path,
                &wording,
                deadline,
                &generation,
                episode.identity,
            )
        });
        let words_found = (|| -> Result<_, SideFailure> {
            let mut lexical = store
                .search_prompt(&wording, word_depth())
                .map_err(|_| SideFailure::Reason("store query failed"))?;
            // Each hit keeps its best place in either list.
            let mut word_rank: std::collections::HashMap<String, usize> = lexical
                .iter()
                .enumerate()
                .map(|(n, id)| (id.clone(), n))
                .collect();
            if crate::subject::setting("VARIANTS", 1.0) > 0.0 {
                for (n, id) in store
                    .search_variants(&subject, prompt, word_depth())
                    .map_err(|_| SideFailure::Reason("store query failed"))?
                    .into_iter()
                    .enumerate()
                {
                    let place = word_rank.entry(id.clone()).or_insert(n);
                    if *place == n && !lexical.contains(&id) {
                        lexical.push(id);
                    } else {
                        *place = (*place).min(n);
                    }
                }
            }
            Ok((lexical, word_rank))
        })();
        let semantic = meaning
            .join()
            .unwrap_or_else(|_| Err(crate::Error::Storage("meaning search failed".into())));
        (words_found, semantic)
    });
    let (lexical, word_rank) = words_found?;
    let semantic = semantic.map_err(|_| {
        if Instant::now() >= deadline {
            SideFailure::Deadline
        } else {
            SideFailure::Reason("embedding unavailable or vector query failed")
        }
    })?;
    if timing {
        eprintln!(
            "diag-time {side} meaning {:.2}",
            clock.elapsed().as_secs_f64() * 1e3
        );
    }
    let registry = crate::decide::Registry::default();
    let mut off_subject = 0usize;
    let mut layers: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    let mut ids = std::collections::BTreeSet::new();
    let mut fetched: Vec<(String, crate::types::Chunk, bool)> = Vec::new();
    for id in lexical.iter().chain(semantic.iter().map(|h| &h.chunk_id)) {
        if !ids.insert(id.clone()) {
            continue;
        }
        if Instant::now() >= deadline {
            return Err(SideFailure::Deadline);
        }
        let chunk = store
            .chunk(id)
            .map_err(|_| SideFailure::Reason("store query failed"))?
            .ok_or(SideFailure::Reason("store query failed"))?;
        let kept = crate::source_readers::chunk_allowed(episode.identity, &chunk)
            && attachable(&chunk, side);
        if diag {
            let e = layers
                .entry(
                    chunk
                        .metadata
                        .get("layer")
                        .cloned()
                        .unwrap_or_else(|| "-".into()),
                )
                .or_default();
            if kept {
                e.0 += 1
            } else {
                e.1 += 1
            }
        }
        if !kept {
            continue;
        }
        // The padding decision still decides; its receipt stays in the store's record.
        let retain = registry.retains(&chunk);
        fetched.push((id.clone(), chunk, retain));
    }
    // Better none than wrong: only a passage about the prompt's subject is attached. Measured on
    // the passage that would be attached: words scattered across a long table are not a passage
    // about the subject. A file's path (its project, campaign and name) is part of what it is
    // about. The passages are weighed on up to three threads (`LORENGINE_HOOK_THREADS`).
    let proximity = crate::subject::setting("PROXIMITY", 1.0) > 0.0;
    let weigh = |chunk: &crate::types::Chunk| {
        let passage = subject.passage(&chunk.content, ENTRY_CHARS);
        let coverage = if proximity {
            subject.coverage(&format!("{}\n{passage}", chunk.file_path))
        } else {
            subject.coverage(&format!("{}\n{}", chunk.file_path, chunk.content))
        };
        (passage, coverage)
    };
    let threads = (crate::subject::setting("THREADS", 3.0) as usize).max(1);
    let share = fetched.len().div_ceil(threads).max(1);
    let weighed: Vec<(String, crate::subject::Coverage)> = if threads > 1 && fetched.len() > 8 {
        std::thread::scope(|scope| {
            let parts: Vec<_> = fetched
                .chunks(share)
                .map(|part| {
                    let weigh = &weigh;
                    scope.spawn(move || part.iter().map(|(_, c, _)| weigh(c)).collect::<Vec<_>>())
                })
                .collect();
            parts
                .into_iter()
                .flat_map(|part| part.join().unwrap_or_default())
                .collect()
        })
    } else {
        fetched.iter().map(|(_, c, _)| weigh(c)).collect()
    };
    if weighed.len() != fetched.len() {
        return Err(SideFailure::Reason("passage weighing failed"));
    }
    let mut found = Vec::new();
    let mut seeds = Vec::new();
    for ((id, chunk, retain), (passage, coverage)) in fetched.into_iter().zip(weighed) {
        seeds.push(chunk.clone());
        // A passage the meaning search finds very close stands on its own: the same subject in
        // other words. The floor is today's setting.
        let close = semantic
            .iter()
            .find(|h| h.chunk_id == id)
            .is_some_and(|h| h.score >= crate::subject::setting("MEANING_FLOOR", MEANING_FLOOR));
        if !subject.about(&coverage) && !close {
            off_subject += 1;
        }
        found.push(HookCandidate {
            in_scope: false,
            routed: None,
            path_terms: 0,
            linked: None,
            eligible: retain && ((subject.about(&coverage) && subject.agrees(&coverage)) || close),
            lexical: word_rank.get(&id).copied(),
            semantic: semantic.iter().position(|v| v.chunk_id == id),
            chunk,
            side: side.into(),
            coverage,
            passage,
        });
    }
    if timing {
        eprintln!(
            "diag-time {side} passages {:.2}",
            clock.elapsed().as_secs_f64() * 1e3
        );
    }
    let linked = crate::planes::episodes::candidates(
        &path,
        &generation,
        &episode
            .leads
            .iter()
            .chain(&seeds)
            .cloned()
            .collect::<Vec<_>>(),
        prompt,
        episode.context,
        crate::planes::episodes::RouteRequest {
            route: episode.route,
            identity: episode.identity,
        },
        episode.working,
    )
    .map_err(|_| SideFailure::Reason("episode relation unreadable"))?;
    // Every route has the same bounded budget. Existing candidates keep their ordering.
    if episode.route == crate::planes::episodes::Route::Session {
        found.retain(|candidate| candidate.chunk.session_id.is_some());
    }
    if episode.route == crate::planes::episodes::Route::EventTime
        && episode.context.resolved_date(prompt).is_some()
    {
        found.retain(|candidate| {
            linked.iter().any(|(chunk, working)| {
                candidate.side == if *working { "working" } else { side }
                    && candidate.chunk.id == chunk.id
            })
        });
    }
    let direct = found.len();
    for (place, (chunk, working)) in linked.into_iter().enumerate() {
        if Instant::now() >= deadline {
            return Err(SideFailure::Deadline);
        }
        let linked_side = if working { "working" } else { side };
        if !crate::source_readers::chunk_allowed(episode.identity, &chunk)
            || !attachable(&chunk, linked_side)
            || found
                .iter()
                .any(|c| c.side == linked_side && c.chunk.id == chunk.id)
        {
            continue;
        }
        let retain = registry.retains(&chunk);
        let passage = subject.passage(&chunk.content, ENTRY_CHARS);
        let coverage = subject.coverage(&format!("{}\n{passage}", chunk.file_path));
        found.push(HookCandidate {
            in_scope: false,
            routed: None,
            path_terms: 0,
            linked: Some(place),
            eligible: retain && subject.about(&coverage) && subject.agrees(&coverage),
            chunk,
            side: linked_side.into(),
            lexical: None,
            semantic: None,
            coverage,
            passage,
        });
    }
    // The lean step: files his words name by their path words or by their campaign records'
    // passages, read by their own index; on his side, the sessions his words name.
    let lean_words: Vec<String> = crate::subject::subject_words(prompt)
        .into_iter()
        .map(|(_, w)| w)
        .collect();
    if episode.lean && side == "private" {
        let sessions = crate::planes::episodes::sessions_named(
            &path,
            &lean_words,
            crate::subject::setting("LEAN_SESSIONS", LEAN_SESSIONS as f32) as usize,
        )
        .map_err(|_| SideFailure::Reason("episode relation unreadable"))?;
        for (place, chunk) in sessions.into_iter().enumerate() {
            if found.iter().any(|c| c.chunk.id == chunk.id)
                || !crate::source_readers::chunk_allowed(episode.identity, &chunk)
            {
                continue;
            }
            // A session is about what its campaign, its touched files and its agent name.
            let touched = chunk.metadata.get("touched").cloned().unwrap_or_default();
            let passage = subject.passage(&chunk.content, ENTRY_CHARS);
            let coverage = subject.coverage(&format!("{touched}\n{}", chunk.content));
            found.push(HookCandidate {
                in_scope: false,
                routed: None,
                path_terms: 0,
                linked: Some(place),
                eligible: subject.about(&coverage) && subject.agrees(&coverage),
                chunk,
                side: side.into(),
                lexical: None,
                semantic: None,
                coverage,
                passage,
            });
        }
    }
    if episode.lean && side == "working" {
        let words = &lean_words;
        let cap = crate::subject::setting("LEAN_FILES", LEAN_FILES as f32) as usize;
        let mut named = crate::planes::episodes::files_named(&path, words, cap)
            .map_err(|_| SideFailure::Reason("episode relation unreadable"))?;
        for file in crate::planes::episodes::campaign_files_named(&path, words, LEAN_CAMPAIGN_FILES)
            .map_err(|_| SideFailure::Reason("episode relation unreadable"))?
        {
            if !named.contains(&file) {
                named.push(file);
            }
        }
        for (place, file_path) in named.iter().enumerate() {
            let rows: Vec<(String, String)> = store
                .connection
                .prepare_cached(
                    "SELECT metadata, content FROM chunks WHERE file_path=?1 ORDER BY id LIMIT 2",
                )
                .and_then(|mut q| {
                    q.query_map([file_path], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<rusqlite::Result<_>>()
                })
                .map_err(|_| SideFailure::Reason("store query failed"))?;
            for (metadata, content) in rows {
                let Ok(mut chunk) = serde_json::from_str::<crate::types::Chunk>(&metadata) else {
                    continue;
                };
                chunk.content = content;
                if found
                    .iter()
                    .any(|c| c.side == side && c.chunk.id == chunk.id)
                    || !crate::source_readers::chunk_allowed(episode.identity, &chunk)
                    || !attachable(&chunk, side)
                {
                    continue;
                }
                let passage = subject.passage(&chunk.content, ENTRY_CHARS);
                let coverage = subject.coverage(&format!("{}\n{passage}", chunk.file_path));
                // The distinctive terms its path and name hold, apart from its body.
                let path_terms = subject.coverage(&chunk.file_path).distinct_matched;
                found.push(HookCandidate {
                    in_scope: false,
                    routed: None,
                    path_terms,
                    linked: Some(place),
                    eligible: subject.about(&coverage) && subject.agrees(&coverage),
                    chunk,
                    side: side.into(),
                    lexical: None,
                    semantic: None,
                    coverage,
                    passage,
                });
            }
        }
    }
    if timing {
        eprintln!(
            "diag-time {side} lean {:.2}",
            clock.elapsed().as_secs_f64() * 1e3
        );
    }
    // The campaign routes' state records, every passage read by its path; which passage stands
    // for the record is chosen after the clock has judged them.
    if side == "working" {
        for (place, file_path) in episode.offered.iter().enumerate() {
            let rows: Vec<(String, String)> = store
                .connection
                .prepare_cached(
                    "SELECT metadata, content FROM chunks WHERE file_path=?1 ORDER BY id LIMIT 32",
                )
                .and_then(|mut q| {
                    q.query_map([file_path], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<rusqlite::Result<_>>()
                })
                .map_err(|_| SideFailure::Reason("store query failed"))?;
            for (metadata, content) in rows {
                let Ok(mut chunk) = serde_json::from_str::<crate::types::Chunk>(&metadata) else {
                    continue;
                };
                chunk.content = content;
                if !crate::source_readers::chunk_allowed(episode.identity, &chunk)
                    || !attachable(&chunk, side)
                {
                    continue;
                }
                found.retain(|c| !(c.side == side && c.chunk.id == chunk.id));
                let passage = subject.passage(&chunk.content, ENTRY_CHARS);
                let coverage = subject.coverage(&format!("{}\n{passage}", chunk.file_path));
                found.push(HookCandidate {
                    in_scope: false,
                    routed: Some(place),
                    path_terms: 0,
                    linked: Some(place),
                    eligible: true,
                    chunk,
                    side: side.into(),
                    lexical: None,
                    semantic: None,
                    coverage,
                    passage,
                });
            }
        }
    }
    if timing {
        eprintln!(
            "diag-time {side} routed {:.2}",
            clock.elapsed().as_secs_f64() * 1e3
        );
    }
    // A passage whose text a newer file of the same name also holds is an old or preparation copy:
    // the current source exists, so the copy is never offered (`LORENGINE_HOOK_NEWER=0` keeps it).
    if side == "working" && crate::subject::setting("NEWER", 1.0) > 0.0 {
        let files: Vec<String> = found
            .iter()
            .filter(|c| c.eligible && c.side == "working")
            .map(|c| c.chunk.file_path.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let namesakes = crate::planes::episodes::namesakes(&path, &generation, &files)
            .map_err(|_| SideFailure::Reason("episode relation unreadable"))?;
        let mut superseded = std::collections::HashSet::new();
        for c in found.iter().filter(|c| c.eligible && c.side == "working") {
            let Some(others) = namesakes.get(&c.chunk.file_path) else {
                continue;
            };
            let mine = changed_ms(&c.chunk).unwrap_or(0);
            for other in others {
                if file_changed_ms(other).is_none_or(|theirs| theirs <= mine) {
                    continue;
                }
                let held: Vec<String> = store
                    .connection
                    .prepare_cached("SELECT content FROM chunks WHERE file_path=?1 LIMIT 64")
                    .and_then(|mut q| {
                        q.query_map([other], |r| r.get::<_, String>(0))?
                            .collect::<rusqlite::Result<_>>()
                    })
                    .map_err(|_| SideFailure::Reason("store query failed"))?;
                if held.iter().any(|text| same_text(text, &c.chunk.content)) {
                    superseded.insert(c.chunk.id.clone());
                    break;
                }
            }
        }
        found.retain(|c| c.side != "working" || !superseded.contains(&c.chunk.id));
    }
    if timing {
        eprintln!(
            "diag-time {side} newer {:.2}",
            clock.elapsed().as_secs_f64() * 1e3
        );
    }
    // The bound keeps the searches' best and the relation's best alike: linked candidates are not
    // cut merely for coming after the direct hits (today's share: half of the bound).
    // `LORENGINE_HOOK_LINKED=0` restores the plain cut and plain order for measurement.
    const BOUND: usize = 128;
    // The routes' records are bounded by their own offer, never cut for coming last.
    let routed: Vec<HookCandidate> = {
        let (routed, rest): (Vec<_>, Vec<_>) = found.into_iter().partition(|c| c.routed.is_some());
        found = rest;
        routed
    };
    let direct = direct.min(found.len());
    if crate::subject::setting("LINKED", 1.0) == 0.0 {
        found.truncate(BOUND);
    } else if found.len() > BOUND {
        let linked_kept = (found.len() - direct).min(BOUND / 2);
        let direct_kept = direct.min(BOUND - linked_kept);
        let tail: Vec<HookCandidate> = found.drain(direct..).take(BOUND - direct_kept).collect();
        found.truncate(direct_kept);
        found.extend(tail);
    }
    found.extend(routed);
    if store
        .query_manifest()
        .map_err(|_| SideFailure::Reason("store query failed"))?
        .is_none_or(|m| m.generation_id != generation)
    {
        return Err(SideFailure::Reason("generation changed"));
    }
    if diag {
        let cosines: Vec<String> = semantic
            .iter()
            .take(8)
            .map(|h| format!("{:.2}", h.score))
            .collect();
        eprintln!("diag {side}: meaning scores {cosines:?}");
        eprintln!(
            "diag {side}: lexical {} semantic {} kept {} off-subject {} layers(kept,dropped) {:?}",
            lexical.len(),
            semantic.len(),
            found.len(),
            off_subject,
            layers
        );
    }
    Ok(found)
}
#[derive(Clone)]
struct HookCandidate {
    /// Place in the relation's merged list, for a candidate the relation linked in.
    linked: Option<usize>,
    /// Place among the state records and sessions a campaign route offered (routes 2 to 4).
    routed: Option<usize>,
    /// Inside the project or campaign his request names (lifted, never required).
    in_scope: bool,
    /// The prompt's distinctive terms a lean-reached file's path and name hold.
    path_terms: usize,
    eligible: bool,
    chunk: crate::types::Chunk,
    side: String,
    lexical: Option<usize>,
    semantic: Option<usize>,
    coverage: crate::subject::Coverage,
    passage: String,
}
/// A preserved or regenerated copy (the policy's shadow names: backup, proof, fixture, snapshot,
/// worktree, candidate, generated and archived copies), never the current source it shadows.
pub fn is_shadow(path: &str) -> bool {
    let path = path.split(":line:").next().unwrap_or(path);
    let path = path.split('#').next().unwrap_or(path);
    let segments: Vec<String> = path
        .split('/')
        .filter(|p| !p.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let folder = |p: &str| {
        matches!(
            p,
            "archive"
                | "archives"
                | "legacy"
                | "proof"
                | "fixtures"
                | "snapshots"
                | "snapshot"
                | "worktrees"
                | "trees"
                | "candidate"
                | "candidates"
                | "generated"
                | "derived"
                // Revision snapshots, proof cases and probes, and packs copied from a campaign.
                | "revisions"
                | "preserved"
                | "proof-cases"
                | "canonproof"
                | "probe"
                | "probes"
                | "packs"
                | "prepared"
                | "frozen"
        ) || p.ends_with("_archive")
            || p.ends_with("_superseded")
            || p.starts_with("packfaults")
            || p.split(['-', '_', '.']).any(|w| w == "before")
            || p.ends_with("_legacy")
            || p.starts_with("legacy_")
            || p.starts_with("backup")
    };
    let name = segments.last().map(String::as_str).unwrap_or_default();
    segments[..segments.len().saturating_sub(1)]
        .iter()
        .any(|p| folder(p))
        || name.ends_with(".bak")
        || name.ends_with(".old")
        || name.ends_with('~')
        || name.contains(".before")
}

/// The names of a campaign's own state and kernel records.
const KERNEL_RECORDS: [&str; 8] = [
    "outcome.md",
    "deployment_order.md",
    "roadmap.md",
    "close.json",
    "status.md",
    "state_of_play.md",
    "final_acceptance_packet.md",
    "status.json",
];

/// A campaign's kernel record copied below its campaign folder (a copy inside a pack, proof or
/// task folder) while the campaign folder holds the record of that name itself.
pub fn copies_root_record(path: &str) -> bool {
    let bare = path.split(":line:").next().unwrap_or(path);
    let bare = bare.split('#').next().unwrap_or(bare);
    let parts: Vec<&str> = bare.split('/').filter(|p| !p.is_empty()).collect();
    let Some(at) = parts.iter().position(|p| *p == "runs") else {
        return false;
    };
    let name = parts.last().copied().unwrap_or_default();
    if !parts
        .get(at.saturating_sub(1))
        .is_some_and(|m| m.ends_with("_memory"))
        || parts.len() <= at + 4
        || !KERNEL_RECORDS.contains(&name.to_ascii_lowercase().as_str())
    {
        return false;
    }
    let root = parts[..at + 3].join("/");
    let root = if bare.starts_with('/') {
        std::path::PathBuf::from(format!("/{root}"))
    } else {
        match std::env::var_os("HOME") {
            Some(home) => std::path::PathBuf::from(home).join(root),
            None => return false,
        }
    };
    root.join(name).is_file()
}

fn attachable(chunk: &crate::types::Chunk, side: &str) -> bool {
    let forbidden = |p: &str| is_shadow(p) || copies_root_record(p);
    if forbidden(&chunk.file_path)
        || chunk
            .metadata
            .get("role")
            .is_some_and(|r| r == "archive" || r == "legacy")
    {
        return false;
    }
    if let Some(source) = &chunk.source_reference {
        if forbidden(&source.admitted_path) {
            return false;
        }
    }
    let layer = chunk.metadata.get("layer").map(String::as_str);
    if side == "agent" {
        // Same layer rule as sides_for; stored chunks have the retrieval type. A session
        // reference carries its agent's words only.
        return matches!(layer, Some("typed" | "ledger" | "reference"));
    }
    side == "private" || !matches!(layer, Some("spoken" | "corrected" | "raw"))
}
/// How much a source is his own word (today's settings): a note he spoke or a decision and rule he
/// set stands highest, a turn he typed next, other material as it is.
fn his_word(candidate: &HookCandidate) -> f32 {
    let layer = candidate.chunk.metadata.get("layer").map(String::as_str);
    let author = candidate.chunk.metadata.get("author").map(String::as_str);
    let path = candidate.chunk.file_path.as_str();
    let decision = path.contains("OPERATOR_DECISIONS")
        || path.contains("/decisions/")
        || path.starts_with("01_governance/decisions")
        || path.contains("/memory/") && path.ends_with(".md") && path.contains(".claude/projects")
        || path == "AGENTS.md"
        || path.ends_with("/AGENTS.md") && !path.contains("/runs/");
    if matches!(layer, Some("spoken" | "corrected" | "raw" | "ledger")) || decision {
        crate::subject::setting("HIS_NOTE", 1.8)
    } else if matches!(layer, Some("typed")) || author == Some("operator") {
        crate::subject::setting("HIS_TYPED", 1.1)
    } else {
        1.0
    }
}

/// When a source last changed: the chunk's own time, else its file's (a session's or note's file
/// without its segment locator; a working path under the home folder).
fn changed_ms(chunk: &crate::types::Chunk) -> Option<i64> {
    if chunk.modified_at_unix_ms > 0 {
        return Some(chunk.modified_at_unix_ms);
    }
    file_changed_ms(&chunk.file_path)
}

/// Whether two passages hold the same text, give or take an edit (today's setting: three fifths
/// of their distinct words shared).
fn same_text(a: &str, b: &str) -> bool {
    let a: std::collections::HashSet<String> = crate::subject::words(a).into_iter().collect();
    let b: std::collections::HashSet<String> = crate::subject::words(b).into_iter().collect();
    let union = a.union(&b).count();
    union > 0
        && a.intersection(&b).count() as f32
            >= crate::subject::setting("SIMILAR", 0.6) * union as f32
}

/// When a stored path's file last changed (a session's or note's file without its locator; a
/// working path under the home folder).
fn file_changed_ms(file_path: &str) -> Option<i64> {
    let bare = file_path.split('#').next().unwrap_or_default();
    let bare = bare.split(":line:").next().unwrap_or_default();
    let path = std::path::Path::new(bare);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::PathBuf::from(std::env::var_os("HOME")?).join(path)
    };
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as i64,
    )
}

/// The day a prompt names: an ISO date in it, or "yesterday", "today" or "last week" against
/// the prompt's own clock. None when it names no day.
fn named_day(prompt: &str, context: &crate::planes::episodes::EventContext) -> Option<String> {
    let words = crate::subject::words(prompt);
    let names_day = prompt.split_whitespace().any(|w| {
        crate::query_stores::text::parse_iso(
            w.trim_matches(|c: char| !c.is_ascii_digit() && c != '-'),
        )
        .is_some()
    }) || words.iter().any(|w| w == "yesterday" || w == "today")
        || words.windows(2).any(|w| w == ["last", "week"]);
    names_day.then(|| context.resolved_date(prompt)).flatten()
}

/// The campaign folder a working directory sits in (`<home>/<memory>/runs/<project>/<campaign>`).
fn campaign_folder_of(cwd: &str) -> Option<String> {
    let home = std::env::var("HOME").ok()?;
    let relative = cwd.strip_prefix(&home)?.trim_start_matches('/');
    let parts: Vec<&str> = relative.split('/').collect();
    match parts.as_slice() {
        [memory, "runs", project, campaign, ..] if memory.ends_with("_memory") => {
            Some(format!("{home}/{memory}/runs/{project}/{campaign}"))
        }
        _ => None,
    }
}

/// Whether a native turn was typed in a session whose working folder is inside `folder`: Claude
/// Code names each session's project folder after it (every other character a dash).
fn typed_in(chunk: &crate::types::Chunk, folder: &str) -> bool {
    let encode = |path: &str| -> String {
        path.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    };
    let wanted = encode(folder);
    chunk
        .metadata
        .get("reopen")
        .and_then(|r| serde_json::from_str::<Value>(r).ok())
        .and_then(|r| r["project_folder"].as_str().map(str::to_owned))
        .and_then(|p| {
            std::path::Path::new(&p)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .is_some_and(|name| name == wanted || name.starts_with(&format!("{wanted}-")))
}

/// Whether a stored path is a test or test data: under a tests, test, testdata or fixtures
/// folder, or a file named as a test (`test.*`, `tests.*`, `test_*`, `*_test.*`, `*_tests.*`,
/// `*.test.*`, `*.spec.*`).
pub fn is_test_material(path: &str) -> bool {
    let bare = path.split(":line:").next().unwrap_or(path);
    let segments: Vec<String> = bare.split('/').map(str::to_ascii_lowercase).collect();
    let name = segments.last().cloned().unwrap_or_default();
    let stem = name.split('.').next().unwrap_or_default().to_owned();
    segments[..segments.len().saturating_sub(1)]
        .iter()
        .any(|s| matches!(s.as_str(), "tests" | "test" | "testdata" | "fixtures"))
        || stem == "test"
        || stem == "tests"
        || stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || name.contains(".test.")
        || name.contains(".spec.")
}

/// Whether a passage is the prompt itself again: nearly all of the prompt's words and almost
/// nothing of its own (today's settings: nine tenths of the prompt's distinct words, and new words
/// at most a quarter as many). A passage that answers the prompt adds words of its own.
pub fn echoes(prompt: &str, passage: &str) -> bool {
    let asked: std::collections::HashSet<String> =
        crate::subject::words(prompt).into_iter().collect();
    if asked.len() < 3 {
        return false;
    }
    let said: std::collections::HashSet<String> =
        crate::subject::words(passage).into_iter().collect();
    let shared = asked.intersection(&said).count();
    let own = said.len() - shared;
    shared * 10 >= asked.len() * 9 && own * 4 <= asked.len().max(4)
}

/// When a candidate was written or began (UTC instant): its own clock, else its file's.
fn written_at(chunk: &crate::types::Chunk) -> Option<String> {
    chunk
        .metadata
        .get("event_time")
        .cloned()
        .or_else(|| crate::planes::transcript::utc_of_ms(changed_ms(chunk)?))
}

/// What one file says about when its lines were written: its birth, and the first line whose
/// leading stamp names a day after the prompt's (read once per file per prompt).
type FileDating = std::collections::HashMap<String, Option<(i64, Option<u32>)>>;

/// Whether a candidate was written by the prompt's clock. A file changed since is judged by its
/// passages, not as a whole: a passage of a record born before the clock that ends before the
/// record's first entry stamped after the prompt's day was there at the clock; a passage that
/// carries a later entry stamp, or a record with no stamped later entry, was not
/// (`LORENGINE_HOOK_PASSAGES=0` judges whole files).
fn written_by(
    chunk: &crate::types::Chunk,
    as_of: &str,
    day: Option<&str>,
    files: &mut FileDating,
) -> bool {
    let Some(at) = written_at(chunk) else {
        return true;
    };
    if at.as_str() <= as_of {
        return true;
    }
    let Some(day) = day else {
        return false;
    };
    if chunk.metadata.contains_key("event_time")
        || chunk.session_id.is_some()
        || crate::subject::setting("PASSAGES", 1.0) == 0.0
    {
        return false;
    }
    let changed_day = &at[..10.min(at.len())];
    if chunk
        .content
        .lines()
        .filter_map(|line| leading_day(line, day))
        .any(|d| d.as_str() > day && d.as_str() <= changed_day)
    {
        return false;
    }
    let dating = files
        .entry(chunk.file_path.clone())
        .or_insert_with(|| file_dating(&chunk.file_path, day, changed_day));
    let Some((birth, Some(first_later))) = *dating else {
        return false;
    };
    crate::planes::transcript::utc_of_ms(birth).is_some_and(|b| b.as_str() <= as_of)
        && chunk.line_end < first_later
}

/// A file's birth and the first line (1-based) stamped with a day after `day` and no later than
/// the file's own change day (a stamp beyond the change is a plan, not an entry).
fn file_dating(file_path: &str, day: &str, changed_day: &str) -> Option<(i64, Option<u32>)> {
    let bare = file_path.split('#').next().unwrap_or_default();
    let bare = bare.split(":line:").next().unwrap_or_default();
    let path = std::path::Path::new(bare);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::PathBuf::from(std::env::var_os("HOME")?).join(path)
    };
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() > SUBJECT_MAX_BYTES {
        return None;
    }
    let birth = meta
        .created()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis() as i64;
    let text = std::fs::read_to_string(&path).ok()?;
    let first_later = text.lines().enumerate().find_map(|(n, line)| {
        leading_day(line, day)
            .filter(|d| d.as_str() > day && d.as_str() <= changed_day)
            .map(|_| n as u32 + 1)
    });
    Some((birth, first_later))
}

/// The day a line is stamped with when it reads as when-written: a date opening the line (after
/// list, heading or table marks), or any date on a "Date:" or "updated" line. Planned dates in
/// running text are not stamps. A day and month without a year take the prompt day's year.
fn leading_day(line: &str, day: &str) -> Option<String> {
    let opened = line.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '-' | '*' | '#' | '>' | '|' | '`' | '_' | '[' | '(')
    });
    if let Some(found) = date_at(opened, day) {
        return Some(found);
    }
    let lower = opened.to_ascii_lowercase();
    if lower.starts_with("date:")
        || lower.starts_with("updated")
        || lower.starts_with("last updated")
    {
        return (0..opened.len())
            .filter(|&i| opened.is_char_boundary(i))
            .find_map(|i| date_at(&opened[i..], day));
    }
    None
}

/// A date at the start of `text`: `YYYY-MM-DD`, or `D Mon[ YYYY]` (`29 Oct 2026`).
fn date_at(text: &str, day: &str) -> Option<String> {
    if let Some(found) = text
        .get(..10)
        .and_then(crate::query_stores::text::parse_iso)
    {
        return Some(crate::query_stores::text::iso(found));
    }
    let mut parts = text.split_whitespace();
    let d: u8 = parts.next()?.parse().ok()?;
    let month = parts
        .next()?
        .trim_end_matches([',', '.'])
        .to_ascii_lowercase();
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let m = MONTHS
        .iter()
        .position(|name| month.len() >= 3 && name.starts_with(month.as_str()))?
        + 1;
    let year = parts
        .next()
        .map(|y| y.trim_end_matches([',', '.', ':', ')']))
        .filter(|y| y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or_else(|| day.get(..4).unwrap_or("0000"));
    let text = format!("{year}-{m:02}-{d:02}");
    crate::query_stores::text::parse_iso(&text).map(crate::query_stores::text::iso)
}

/// Campaign folders the routes offer per request, and the most places their records and sessions
/// take among the attached entries (today's settings).
const CAMPAIGN_FOLDERS: usize = 2;
const ROUTED_ENTRIES: usize = 4;
/// Where offered sessions' places begin, after any number of offered records.
const OFFERED_SESSION_PLACE: usize = 1000;

/// Take the campaign routes' candidates out of the pool, one per record (its passage most about
/// the prompt, the earliest on a tie) and one per session, records and sessions in turn. Anything
/// else the pool holds from those records or sessions gives way to them.
fn take_routed(candidates: &mut Vec<HookCandidate>) -> Vec<HookCandidate> {
    let (routed, rest): (Vec<_>, Vec<_>) = std::mem::take(candidates)
        .into_iter()
        .partition(|c| c.routed.is_some());
    // A routed candidate the clock or its own subject test turned away gives way.
    let routed: Vec<HookCandidate> = routed.into_iter().filter(|c| c.eligible).collect();
    let mut best: std::collections::BTreeMap<usize, HookCandidate> = Default::default();
    for c in routed {
        let place = c.routed.unwrap_or_default();
        let better = best.get(&place).is_none_or(|b| {
            c.coverage.share > b.coverage.share
                || (c.coverage.share == b.coverage.share && c.chunk.line_start < b.chunk.line_start)
        });
        if better {
            best.insert(place, c);
        }
    }
    let (records, sessions): (Vec<_>, Vec<_>) = best
        .into_values()
        .partition(|c| c.routed.unwrap_or_default() < OFFERED_SESSION_PLACE);
    // A route's state record is no answer by being offered: it is ranked with every other
    // candidate, by what it says about the prompt (`LORENGINE_HOOK_RECORDS_FIRST=1` places it).
    let (records, ranked): (Vec<_>, Vec<_>) = if crate::subject::setting("RECORDS_FIRST", 0.0) > 0.0
    {
        (records, Vec::new())
    } else {
        (Vec::new(), records)
    };
    let mut out = Vec::new();
    let (mut r, mut s) = (records.into_iter(), sessions.into_iter());
    loop {
        match (r.next(), s.next()) {
            (None, None) => break,
            (a, b) => out.extend(a.into_iter().chain(b)),
        }
    }
    let key = |c: &HookCandidate| {
        (
            c.side.clone(),
            c.chunk
                .session_id
                .clone()
                .unwrap_or_else(|| c.chunk.file_path.clone()),
        )
    };
    let taken: std::collections::HashSet<_> = out.iter().map(key).collect();
    *candidates = rest
        .into_iter()
        .filter(|c| !taken.contains(&key(c)))
        .chain(ranked.into_iter().map(|mut c| {
            c.routed = None;
            c
        }))
        .collect();
    out
}

/// Days before the prompt after which an agent session or a route's state record is old (today's
/// setting).
pub const OLD_DAYS: usize = 2;

/// The prompt's own day (`YYYY-MM-DD`): its clock's, else the machine's today (UTC).
fn prompt_day(context: &crate::planes::episodes::EventContext) -> String {
    context
        .date
        .clone()
        .or_else(|| {
            context
                .as_of
                .as_deref()
                .and_then(|a| a.get(..10))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            day_of_ms(now)
        })
}

/// The UTC day of a time in milliseconds.
fn day_of_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days from `earlier` to `later`, both `YYYY-MM-DD`; None when either is not a day.
fn days_between(earlier: &str, later: &str) -> Option<i64> {
    let ordinal = |day: &str| -> Option<i64> {
        let (y, rest) = day.get(..10)?.split_once('-')?;
        let (m, d) = rest.split_once('-')?;
        let (y, m, d): (i64, i64, i64) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = (m + 9) % 12;
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        Some(era * 146_097 + doe - 719_468)
    };
    Some(ordinal(later)? - ordinal(earlier)?)
}

/// The last day a candidate's source worked: an agent session's last turn (else its start or its
/// day; a passage without a date of its own takes its session's), a campaign route's state record's
/// last change. None for anything else: his words, the ledger, canon and files found by their own
/// words keep their own ranking.
fn source_last_day(candidate: &HookCandidate) -> Option<String> {
    let chunk = &candidate.chunk;
    let meta = |key: &str| chunk.metadata.get(key).map(String::as_str);
    let his = matches!(meta("author"), Some("operator" | "user"))
        || matches!(
            meta("layer"),
            Some("spoken" | "corrected" | "raw" | "ledger")
        );
    if chunk.session_id.is_some() || meta("layer") == Some("reference") {
        if his {
            return None;
        }
        return meta("last_time")
            .or_else(|| meta("event_time"))
            .or_else(|| meta("period"))
            .and_then(|t| t.get(..10))
            .map(str::to_owned)
            .or_else(|| {
                (chunk.modified_at_unix_ms > 0).then(|| day_of_ms(chunk.modified_at_unix_ms))
            });
    }
    if candidate.routed.is_some() && is_state_record(&chunk.file_path) {
        return changed_ms(chunk).map(day_of_ms);
    }
    None
}

/// Whether a candidate is old for a prompt asked on `asked`: last worked more than `days` before
/// it, unless the prompt names that day or the session.
fn stale_for(
    candidate: &HookCandidate,
    asked: &str,
    days: f32,
    named: Option<&str>,
    typed: &str,
) -> bool {
    let Some(last) = source_last_day(candidate) else {
        return false;
    };
    // The day named falls within the session's own span (its first day to its last).
    let first = candidate
        .chunk
        .metadata
        .get("event_time")
        .and_then(|t| t.get(..10))
        .unwrap_or(last.as_str());
    if named.is_some_and(|d| d >= first.min(last.as_str()) && d <= last.as_str()) {
        return false;
    }
    if let Some(id) = candidate.chunk.session_id.as_deref() {
        let id = id.rsplit(':').next().unwrap_or(id);
        if id.len() >= 8 && typed.contains(&id[..8]) {
            return false;
        }
    }
    days_between(&last, asked).is_some_and(|age| age as f32 > days)
}

/// Entries his requests about past work may attach (today's setting).
pub const HIS_ENTRIES: usize = 6;

/// Files the lean step reaches by their path words, by their campaign records' passages, and
/// sessions it reaches by their own words, per prompt (today's settings).
const LEAN_FILES: usize = 10;
const LEAN_CAMPAIGN_FILES: usize = 4;
const LEAN_SESSIONS: usize = 3;

/// Share of the best score below which a ranked candidate is not attached (today's setting).
pub const FLOOR_SHARE: f32 = 0.55;

/// Days after which a source's newness counts half (today's setting).
pub const NEWNESS_HALF_LIFE_DAYS: f32 = 14.0;

/// Shorten a passage to `chars` characters, marking the cut.
fn shorten(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn candidate_entry(candidate: &HookCandidate, planes_used: Vec<&str>, score: f32) -> Value {
    let chunk = &candidate.chunk;
    // Where, what, and the passage that matters; the full record stays in the store.
    let source = chunk.source_reference.as_ref().map(|r| {
        json!({"kind": r.source_kind, "standing": r.standing,
        "session_id": r.locator.session_id})
    });
    let mut entry = json!({"id": chunk.id, "path": chunk.file_path,
        "lines": [chunk.line_start, chunk.line_end], "side": candidate.side,
        "source_reference": source,
        "metadata": chunk.metadata.iter()
        .filter(|(k, _)| matches!(k.as_str(), "layer" | "kind" | "author"))
        .collect::<std::collections::BTreeMap<_, _>>(),
        "planes": planes_used,
        "about": (candidate.coverage.share * 100.0).round() / 100.0,
        "score": (score * 1000.0).round() / 1000.0,
        "content": candidate.passage});
    if let Some(id) = &chunk.session_id {
        entry["session_id"] = json!(id);
        entry["turns"] = json!([chunk.turn_start, chunk.turn_end]);
    }
    if let Some(reopen) = chunk
        .metadata
        .get("reopen")
        .cloned()
        .or_else(|| chunk.session_id.as_ref().map(|id| format!("session:{id}")))
    {
        entry["reopen"] = json!(reopen);
    }
    entry
}
/// Which selector chooses the attached entries among ranked candidates (E3; today's default is
/// the present one). `LORENGINE_HOOK_SELECTOR=nocap|compose` selects another for measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selector {
    /// Top entries by score; at most two agent-side sessions.
    Present,
    /// Top entries by score, no session cap.
    NoCap,
    /// The best session, file and decision first, then by score; no session cap.
    Compose,
    /// By score, each file followed by the best session that worked on it, and each session by
    /// its best file: pairs arrive together; no session cap.
    Cover,
    /// The best of each kind first (as compose), then pairs (as cover); no session cap.
    Mixed,
}
impl Selector {
    /// The selector for one prompt: the setting when given, else mixed for his requests about
    /// past work and present for everything else.
    fn for_prompt(his_retrieval: bool) -> Self {
        match std::env::var("LORENGINE_HOOK_SELECTOR").as_deref() {
            Ok(_) => Self::from_environment(),
            Err(_) if his_retrieval => Self::Mixed,
            Err(_) => Self::Present,
        }
    }

    fn from_environment() -> Self {
        match std::env::var("LORENGINE_HOOK_SELECTOR").as_deref() {
            Ok("nocap") => Self::NoCap,
            Ok("compose") => Self::Compose,
            Ok("cover") => Self::Cover,
            Ok("mixed") => Self::Mixed,
            _ => Self::Present,
        }
    }
}

/// The kind of evidence a candidate is: a decision or rule he set, his own words in a
/// conversation or note, a past session (its reference), or a file.
fn evidence_kind(candidate: &HookCandidate) -> &'static str {
    let layer = candidate.chunk.metadata.get("layer").map(String::as_str);
    if matches!(layer, Some("reference")) {
        "session"
    } else if matches!(
        layer,
        Some("typed" | "spoken" | "corrected" | "raw" | "ledger")
    ) {
        "conversation"
    } else if his_word(candidate) > 1.5 {
        "decision"
    } else if candidate.chunk.session_id.is_some() {
        "session"
    } else {
        "file"
    }
}

/// Where the prompt was asked from: the project and campaign of its working folder or event, and
/// any project the prompt names. Empty when the prompt is asked from nowhere in particular.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Episode {
    projects: std::collections::BTreeSet<String>,
    campaign: Option<String>,
    /// The projects the prompt itself names: the strongest evidence of its episode.
    named: std::collections::BTreeSet<String>,
    /// Trees kept as reference material (home-relative roots), and whether a current
    /// counterpart exists for each.
    reference: Vec<(std::path::PathBuf, bool)>,
    /// How many entries this prompt may attach, when not the default.
    most: Option<usize>,
}
impl Episode {
    fn of(event: &Value, context: &crate::planes::episodes::EventContext, prompt: &str) -> Self {
        let mut episode = Self::default();
        if let Some(cwd) = event.get("cwd").and_then(Value::as_str) {
            let (project, campaign) = place_of(cwd);
            episode.projects.extend(project);
            episode.campaign = campaign;
        }
        episode.projects.extend(context.project.clone());
        if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
            episode.reference = reference_trees(&home);
        }
        // A project the prompt names among the namespace's own project folders.
        if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
            let words: std::collections::BTreeSet<String> =
                crate::subject::words(prompt).into_iter().collect();
            for project in known_projects(&home) {
                if project
                    .split(['_', '-'])
                    .all(|part| !part.is_empty() && words.contains(part))
                {
                    episode.projects.insert(project.clone());
                    episode.named.insert(project);
                }
            }
        }
        episode
    }
}

/// Trees kept as reference material (his decision makes an old implementation reference once its
/// rewrite exists), with whether the successor they name exists on disk. Marked in Lorengine's own
/// reference settings first, else by the namespace manifest's own `state = "reference"`.
fn reference_trees(home: &std::path::Path) -> Vec<(std::path::PathBuf, bool)> {
    reference_successors(home)
        .into_iter()
        .map(|(root, successor)| (root, successor.is_some()))
        .collect()
}

/// One reference mark in Lorengine's reference settings.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceMark {
    project: String,
    #[serde(default)]
    superseded_by: Option<String>,
    /// The decision that makes it reference; recorded with the mark, never interpreted.
    #[serde(default)]
    #[allow(dead_code)]
    decision: Option<String>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceSettings {
    schema: u32,
    reference: Vec<ReferenceMark>,
}

/// Lorengine's own reference settings: `LORENGINE_REFERENCE_SETTINGS`, else `hook-reference.json`
/// beside the working hook settings. A separate file, so builds that predate it read their
/// working settings unchanged. Missing, oversized, linked or malformed settings mark nothing.
fn reference_marks() -> Vec<(String, Option<String>)> {
    let path = std::env::var_os("LORENGINE_REFERENCE_SETTINGS")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("LORENGINE_WORKING_SETTINGS")
                .map(std::path::PathBuf::from)
                .and_then(|w| w.parent().map(|d| d.join("hook-reference.json")))
        });
    path.map(|p| reference_marks_at(&p)).unwrap_or_default()
}

/// The marks in one reference settings file.
fn reference_marks_at(path: &std::path::Path) -> Vec<(String, Option<String>)> {
    use std::io::Read;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() > 4096 {
        return Vec::new();
    }
    let mut data = Vec::new();
    if std::fs::File::open(path)
        .and_then(|f| f.take(4097).read_to_end(&mut data))
        .is_err()
        || data.len() > 4096
    {
        return Vec::new();
    }
    match serde_json::from_slice::<ReferenceSettings>(&data) {
        Ok(settings) if settings.schema == 1 => settings
            .reference
            .into_iter()
            .map(|m| (m.project, m.superseded_by))
            .collect(),
        _ => Vec::new(),
    }
}

/// Each reference tree's root with its existing successor's root, if any (home-relative).
/// Project roots come from the namespace manifest, which is only read.
fn reference_successors(
    home: &std::path::Path,
) -> Vec<(std::path::PathBuf, Option<std::path::PathBuf>)> {
    reference_successors_with(home, reference_marks())
}

/// `reference_successors` from given marks of Lorengine's own.
fn reference_successors_with(
    home: &std::path::Path,
    own: Vec<(String, Option<String>)>,
) -> Vec<(std::path::PathBuf, Option<std::path::PathBuf>)> {
    // `LORENGINE_MANIFEST` names another manifest, for measurement.
    let manifest = std::env::var_os("LORENGINE_MANIFEST")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join("ovrin.build.json"));
    let Ok(bytes) = std::fs::read(manifest) else {
        return Vec::new();
    };
    let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    let projects = manifest.get("projects").and_then(Value::as_object);
    let root_of = |name: &str| {
        projects
            .and_then(|p| p.get(name))
            .and_then(|p| p.get("root"))
            .and_then(Value::as_str)
            .map(std::path::PathBuf::from)
    };
    // Lorengine's own marks take precedence; the manifest adds only projects it marks itself.
    let mut marks = own;
    for (name, p) in projects.into_iter().flatten() {
        if p.get("state").and_then(Value::as_str) == Some("reference")
            && !marks.iter().any(|(project, _)| project == name)
        {
            let next = p
                .get("superseded_by")
                .and_then(Value::as_str)
                .map(str::to_owned);
            marks.push((name.clone(), next));
        }
    }
    marks
        .into_iter()
        .filter_map(|(name, next)| {
            let root = root_of(&name)?;
            let current = next
                .as_deref()
                .and_then(root_of)
                .filter(|r| home.join(r).is_dir());
            Some((root, current))
        })
        .collect()
}

/// Whether a stored path lies in one of the reference trees; with whether it has a counterpart.
fn in_reference(path: &str, reference: &[(std::path::PathBuf, bool)]) -> Option<bool> {
    let home = std::env::var("HOME").unwrap_or_default();
    let bare = path.split(":line:").next().unwrap_or(path);
    let bare = bare
        .strip_prefix(&home)
        .map(|p| p.trim_start_matches('/'))
        .unwrap_or(bare);
    reference
        .iter()
        .find(|(root, _)| std::path::Path::new(bare).starts_with(root))
        .map(|(_, current)| *current)
}

/// A project's latest campaign folder: the last of its dated folders (`YYYY-MM-DD_…`).
fn latest_campaign(runs: &std::path::Path) -> Option<std::path::PathBuf> {
    std::fs::read_dir(runs)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.len() > 10
                && name.as_bytes()[..10].iter().enumerate().all(|(i, b)| {
                    if i == 4 || i == 7 {
                        *b == b'-'
                    } else {
                        b.is_ascii_digit()
                    }
                })
        })
        .max()
        .map(|name| runs.join(name))
}

/// Campaign folders his request about past work points at, best first, at most `cap`, each with
/// its unit (`project/campaign`). Route 2: the run folders of a project the prompt names. Route 3
/// (`names`): run folders two or more of whose name words the prompt carries, or one beside its
/// named project. Only folders begun by the prompt's day count; name words first, then the latest
/// session activity at the clock (the relation of `relation_store`), else the folder's own date.
fn campaign_offer(
    typed: &str,
    day: Option<&str>,
    as_of: Option<&str>,
    relation_store: Option<&std::path::Path>,
    home: &std::path::Path,
    names: bool,
    cap: usize,
) -> Vec<(std::path::PathBuf, String)> {
    let Some(runs) = memory_runs(home).map(|r| home.join(r)) else {
        return Vec::new();
    };
    let words: std::collections::BTreeSet<String> =
        crate::subject::words(typed).into_iter().collect();
    let named: Vec<String> = known_projects(home)
        .into_iter()
        .filter(|project| {
            project
                .split(['_', '-'])
                .all(|part| !part.is_empty() && words.contains(part))
        })
        .collect();
    // (name words typed, folder date, root, unit)
    let mut found: Vec<(usize, String, std::path::PathBuf, String)> = Vec::new();
    for project in std::fs::read_dir(&runs).into_iter().flatten().flatten() {
        if !project.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let project_name = project.file_name().to_string_lossy().to_lowercase();
        let in_named = named.contains(&project_name);
        if !in_named && !names {
            continue;
        }
        for campaign in std::fs::read_dir(project.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            if !campaign.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = campaign.file_name().to_string_lossy().to_lowercase();
            let Some(begun) = name
                .get(..10)
                .and_then(crate::query_stores::text::parse_iso)
                .map(crate::query_stores::text::iso)
            else {
                continue;
            };
            if day.is_some_and(|d| begun.as_str() > d) {
                continue;
            }
            let hits = name[10..]
                .split(['_', '-'])
                .filter(|p| p.len() >= 3 && !p.chars().all(|c| c.is_ascii_digit()))
                .filter(|p| words.contains(*p))
                .count();
            let by_name = names && (hits >= 2 || (hits >= 1 && in_named));
            if in_named || by_name {
                found.push((
                    if by_name { hits } else { 0 },
                    begun,
                    campaign.path(),
                    format!("{project_name}/{name}"),
                ));
            }
        }
    }
    let units: Vec<String> = found.iter().map(|f| f.3.clone()).collect();
    let activity = relation_store
        .and_then(|store| crate::planes::episodes::campaign_activity(store, &units, as_of).ok())
        .unwrap_or_default();
    let latest = |f: &(usize, String, std::path::PathBuf, String)| {
        activity.get(&f.3).cloned().unwrap_or_else(|| f.1.clone())
    };
    found.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| latest(b).cmp(&latest(a)))
            .then_with(|| b.3.cmp(&a.3))
    });
    found
        .into_iter()
        .take(cap)
        .map(|(_, _, root, unit)| (root, unit))
        .collect()
}

/// The campaign folders a prompt's own hits fall in, best first, at most `cap`: each working hit
/// counts for its campaign by its place in the searches (a hit about the subject in full, another
/// at two fifths), and a campaign needs one hit about the subject or two hits. Only campaigns begun
/// by the prompt's day; within half of the best.
fn lead_campaigns(
    candidates: &[HookCandidate],
    day: Option<&str>,
    home: &std::path::Path,
    cap: usize,
) -> Vec<(std::path::PathBuf, String)> {
    let Some(runs) = memory_runs(home) else {
        return Vec::new();
    };
    let runs = runs.display().to_string();
    // unit -> (weight, hits, eligible hits)
    let mut tally: std::collections::BTreeMap<String, (f32, usize, usize)> = Default::default();
    for c in candidates
        .iter()
        .filter(|c| c.side == "working" && c.routed.is_none())
    {
        let Some(rest) = c.chunk.file_path.strip_prefix(&format!("{runs}/")) else {
            continue;
        };
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() < 3 {
            continue;
        }
        let Some(begun) = parts[1]
            .get(..10)
            .and_then(crate::query_stores::text::parse_iso)
            .map(crate::query_stores::text::iso)
        else {
            continue;
        };
        if day.is_some_and(|d| begun.as_str() > d) {
            continue;
        }
        let rank = c.lexical.or(c.semantic).or(c.linked).unwrap_or(64) as f32;
        if lead_strict() && !c.eligible {
            continue;
        }
        let weight = if c.eligible { 1.0 } else { 0.4 } / (1.0 + rank / 8.0);
        let entry = tally
            .entry(format!("{}/{}", parts[0], parts[1]).to_lowercase())
            .or_default();
        entry.0 += weight;
        entry.1 += 1;
        entry.2 += usize::from(c.eligible);
    }
    let mut ranked: Vec<(String, f32)> = tally
        .into_iter()
        .filter(|(_, (_, hits, about))| {
            if lead_strict() {
                *about >= crate::subject::setting("LEAD_HITS", 2.0) as usize
            } else {
                *about >= 1 || *hits >= 2
            }
        })
        .map(|(unit, (weight, _, _))| (unit, weight))
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let best = ranked.first().map_or(0.0, |r| r.1);
    ranked
        .into_iter()
        .filter(|(_, weight)| *weight >= best / 2.0)
        .take(cap)
        .filter_map(|(unit, _)| {
            let root = home.join(&runs).join(&unit);
            // The folder on disk keeps its own case.
            let root = if root.is_dir() {
                root
            } else {
                let (project, campaign) = unit.split_once('/')?;
                std::fs::read_dir(home.join(&runs).join(project))
                    .ok()?
                    .flatten()
                    .find(|e| e.file_name().to_string_lossy().to_lowercase() == campaign)?
                    .path()
            };
            Some((root, unit))
        })
        .collect()
}

/// Route 5's strict form, the default: only hits about the subject lead, two at least, and its
/// records and sessions attach only when themselves about the prompt. The looser form
/// (`LORENGINE_HOOK_LEAD_STRICT=0`) reached 2-3 more newest items but broke silence on a frozen
/// case and brought back his-seat noise (round 4 check), so it stays a measurement setting.
fn lead_strict() -> bool {
    crate::subject::setting("LEAD_STRICT", 1.0) > 0.0
}

/// The passages of the given working records, read by path, as routed candidates in that order.
fn records_read(
    settings: &HookSettings,
    files: &[String],
    prompt: &str,
    identity: crate::source_readers::CallerIdentity,
) -> Vec<HookCandidate> {
    let mut out = Vec::new();
    let Some(store) = resolve_store_path(
        settings.working_settings.as_ref(),
        settings.working.as_ref(),
    )
    .ok()
    .and_then(|path| {
        LightStore::open_read_only(&path, Instant::now() + Duration::from_secs(2)).ok()
    }) else {
        return out;
    };
    let subject = crate::subject::Subject::of(prompt, None);
    for (place, file_path) in files.iter().enumerate() {
        let rows: Vec<(String, String)> = store
            .connection
            .prepare_cached(
                "SELECT metadata, content FROM chunks WHERE file_path=?1 ORDER BY id LIMIT 32",
            )
            .and_then(|mut q| {
                q.query_map([file_path], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()
            })
            .unwrap_or_default();
        for (metadata, content) in rows {
            let Ok(mut chunk) = serde_json::from_str::<crate::types::Chunk>(&metadata) else {
                continue;
            };
            chunk.content = content;
            if !crate::source_readers::chunk_allowed(identity, &chunk)
                || !attachable(&chunk, "working")
            {
                continue;
            }
            let passage = subject.passage(&chunk.content, ENTRY_CHARS);
            let coverage = subject.coverage(&format!("{}\n{passage}", chunk.file_path));
            // Reached through the prompt's own hits; under the strict setting a record must itself
            // be about the prompt.
            let about = !lead_strict() || (subject.about(&coverage) && subject.agrees(&coverage));
            out.push(HookCandidate {
                in_scope: false,
                routed: Some(place),
                path_terms: 0,
                linked: Some(place),
                eligible: about,
                chunk,
                side: "working".into(),
                lexical: None,
                semantic: None,
                coverage,
                passage,
            });
        }
    }
    out
}

/// Whether a stored path is a campaign's state or kernel record (by its name).
fn is_state_record(path: &str) -> bool {
    let bare = path.split(":line:").next().unwrap_or(path);
    let name = bare
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    KERNEL_RECORDS.contains(&name.as_str()) || name.starts_with("status")
}

/// Whether a prompt names the campaign a path sits in: its folder's name as typed, two of its
/// name's words (its date aside), or the path itself.
fn names_campaign_of(path: &str, words: &std::collections::BTreeSet<String>, typed: &str) -> bool {
    let bare = path.split(":line:").next().unwrap_or(path);
    if typed.contains(bare) {
        return true;
    }
    let parts: Vec<&str> = bare.split('/').collect();
    let Some(at) = parts.iter().position(|p| *p == "runs") else {
        return false;
    };
    let Some(campaign) = parts.get(at + 2) else {
        return false;
    };
    if typed
        .to_ascii_lowercase()
        .contains(&campaign.to_ascii_lowercase())
    {
        return true;
    }
    campaign
        .to_ascii_lowercase()
        .split(['_', '-'])
        .filter(|p| p.len() >= 3 && !p.chars().all(|c| c.is_ascii_digit()))
        .filter(|p| words.contains(*p))
        .count()
        >= 2
}

/// A campaign folder's state records, home-relative: its `STATE_OF_PLAY.md`, then its
/// `status.md`; a folder holding neither offers those of its direct subfolders (an inbox's).
fn state_records(root: &std::path::Path, home: &std::path::Path) -> Vec<String> {
    const NAMES: [&str; 2] = ["STATE_OF_PLAY.md", "status.md"];
    let relative =
        |p: std::path::PathBuf| p.strip_prefix(home).ok().map(|r| r.display().to_string());
    let own: Vec<String> = NAMES
        .iter()
        .map(|n| root.join(n))
        .filter(|p| p.is_file())
        .filter_map(relative)
        .collect();
    if !own.is_empty() {
        return own;
    }
    let mut folders: Vec<std::path::PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    folders.sort();
    folders
        .into_iter()
        .flat_map(|f| NAMES.map(|n| f.join(n)))
        .filter(|p| p.is_file() && !is_shadow(&p.display().to_string()))
        .filter_map(relative)
        .collect()
}

/// The namespace's projects: the manifest's own project names (it is only read), else the
/// project folders of its divisions.
fn known_projects(home: &std::path::Path) -> Vec<String> {
    let manifest = std::env::var_os("LORENGINE_MANIFEST")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join("ovrin.build.json"));
    if let Some(names) = std::fs::read(manifest)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|m| {
            m.get("projects")
                .and_then(Value::as_object)
                .map(|p| p.keys().map(|k| k.to_lowercase()).collect::<Vec<_>>())
        })
        .filter(|names| !names.is_empty())
    {
        return names;
    }
    project_folder_names(home)
}

/// The project folders of the namespace (`<division>/<project>`, and the memory root's runs).
fn project_folder_names(home: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(divisions) = std::fs::read_dir(home) else {
        return out;
    };
    for division in divisions.flatten() {
        let name = division.file_name().to_string_lossy().into_owned();
        if !division_root(&name) {
            continue;
        }
        let folder = if name.ends_with("_memory") {
            division.path().join("runs")
        } else {
            division.path()
        };
        for project in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if project.file_type().is_ok_and(|t| t.is_dir()) {
                out.push(project.file_name().to_string_lossy().to_lowercase());
            }
        }
    }
    out
}

/// A namespace division folder: two digits, an optional letter, an underscore (`04_zavent`).
fn division_root(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > 3
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && (bytes[2] == b'_' || (bytes[2].is_ascii_alphabetic() && bytes.get(3) == Some(&b'_')))
}

/// The project and campaign a path sits in: `<division>/<project>/…`, or
/// `<memory>/runs/<project>/<campaign>/…`.
fn place_of(path: &str) -> (Option<String>, Option<String>) {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    place_in(path, &home)
}

/// `place_of` against a given home folder.
pub(crate) fn place_in(path: &str, home: &std::path::Path) -> (Option<String>, Option<String>) {
    let home = home.display().to_string();
    let relative = path
        .strip_prefix(&home)
        .map(|p| p.trim_start_matches('/'))
        .unwrap_or(path);
    let segments: Vec<&str> = relative.split('/').filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        [division, "runs", project, campaign, ..] if division.ends_with("_memory") => (
            Some(project.to_lowercase()),
            Some(format!(
                "{}/{}",
                project.to_lowercase(),
                campaign.to_lowercase()
            )),
        ),
        [division, "runs", project, ..] if division.ends_with("_memory") => {
            (Some(project.to_lowercase()), None)
        }
        [division, project, ..] if division_root(division) && !division.ends_with("_memory") => {
            (Some(project.to_lowercase()), None)
        }
        _ => (None, None),
    }
}

/// A candidate's project and campaign: a session reference's first campaign, else its path's.
fn candidate_place(candidate: &HookCandidate) -> (Option<String>, Option<String>) {
    if let Some(unit) = candidate
        .chunk
        .metadata
        .get("campaigns")
        .and_then(|c| c.split(',').find(|u| !u.is_empty()))
    {
        let unit = unit.to_lowercase();
        let project = unit.split('/').next().map(str::to_owned);
        return (project, Some(unit));
    }
    place_of(&candidate.chunk.file_path)
}

fn rank_entries(
    candidates: Vec<HookCandidate>,
    prompt: &str,
    deadline: Instant,
    room: usize,
    selector: Selector,
    episode: &Episode,
) -> Vec<Value> {
    use crate::{config::Config, planes};
    let config = Config::default();
    let intent =
        crate::planner::plan(prompt, &crate::types::QueryOptions::default(), &config).intent;
    let chunks: Vec<crate::types::Chunk> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mut chunk = c.chunk.clone();
            chunk.id = i.to_string();
            chunk
        })
        .collect();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let plane = |hits: Vec<crate::types::PlaneHit>| {
        hits.into_iter()
            .filter_map(|h| Some((h.chunk_id.parse::<usize>().ok()?, h.score)))
            .collect::<std::collections::HashMap<usize, f32>>()
    };
    // Newness from when each source last changed (sessions and notes carry no time of their own).
    let recency: std::collections::HashMap<usize, f32> = candidates
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let age_days = (now - changed_ms(&c.chunk)?).max(0) as f32 / 86_400_000.0;
            Some((i, 0.5f32.powf(age_days / NEWNESS_HALF_LIFE_DAYS)))
        })
        .collect();
    let authority = plane(
        planes::authority::search(&chunks, &config.authority, chunks.len()).unwrap_or_default(),
    );
    // Relevance leads: how much of the prompt's subject the passage covers, with a little for the
    // searches' own order. Among relevant items his newest words and decisions come first:
    // standing, recency and his own words lift. These weights are today's settings.
    let steep = |rank: Option<usize>| rank.map_or(0.0, |r| 8.0 / (8.0 + r as f32));
    let standing = crate::subject::setting("STANDING", 1.0)
        * if intent == crate::types::QueryIntent::Governance {
            0.24
        } else {
            0.15
        };
    let order_weight = crate::subject::setting("ORDER", 4.0);
    let his_weight = crate::subject::setting("HIS", 1.0);
    let new_weight = crate::subject::setting("NEW", 0.40);
    let share_power = crate::subject::setting("SHARE_POWER", 0.5);
    let linked_weight = crate::subject::setting("LINKED", 1.0);
    // Off by default since mb.15: they dropped the right passages and kept wrong ones; the
    // agreement test and the episode gates decide instead. Kept as settings for measurement.
    let context_weight = crate::subject::setting("CONTEXT", 0.0);
    // A project the prompt names lifts its own passages (today's setting).
    let named_weight = crate::subject::setting("NAMED", 0.5);
    let reference_weight = crate::subject::setting("REFERENCE", 0.3);
    // The project or campaign his request names lifts its material (today's setting).
    let scope_weight = crate::subject::setting("SCOPE_LIFT", 0.5);
    let path_weight = crate::subject::setting("PATH_TERMS", 1.5);
    let off_share = crate::subject::setting("OFF_SHARE", 0.0);
    // Few: nothing well below the best match is attached, so a clear best stands alone and a
    // close field keeps its few (today's setting: 0.55 of the best score; 0 off).
    let floor = crate::subject::setting("FLOOR", FLOOR_SHARE);
    // Positive evidence: a candidate from another project than the prompt's own must cover most
    // of the subject; one in the prompt's own campaign or project is lifted.
    let candidates: Vec<HookCandidate> = candidates
        .into_iter()
        .filter(|c| {
            let (project, _) = candidate_place(c);
            episode.projects.is_empty()
                || project.is_none_or(|p| episode.projects.contains(&p))
                || c.coverage.share >= off_share
        })
        .collect();
    let mut scored: Vec<(usize, f32)> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let (l, m) = (steep(c.lexical), steep(c.semantic));
            // A linked candidate's place in the relation (the episode the prompt names) stands
            // in for a search's order.
            let l = l.max(linked_weight * steep(c.linked));
            // The searches' own order: one strong signal in full, the other agreeing adds to it.
            let order = l.max(m) + 0.3 * l.min(m);
            let breadth = 1.0 + 0.1 * (c.coverage.matched.saturating_sub(1).min(3) as f32);
            let relevance =
                c.coverage.share.powf(share_power) * breadth * (1.0 + order_weight * order);
            let lift = (1.0 + standing * authority.get(&i).copied().unwrap_or(0.0).min(1.0))
                * (1.0 + new_weight * recency.get(&i).copied().unwrap_or(0.0).min(1.0))
                * (1.0 + his_weight * (his_word(c) - 1.0));
            let (project, campaign) = candidate_place(c);
            let context = if campaign.is_some() && campaign == episode.campaign {
                1.0
            } else if project
                .as_ref()
                .is_some_and(|p| episode.projects.contains(p))
            {
                0.5
            } else {
                0.0
            };
            let named = if project.as_ref().is_some_and(|p| episode.named.contains(p)) {
                named_weight
            } else {
                0.0
            };
            // Reference material ranks below any current source (today's setting).
            let standing = if in_reference(&c.chunk.file_path, &episode.reference).is_some() {
                reference_weight
            } else {
                1.0
            };
            let scoped = if c.in_scope { scope_weight } else { 0.0 };
            // A lean-reached file whose path and name hold the request's distinctive terms ranks
            // above matches in the body alone (today's setting: x(1 + 1.5 per term)).
            let named_by_path = 1.0 + path_weight * c.path_terms as f32;
            (
                i,
                relevance
                    * lift
                    * (1.0 + context_weight * context)
                    * (1.0 + named)
                    * (1.0 + scoped)
                    * named_by_path
                    * standing,
            )
        })
        .collect();
    scored.sort_by(|a, b| {
        b.1.total_cmp(&a.1).then_with(|| {
            candidates[a.0]
                .chunk
                .file_path
                .cmp(&candidates[b.0].chunk.file_path)
        })
    });
    if std::env::var("LORENGINE_HOOK_DIAG").as_deref() == Ok("1") {
        // Rank order only: a file's path, or a private entry's session id; never content.
        let keys: Vec<Value> = scored
            .iter()
            .take(12)
            .map(|&(i, score)| {
                let c = &candidates[i];
                let key = if c.side == "private" {
                    json!(c.chunk.session_id)
                } else {
                    json!(c.chunk.file_path)
                };
                json!([
                    c.side,
                    key,
                    (score * 100.0).round() / 100.0,
                    c.coverage.matched
                ])
            })
            .collect();
        eprintln!("diag-order {}", Value::Array(keys));
    }
    // Nothing far below the best match is offered (today's setting: half the best score), except
    // the session a chosen file was worked in, which the covering selector keeps beside it.
    let least = scored.first().map_or(0.0, |(_, best)| floor * best);
    if matches!(selector, Selector::Compose | Selector::Mixed) {
        // The best of each kind of evidence first (a session, a file, a decision), then the rest
        // by score; within 4 items and the size bound.
        let mut firsts = Vec::new();
        let mut kinds = std::collections::HashSet::new();
        for (at, &(index, _)) in scored.iter().enumerate() {
            if kinds.insert(evidence_kind(&candidates[index])) {
                firsts.push(at);
            }
        }
        let mut ordered: Vec<(usize, f32)> = firsts.iter().map(|&at| scored[at]).collect();
        ordered.extend(
            scored
                .iter()
                .enumerate()
                .filter(|(at, _)| !firsts.contains(at))
                .map(|(_, pair)| *pair),
        );
        scored = ordered;
    }
    if matches!(selector, Selector::Cover | Selector::Mixed) {
        let touched = |c: &HookCandidate| -> std::collections::HashSet<String> {
            c.chunk
                .metadata
                .get("touched")
                .map(|t| t.lines().map(str::to_owned).collect())
                .unwrap_or_default()
        };
        let reference = |c: &HookCandidate| {
            c.chunk.metadata.get("layer").map(String::as_str) == Some("reference")
        };
        let mut used = std::collections::HashSet::new();
        let mut ordered = Vec::new();
        for at in 0..scored.len() {
            if scored[at].1 < least || !used.insert(at) {
                continue;
            }
            ordered.push(scored[at]);
            let mine = &candidates[scored[at].0];
            let partner = (0..scored.len()).find(|other| {
                if used.contains(other) {
                    return false;
                }
                let theirs = &candidates[scored[*other].0];
                if reference(mine) && !reference(theirs) && theirs.chunk.session_id.is_none() {
                    touched(mine).contains(&theirs.chunk.file_path)
                } else if !reference(mine) && reference(theirs) {
                    touched(theirs).contains(&mine.chunk.file_path)
                } else {
                    false
                }
            });
            if let Some(other) = partner {
                used.insert(other);
                ordered.push(scored[other]);
            }
        }
        scored = ordered;
    } else {
        scored.retain(|(_, score)| *score >= least);
    }
    let mut entries = Vec::new();
    // One place per file or session, and a document copied under several folders of one side is one source
    // (the same opening). Another worker's session is context, not his word: a worker gets at
    // most two of them.
    let mut seen_text = std::collections::HashSet::new();
    let mut seen_file = std::collections::HashSet::new();
    let mut agent_sessions = 0usize;
    let max_entries = episode
        .most
        .unwrap_or_else(|| crate::subject::setting("ENTRIES", MAX_ENTRIES as f32) as usize);
    for (index, score) in scored {
        if Instant::now() >= deadline || entries.len() == max_entries {
            break;
        }
        let candidate = &candidates[index];
        let chunk = &candidate.chunk;
        let opening: String = chunk
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(256)
            .collect();
        // A session is one source, whichever of its segments matched.
        let source_key = chunk
            .session_id
            .clone()
            .unwrap_or_else(|| chunk.file_path.clone());
        if !seen_file.insert((candidate.side.clone(), source_key)) {
            continue;
        }
        if !seen_text.insert((candidate.side.clone(), blake3::hash(opening.as_bytes()))) {
            continue;
        }
        if candidate.side == "agent" && selector == Selector::Present {
            if agent_sessions == 2 {
                continue;
            }
            agent_sessions += 1;
        }

        let mut planes_used = Vec::new();
        if candidate.lexical.is_some() {
            planes_used.push("lexical");
        }
        if candidate.semantic.is_some() {
            planes_used.push("semantic");
        }
        if authority.contains_key(&index) {
            planes_used.push("authority");
        }
        if recency.contains_key(&index) {
            planes_used.push("recency");
        }
        let entry = candidate_entry(candidate, planes_used, score);
        entries.push(entry);
    }
    // Reference material is never offered on its own when its current counterpart exists.
    if !entries.is_empty()
        && entries.iter().all(|e| {
            in_reference(e["path"].as_str().unwrap_or_default(), &episode.reference) == Some(true)
        })
    {
        entries.clear();
    }
    fit(&mut entries, room);
    entries
}

/// Beside each of the first two attached files, the session reference that worked on it (his
/// side's relation, his seat only), when it is not already there; within the entry count, the
/// pairs keep their places and the last unpaired entries give way.
fn pair_sessions(
    entries: &mut Vec<Value>,
    most: usize,
    settings: &HookSettings,
    prompt: &str,
    own_session: Option<&str>,
    as_of: Option<&str>,
    room: usize,
) {
    let Ok(store) = resolve_store_path(
        settings.private_settings.as_ref(),
        settings.private.as_ref(),
    ) else {
        return;
    };
    let words: Vec<String> = crate::subject::subject_words(prompt)
        .into_iter()
        .map(|(_, w)| w)
        .collect();
    let mut kept = std::collections::HashSet::new();
    let mut at = 0;
    let mut paired = 0;
    while at < entries.len() && paired < 2 {
        let entry = &entries[at];
        let file = (entry["side"] == "working" && entry.get("session_id").is_none())
            .then(|| entry["path"].as_str().map(str::to_owned))
            .flatten();
        let Some(file) = file else {
            at += 1;
            continue;
        };
        paired += 1;
        let Ok(Some(chunk)) = crate::planes::episodes::session_for_file(&store, &file, &words)
        else {
            at += 1;
            continue;
        };
        let session = chunk.session_id.clone().unwrap_or_default();
        let own = own_session
            .is_some_and(|sid| session == sid || session.rsplit(':').next() == Some(sid));
        let later = as_of.is_some_and(|as_of| {
            chunk
                .metadata
                .get("event_time")
                .is_some_and(|t| t.as_str() > as_of)
        });
        let present = entries
            .iter()
            .any(|e| e.get("session_id").and_then(Value::as_str) == Some(session.as_str()));
        // A session that last worked days before the prompt is no partner (the old-session rule).
        let days = crate::subject::setting("OLD_DAYS", OLD_DAYS as f32);
        let asked = as_of
            .and_then(|a| a.get(..10))
            .map(str::to_owned)
            .unwrap_or_else(|| prompt_day(&Default::default()));
        let old = days > 0.0
            && chunk
                .metadata
                .get("last_time")
                .or_else(|| chunk.metadata.get("event_time"))
                .and_then(|t| days_between(t, &asked))
                .is_some_and(|age| age as f32 > days);
        if own
            || later
            || present
            || old
            || !crate::source_readers::chunk_allowed(
                crate::source_readers::CallerIdentity::Own,
                &chunk,
            )
        {
            at += 1;
            continue;
        }
        let candidate = HookCandidate {
            in_scope: false,
            routed: None,
            path_terms: 0,
            linked: None,
            eligible: true,
            passage: shorten(&chunk.content, ENTRY_CHARS),
            chunk,
            side: "private".into(),
            lexical: None,
            semantic: None,
            coverage: crate::subject::Coverage::default(),
        };
        let partner = candidate_entry(&candidate, vec!["relation"], 0.0);
        kept.insert(entries[at]["id"].to_string());
        kept.insert(partner["id"].to_string());
        entries.insert(at + 1, partner);
        at += 2;
    }
    while entries.len() > most {
        match (0..entries.len())
            .rev()
            .find(|i| !kept.contains(&entries[*i]["id"].to_string()))
        {
            Some(i) => {
                entries.remove(i);
            }
            None => {
                entries.truncate(most);
            }
        }
    }
    fit(entries, room);
}

/// Small: the answer fits its size. Passages are shortened together; below a useful length the
/// last item gives way.
fn fit(entries: &mut Vec<Value>, room: usize) {
    let size = |entries: &Vec<Value>| {
        serde_json::to_string(entries)
            .map(|s| s.chars().count())
            .unwrap_or(usize::MAX)
    };
    while !entries.is_empty() && size(entries) > room {
        let longest = entries
            .iter()
            .map(|e| e["content"].as_str().map_or(0, |c| c.chars().count()))
            .max()
            .unwrap_or(0);
        if longest > 240 {
            let target = longest * 85 / 100;
            for e in entries.iter_mut() {
                let text = e["content"].as_str().unwrap_or_default().to_owned();
                if text.chars().count() > target {
                    e["content"] = json!(shorten(&text, target));
                }
            }
        } else {
            entries.pop();
        }
    }
}
/// Opening characters of a named file taken as the question.
const SUBJECT_CHARS: usize = 2400;
const SUBJECT_MAX_BYTES: u64 = 1 << 20;

/// The question a prompt asks. A prompt that names readable text files under the home folder
/// ("Your directive is the file …/T44_….md") asks about those files: the question is the prompt
/// without its paths, followed by each file's opening. Hidden folders and the operator's private
/// folder are never read here. Returns the question and the named files' names.
pub fn prompt_subject(prompt: &str) -> (String, Vec<String>) {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let (rest, files) = readable_named(prompt, home.as_deref());
    let mut openings = Vec::new();
    let mut named = Vec::new();
    for (path, text) in files {
        openings.push(subject_of(&text));
        if let Some(name) = path.file_name() {
            named.push(name.to_string_lossy().into_owned());
        }
    }
    if openings.is_empty() {
        return (prompt.to_owned(), named);
    }
    // The files come first: the lexical question keeps the first words it meets.
    let mut asked = openings.join("\n");
    asked.push('\n');
    asked.push_str(&rest.split_whitespace().collect::<Vec<_>>().join(" "));
    (asked, named)
}

/// The readable text files a prompt names under the home folder (hidden folders and the
/// operator's private folder excepted), with their text, and the prompt without its paths.
fn readable_named(
    prompt: &str,
    home: Option<&std::path::Path>,
) -> (String, Vec<(std::path::PathBuf, String)>) {
    match home {
        Some(home) => readable_named_in(prompt, home, None),
        None => (prompt.to_owned(), Vec::new()),
    }
}

/// `readable_named` with the asking session's working folder: a path may be written absolute,
/// from home (`~/`), relative to that folder or to its campaign (`ROOT/`), wrapped in markdown,
/// and under a namespace root that has since moved (read at its present place).
fn readable_named_in(
    prompt: &str,
    home: &std::path::Path,
    cwd: Option<&std::path::Path>,
) -> (String, Vec<(std::path::PathBuf, String)>) {
    let mut rest = prompt.to_owned();
    let mut files = Vec::new();
    let mut retired = None;
    let campaign = cwd.and_then(|c| campaign_root_in(c, home));
    for raw in prompt.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']')) {
        // Wrapping and closing punctuation come off both ends, in any order ("**path**.").
        let mut token = raw;
        loop {
            let trimmed = token
                .trim_matches(|c: char| {
                    matches!(
                        c,
                        '"' | '\'' | '`' | ',' | ';' | ':' | '<' | '>' | '*' | '_' | '{' | '}'
                    )
                })
                .trim_end_matches(['.', '!', '?']);
            if trimmed == token {
                break;
            }
            token = trimmed;
        }
        if token.is_empty() || files.len() == 4 {
            continue;
        }
        let written = std::path::Path::new(token);
        let textual = matches!(
            written.extension().and_then(|e| e.to_str()),
            Some("md" | "txt" | "toml" | "json" | "jsonl" | "rs" | "qml" | "py" | "sh")
        );
        if !token.starts_with('/') && !(textual && (token.starts_with("~/") || cwd.is_some())) {
            continue;
        }
        let mut places = Vec::new();
        if let Some(path) = token.strip_prefix("~/") {
            places.push(home.join(path));
        } else if token.starts_with('/') {
            let path = written.to_path_buf();
            if !path.exists() {
                let retired =
                    retired.get_or_insert_with(|| crate::planes::episodes::retired_roots(home));
                if let Some(moved) = crate::planes::transcript::rebase(&path, retired) {
                    places.push(moved);
                }
            }
            places.push(path);
        } else {
            let relative = token.strip_prefix("ROOT/").unwrap_or(token);
            places.extend(cwd.map(|c| c.join(relative)));
            places.extend(campaign.as_ref().map(|c| c.join(relative)));
        }
        let Some(path) = places.into_iter().find(|p| p.is_file()) else {
            if token.starts_with('/') {
                rest = rest.replace(token, " ");
            }
            continue;
        };
        rest = rest.replace(token, " ");
        let path = path.as_path();
        let Ok(relative) = path.strip_prefix(home) else {
            continue;
        };
        let hidden = relative
            .components()
            .any(|c| c.as_os_str().to_string_lossy().starts_with('.'));
        if hidden || path.display().to_string().contains("ovrin-private") {
            continue;
        }
        let textual = matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("md" | "txt" | "toml" | "json" | "jsonl" | "rs" | "qml" | "py" | "sh")
        );
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if !textual || !meta.is_file() || meta.len() > SUBJECT_MAX_BYTES {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        files.push((path.to_path_buf(), text));
    }
    (rest, files)
}

/// The episode a prompt belongs to, resolved in order from: a directive or brief it names (an
/// absolute, home, working-folder or campaign-relative path, read at its present place when the
/// namespace has moved), a campaign it names by its words (with a task id, that task's file), the
/// campaign or project its working folder sits in, and a project it names. The episode holds the
/// campaign and project folders, the inputs a named file lists, and the campaigns' sessions.
#[derive(Debug, Default)]
pub struct Scope {
    home: std::path::PathBuf,
    /// How it was resolved: directive, campaign, cwd, named-project or none.
    pub via: &'static str,
    roots: Vec<std::path::PathBuf>,
    /// Files a named file lists, and folders it lists (their direct files only).
    listed: std::collections::BTreeSet<std::path::PathBuf>,
    listed_folders: std::collections::BTreeSet<std::path::PathBuf>,
    campaigns: std::collections::BTreeSet<String>,
}
impl Scope {
    pub fn resolve(prompt: &str, cwd: Option<&str>) -> Self {
        match std::env::var_os("HOME").map(std::path::PathBuf::from) {
            Some(home) => Self::resolve_in(prompt, cwd, &home),
            None => Self {
                via: "none",
                ..Self::default()
            },
        }
    }

    pub fn resolved(&self) -> bool {
        self.via != "none"
    }

    /// Whether the episode names a campaign (not only a project).
    pub fn campaign_known(&self) -> bool {
        !self.campaigns.is_empty()
    }

    fn resolve_in(prompt: &str, cwd: Option<&str>, home: &std::path::Path) -> Self {
        let mut out = Self {
            home: home.to_path_buf(),
            via: "none",
            ..Self::default()
        };
        let cwd = cwd.map(std::path::PathBuf::from);
        let named = readable_named_in(prompt, home, cwd.as_deref()).1;
        if !named.is_empty() {
            out.via = "directive";
            // The directive's own campaign folder and what it lists; never widened to its project.
            for (path, text) in named {
                // A file outside any campaign (a hand-over in a broad folder) brings only what it
                // lists; its folder is never the episode.
                match campaign_root_in(&path, home) {
                    Some(root) => {
                        out.add_own(&root);
                        out.list_inputs(&text, &root, &path);
                    }
                    None => {
                        let folder = path.parent().unwrap_or(home).to_path_buf();
                        out.list_inputs(&text, &folder, &path);
                    }
                }
            }
            return out;
        }
        let words: std::collections::BTreeSet<String> =
            crate::subject::words(prompt).into_iter().collect();
        let campaigns = named_campaigns(&words, home);
        if !campaigns.is_empty() {
            out.via = "campaign";
            for root in campaigns {
                out.add_own(&root);
                for task in task_files(prompt, &root) {
                    if let Ok(text) = std::fs::read_to_string(&task) {
                        out.list_inputs(&text, &root, &task);
                    }
                    out.listed.insert(task);
                }
            }
            return out;
        }
        if let Some(cwd) = &cwd {
            if let Some(root) = campaign_root_in(cwd, home) {
                out.via = "cwd";
                out.add_folder(&root);
                return out;
            }
            if let Some(root) = project_root_in(cwd, home) {
                out.via = "cwd";
                let (project, _) = place_in(&root.display().to_string(), home);
                out.add_project(project.as_deref().unwrap_or_default());
                return out;
            }
        }
        for project in known_projects(home) {
            if project
                .split(['_', '-'])
                .all(|part| !part.is_empty() && words.contains(part))
            {
                out.via = "named-project";
                out.add_project(&project);
            }
        }
        out
    }

    /// A folder joins the episode alone (a directive's or named campaign's own folder).
    fn add_own(&mut self, root: &std::path::Path) {
        let (_, campaign) = place_in(&root.display().to_string(), &self.home);
        self.campaigns.extend(campaign);
        if !self.roots.iter().any(|r| r == root) {
            self.roots.push(root.to_path_buf());
        }
    }

    /// A project joins with its source folders and only its latest campaign: its older
    /// campaigns are other episodes unless the prompt names them.
    fn add_project(&mut self, project: &str) {
        let successors = reference_successors(&self.home);
        let runs = memory_runs(&self.home).map(|r| self.home.join(r));
        for folder in project_folders(project, &self.home) {
            if runs.as_ref().is_some_and(|r| folder.starts_with(r)) {
                if let Some(latest) = latest_campaign(&folder) {
                    self.add_own(&latest);
                }
                continue;
            }
            let successor = successors.iter().find_map(|(root, next)| {
                (self.home.join(root) == folder)
                    .then(|| next.as_ref().map(|n| self.home.join(n)))
                    .flatten()
            });
            for folder in std::iter::once(folder).chain(successor) {
                if !self.roots.contains(&folder) {
                    self.roots.push(folder);
                }
            }
        }
    }

    /// A campaign or project folder joins the episode with its counterpart: a campaign brings
    /// its project's source folder, a project its campaigns.
    fn add_folder(&mut self, root: &std::path::Path) {
        let (project, campaign) = place_in(&root.display().to_string(), &self.home);
        self.campaigns.extend(campaign);
        if !self.roots.iter().any(|r| r == root) {
            self.roots.push(root.to_path_buf());
        }
        let successors = reference_successors(&self.home);
        for folder in project.iter().flat_map(|p| project_folders(p, &self.home)) {
            // A campaign brings its project's source; never all of the project's other campaigns.
            if folder.starts_with(self.home.join(memory_runs(&self.home).unwrap_or_default())) {
                continue;
            }
            // A project kept as reference brings its current successor too.
            let successor = successors.iter().find_map(|(root, next)| {
                (self.home.join(root) == folder)
                    .then(|| next.as_ref().map(|n| self.home.join(n)))
                    .flatten()
            });
            for folder in std::iter::once(folder).chain(successor) {
                if !self.roots.contains(&folder) {
                    self.roots.push(folder);
                }
            }
        }
    }

    /// The inputs a file lists that exist: absolute, home, ROOT/ or campaign-relative paths.
    fn list_inputs(&mut self, text: &str, root: &std::path::Path, file: &std::path::Path) {
        let retired = crate::planes::episodes::retired_roots(&self.home);
        for token in text.split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '`' | '"' | '\'' | '(' | ')' | '<' | '>' | ',' | ';' | '*' | '[' | ']'
                )
        }) {
            let token = token.trim_end_matches(['.', ':']);
            if !token.contains('/') || self.listed.len() == 128 {
                continue;
            }
            let candidates = if let Some(rest) = token.strip_prefix("~/") {
                vec![self.home.join(rest)]
            } else if token.starts_with('/') {
                let path = std::path::PathBuf::from(token);
                vec![crate::planes::transcript::rebase(&path, &retired).unwrap_or(path)]
            } else {
                let rest = token.strip_prefix("ROOT/").unwrap_or(token);
                vec![root.join(rest), file.parent().unwrap_or(root).join(rest)]
            };
            let Some(found) = candidates.into_iter().find(|p| p.exists()) else {
                continue;
            };
            if found.is_file() {
                self.listed.insert(found);
            } else if found.is_dir() && !self.broad(&found) {
                self.listed_folders.insert(found);
            }
        }
    }

    /// A folder too broad to stand for an input: home, a division, the runs, a project's runs,
    /// a project, or a whole campaign.
    fn broad(&self, folder: &std::path::Path) -> bool {
        let Ok(relative) = folder.strip_prefix(&self.home) else {
            return true;
        };
        let depth = relative.components().count();
        let memory = relative
            .components()
            .next()
            .is_some_and(|c| c.as_os_str().to_string_lossy().ends_with("_memory"));
        depth <= 2 || (memory && depth <= 4)
    }

    /// Whether a candidate belongs to this episode: inside one of its folders, one of the inputs
    /// listed (or inside a listed folder), or a session that worked in its campaigns or on them.
    fn holds(&self, chunk: &crate::types::Chunk) -> bool {
        let inside = |path: &str| {
            let bare = path.split(":line:").next().unwrap_or(path);
            let bare = bare.split('#').next().unwrap_or(bare);
            let path = self.home.join(bare);
            self.roots.iter().any(|root| path.starts_with(root))
                || self.listed.contains(&path)
                || path
                    .parent()
                    .is_some_and(|p| self.listed_folders.contains(p))
        };
        if chunk.metadata.get("layer").map(String::as_str) == Some("reference") {
            return chunk.metadata.get("campaigns").is_some_and(|units| {
                units
                    .split(',')
                    .any(|unit| self.campaigns.contains(&unit.to_lowercase()))
            }) || chunk
                .metadata
                .get("touched")
                .is_some_and(|t| t.lines().any(inside));
        }
        inside(&chunk.file_path)
    }
}

/// Whether a working folder lies inside the home namespace, where episodes can be placed.
fn in_namespace(cwd: Option<&str>) -> bool {
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return false;
    };
    cwd.is_some_and(|c| std::path::Path::new(c).starts_with(&home))
}

/// The memory root's runs folder, relative to home (`06_memory/runs`).
fn memory_runs(home: &std::path::Path) -> Option<std::path::PathBuf> {
    std::fs::read_dir(home).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        (division_root(&name) && name.ends_with("_memory"))
            .then(|| std::path::PathBuf::from(name).join("runs"))
    })
}

/// The campaign folder a path sits in (`<home>/<memory>/runs/<project>/<campaign>`).
fn campaign_root_in(path: &std::path::Path, home: &std::path::Path) -> Option<std::path::PathBuf> {
    let relative = path.strip_prefix(home).ok()?;
    let parts: Vec<_> = relative.components().collect();
    let memory = parts.first()?.as_os_str().to_string_lossy();
    (parts.len() >= 4 && memory.ends_with("_memory") && parts[1].as_os_str() == "runs")
        .then(|| home.join(parts[..4].iter().collect::<std::path::PathBuf>()))
}

/// The project folder a path sits in (`<home>/<division>/<project>`, outside the memory root).
fn project_root_in(path: &std::path::Path, home: &std::path::Path) -> Option<std::path::PathBuf> {
    let relative = path.strip_prefix(home).ok()?;
    let parts: Vec<_> = relative.components().collect();
    let division = parts.first()?.as_os_str().to_string_lossy();
    (parts.len() >= 2 && division_root(&division) && !division.ends_with("_memory"))
        .then(|| home.join(parts[..2].iter().collect::<std::path::PathBuf>()))
}

/// A project's folders: its source folder under a division and its campaigns' folder.
fn project_folders(project: &str, home: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for division in std::fs::read_dir(home).into_iter().flatten().flatten() {
        let name = division.file_name().to_string_lossy().into_owned();
        if !division_root(&name) {
            continue;
        }
        let folder = if name.ends_with("_memory") {
            division.path().join("runs").join(project)
        } else {
            division.path().join(project)
        };
        if folder.is_dir() {
            out.push(folder);
        }
    }
    out
}

/// Campaign folders the prompt names by their words: every word of the campaign's name (its date
/// aside) and of its project's name is in the prompt.
fn named_campaigns(
    words: &std::collections::BTreeSet<String>,
    home: &std::path::Path,
) -> Vec<std::path::PathBuf> {
    let Some(runs) = memory_runs(home).map(|r| home.join(r)) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for project in std::fs::read_dir(&runs).into_iter().flatten().flatten() {
        let project_name = project.file_name().to_string_lossy().to_lowercase();
        for campaign in std::fs::read_dir(project.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            if !campaign.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = campaign.file_name().to_string_lossy().to_lowercase();
            let parts: Vec<&str> = name
                .split(['_', '-'])
                .filter(|p| !p.is_empty() && !p.chars().all(|c| c.is_ascii_digit()))
                .collect();
            // A campaign is named with its project: every word of both is in the prompt.
            let all = !parts.is_empty() && parts.iter().all(|p| words.contains(*p));
            let project_named = project_name
                .split(['_', '-'])
                .all(|p| !p.is_empty() && words.contains(p));
            if all && project_named {
                found.push((parts.len(), name.clone(), campaign.path()));
            }
        }
    }
    // The most specific names first; the latest of equals.
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    found.into_iter().take(2).map(|(_, _, path)| path).collect()
}

/// Files in a campaign named by a task id the prompt carries (`T20`, `L02`, `W1`): their names
/// open with it. Searched three folders deep at most.
fn task_files(prompt: &str, root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let ids: Vec<String> = prompt
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| {
            let letters = w.chars().take_while(char::is_ascii_uppercase).count();
            (1..=3).contains(&letters)
                && w.len() > letters
                && w.len() <= letters + 3
                && w[letters..].chars().all(|c| c.is_ascii_digit())
        })
        .map(str::to_owned)
        .collect();
    let mut out = Vec::new();
    if ids.is_empty() {
        return out;
    }
    let mut pending = vec![(root.to_path_buf(), 0)];
    while let Some((folder, depth)) = pending.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if depth < 3 && !name.starts_with('.') {
                    pending.push((path, depth + 1));
                }
            } else if ids.iter().any(|id| {
                name.starts_with(&format!("{id}_")) || name.starts_with(&format!("{id}."))
            }) && out.len() < 8
            {
                out.push(path);
            }
        }
    }
    out
}

/// What a named file is about: its title and the purposes it states (a directive's rows), which
/// differ from file to file, before the opening most files of a kind share. A file with neither
/// is asked about by its opening.
fn subject_of(text: &str) -> String {
    let title = text
        .lines()
        .find(|l| l.starts_with("# "))
        .map(|l| l.trim_start_matches('#').trim());
    let purposes: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("Purpose:"))
        .map(str::trim)
        .take(8)
        .collect();
    let mut subject = String::new();
    if let Some(title) = title {
        subject.push_str(title);
    }
    for purpose in &purposes {
        subject.push('\n');
        subject.push_str(purpose);
    }
    if purposes.is_empty() {
        subject.push('\n');
        subject.push_str(&text.chars().take(SUBJECT_CHARS).collect::<String>());
    }
    subject.chars().take(SUBJECT_CHARS).collect()
}

/// Voice notes kept in a voice filing folder at most (today's setting).
pub const VOICE_NOTICES: usize = 2;

/// Voice notes the filing service filed after `since_ms` and not yet announced, newest first:
/// (note folder name, one short line naming it). Only the filed corrected transcripts are read
/// (`<root>/<note>/corrected_transcript.md`), never the recordings or the private folder.
pub fn filed_voice_notes(
    root: &std::path::Path,
    since_ms: u64,
    announced: &[String],
) -> Vec<(String, String)> {
    let Ok(folders) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut fresh = Vec::new();
    for folder in folders.flatten() {
        let name = folder.file_name().to_string_lossy().into_owned();
        // A filed note's folder: <filed day>-<recorded day>-<HH_MM>.
        let parts: Vec<&str> = name.split('-').collect();
        let clock = parts.last().copied().unwrap_or_default();
        if parts.len() != 7
            || clock.len() != 5
            || clock.as_bytes()[2] != b'_'
            || !name.starts_with(|c: char| c.is_ascii_digit())
            || announced.contains(&name)
        {
            continue;
        }
        let transcript = folder.path().join("corrected_transcript.md");
        let Some(filed) = std::fs::metadata(&transcript)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
        else {
            continue;
        };
        if filed > since_ms {
            let clock = clock.replace('_', ":");
            fresh.push((filed, name, transcript, clock));
        }
    }
    fresh.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    fresh
        .into_iter()
        .take(VOICE_NOTICES)
        .map(|(_, name, transcript, clock)| {
            let opening = first_spoken_words(&transcript);
            let line = if opening.is_empty() {
                format!("New voice note filed {clock}.")
            } else {
                format!("New voice note filed {clock}: {opening}")
            };
            (name, line)
        })
        .collect()
}

/// The first words of a corrected transcript's first segment ("[0] …"), about 90 characters.
fn first_spoken_words(transcript: &std::path::Path) -> String {
    use std::io::Read;
    let mut head = Vec::new();
    if std::fs::File::open(transcript)
        .and_then(|f| f.take(16_384).read_to_end(&mut head))
        .is_err()
    {
        return String::new();
    }
    let text = String::from_utf8_lossy(&head);
    let Some(line) = text.lines().find_map(|l| {
        let rest = l.strip_prefix('[')?;
        let (number, words) = rest.split_once(']')?;
        number.chars().all(|c| c.is_ascii_digit()).then_some(words)
    }) else {
        return String::new();
    };
    let clean: String = line
        .chars()
        .filter(|c| !matches!(c, '[' | ']' | '"' | '\\'))
        .collect();
    let mut out = String::new();
    for word in clean.split_whitespace() {
        if out.chars().count() + word.chars().count() > 90 {
            out.push('…');
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// A prompt the harness wrote, not a person: a background-task notification.
pub fn is_harness_notice(prompt: &str) -> bool {
    let p = prompt.trim_start();
    p.starts_with("<task-notification>")
        || p.starts_with("[SYSTEM NOTIFICATION")
        || (p.starts_with("<system-reminder>") && p.contains("<task-notification>"))
}

/// How many distinct words of a prompt are weighed, and how many of the rarest are searched.
/// Today's settings; LORENGINE_HOOK_POOL and LORENGINE_HOOK_RAREST override them for measurement.
pub const LEXICAL_POOL: usize = 32;
pub const LEXICAL_RAREST: usize = 8;
/// How many word-search hits each side considers (today's setting; LORENGINE_HOOK_DEPTH overrides).
pub const WORD_DEPTH: usize = 32;
pub fn word_depth() -> usize {
    std::env::var("LORENGINE_HOOK_DEPTH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(WORD_DEPTH)
}
pub fn lexical_rarest() -> usize {
    std::env::var("LORENGINE_HOOK_RAREST")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(LEXICAL_RAREST)
}

/// Treat loose input as quoted lexical tokens, never as FTS syntax or role grants.
pub fn lexical_query(prompt: &str) -> String {
    const STOP: &[&str] = &[
        "a", "an", "and", "the", "in", "on", "of", "to", "for", "is", "it", "we", "i", "that",
        "this", "with", "our", "earlier", "past", "work", "please", "remember", "what", "which",
        "how", "who", "when", "why", "did", "does", "do", "are", "was", "were", "be", "been",
        "between", "only", "should", "can", "going", "operator",
    ];
    let mut terms = Vec::new();
    for term in prompt.split(|c: char| !c.is_alphanumeric() && c != '_') {
        let term = term.to_lowercase();
        if term.len() < 2
            || term.len() > 128
            || STOP.contains(&term.as_str())
            || terms.contains(&term)
        {
            continue;
        }
        terms.push(term);
        if terms.len() == LEXICAL_POOL {
            break;
        }
    }
    terms
        .into_iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Why one side's settings did not resolve; the reason word carries no path or value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsFailure {
    Missing,
    Unreadable,
    Invalid,
}
impl SettingsFailure {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Missing => "settings missing",
            Self::Unreadable => "settings unreadable",
            Self::Invalid => "settings invalid",
        }
    }
}

/// Per-side preview settings are independent, bounded, and carry no role grant.
pub(crate) fn store_path(
    configuration: Option<&PathBuf>,
    direct: Option<&PathBuf>,
) -> Option<PathBuf> {
    resolve_store_path(configuration, direct).ok()
}

/// Explicit settings never fall back to the direct path, and one side never to the other.
pub fn resolve_store_path(
    configuration: Option<&PathBuf>,
    direct: Option<&PathBuf>,
) -> Result<PathBuf, SettingsFailure> {
    use std::io::Read;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StoreSettings {
        schema: u32,
        store: PathBuf,
    }
    let Some(path) = configuration else {
        return direct.cloned().ok_or(SettingsFailure::Missing);
    };
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(SettingsFailure::Missing),
        Err(_) => return Err(SettingsFailure::Unreadable),
    };
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 4096 {
        return Err(SettingsFailure::Invalid);
    }
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(4097).read_to_end(&mut data))
        .map_err(|_| SettingsFailure::Unreadable)?;
    if data.len() > 4096 {
        return Err(SettingsFailure::Invalid);
    }
    let config: StoreSettings =
        serde_json::from_slice(&data).map_err(|_| SettingsFailure::Invalid)?;
    if config.schema != 1 || !config.store.is_absolute() {
        return Err(SettingsFailure::Invalid);
    }
    Ok(config.store)
}

/// Shared native caller rule; event role declarations never grant access.
pub fn own_side(adapter: &str, event: &Value, caller: &crate::source_readers::Caller) -> bool {
    crate::source_readers::caller::event_is_own(adapter, event, caller)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(
        id: &str,
        side: &str,
        layer: Option<&str>,
        session: bool,
        share: f32,
    ) -> HookCandidate {
        let mut metadata = std::collections::BTreeMap::new();
        if let Some(layer) = layer {
            metadata.insert("layer".to_owned(), layer.to_owned());
            metadata.insert("author".to_owned(), "agent".to_owned());
        }
        HookCandidate {
            in_scope: false,
            routed: None,
            path_terms: 0,
            linked: None,
            eligible: true,
            chunk: crate::types::Chunk {
                id: id.into(),
                content_hash: id.into(),
                file_path: format!("docs/{id}.md"),
                corpus: crate::types::CorpusKind::Project,
                chunk_type: crate::types::ChunkType::Document,
                language: None,
                symbol: None,
                section_headers: Vec::new(),
                content: format!("lantern relay {id}"),
                line_start: 1,
                line_end: 1,
                modified_at_unix_ms: 1,
                indexed_at_unix_ms: 0,
                session_id: session.then(|| format!("claude:{id}")),
                turn_start: None,
                turn_end: None,
                metadata,
                source_reference: None,
            },
            side: side.into(),
            lexical: None,
            semantic: None,
            coverage: crate::subject::Coverage {
                matched: 2,
                distinct_matched: 2,
                distinct_total: 2,
                anchored: false,
                weight: 1.0,
                share,
            },
            passage: format!("lantern relay {id}"),
        }
    }

    fn chosen(selector: Selector, candidates: Vec<HookCandidate>) -> Vec<String> {
        rank_entries(
            candidates,
            "lantern relay",
            Instant::now() + Duration::from_secs(5),
            MAX_CONTEXT_CHARS,
            selector,
            &Episode::default(),
        )
        .iter()
        .map(|e| e["id"].as_str().unwrap_or_default().to_owned())
        .collect()
    }

    fn pool() -> Vec<HookCandidate> {
        let mut pool = vec![
            candidate("file-a", "working", None, false, 1.0),
            candidate("file-b", "working", None, false, 0.95),
            candidate("file-c", "working", None, false, 0.9),
            candidate("file-d", "working", None, false, 0.85),
            candidate("file-e", "working", None, false, 0.8),
        ];
        for n in 0..3 {
            pool.push(candidate(
                &format!("session-{n}"),
                "agent",
                Some("reference"),
                true,
                0.5,
            ));
        }
        pool
    }

    #[test]
    fn days_are_counted_on_the_calendar() {
        assert_eq!(day_of_ms(0), "1970-01-01");
        assert_eq!(day_of_ms(1_793_404_800_000), "2026-10-31");
        assert_eq!(days_between("2026-10-29", "2026-10-31"), Some(2));
        assert_eq!(days_between("2026-09-29", "2026-10-31"), Some(32));
        assert_eq!(days_between("2024-02-28", "2024-03-01"), Some(2));
        assert_eq!(days_between("soon", "2026-10-31"), None);
    }

    #[test]
    fn old_sessions_attach_only_when_the_prompt_points_at_them() {
        let mut session = candidate("c83cbcf3-old", "private", Some("reference"), true, 1.0);
        session.routed = Some(OFFERED_SESSION_PLACE);
        session
            .chunk
            .metadata
            .insert("last_time".into(), "2026-10-04T12:00:00Z".into());
        let asked = "2026-10-31";
        assert!(stale_for(&session, asked, 2.0, None, "the namespace lift"));
        // Its day named, or the session itself named: it may attach.
        assert!(!stale_for(
            &session,
            asked,
            2.0,
            Some("2026-10-04"),
            "4 Oct"
        ));
        assert!(!stale_for(
            &session,
            asked,
            2.0,
            None,
            "what did c83cbcf3 do"
        ));
        // A session that worked yesterday is recent.
        let mut recent = candidate("recent", "private", Some("reference"), true, 1.0);
        recent.routed = Some(OFFERED_SESSION_PLACE);
        recent
            .chunk
            .metadata
            .insert("last_time".into(), "2026-10-30T22:00:00Z".into());
        assert!(!stale_for(&recent, asked, 2.0, None, "the namespace lift"));
        // His own words and files found by their words keep their own ranking.
        let mut his = candidate("his", "private", Some("typed"), true, 1.0);
        his.chunk
            .metadata
            .insert("author".into(), "operator".into());
        his.chunk
            .metadata
            .insert("period".into(), "2026-10-01".into());
        his.routed = Some(OFFERED_SESSION_PLACE);
        assert!(!stale_for(&his, asked, 2.0, None, "anything"));
        let file = candidate("file", "working", None, false, 1.0);
        assert!(!stale_for(&file, asked, 2.0, None, "anything"));
        // However it was reached, an old session needs the prompt to point at it.
        session.routed = None;
        assert!(stale_for(&session, asked, 2.0, None, "the namespace lift"));
    }

    #[test]
    fn a_clear_best_stands_alone() {
        let mut pool = vec![
            candidate("best", "working", None, false, 1.0),
            candidate("weak", "working", None, false, 0.2),
        ];
        pool[0].lexical = Some(0);
        assert_eq!(chosen(Selector::Present, pool), ["best"]);
    }

    #[test]
    fn selectors_differ_only_in_session_cap_and_composition() {
        // Present and no-cap rank by score alone: the files lead.
        assert_eq!(
            chosen(Selector::Present, pool()),
            ["file-a", "file-b", "file-c", "file-d"]
        );
        assert_eq!(
            chosen(Selector::NoCap, pool()),
            chosen(Selector::Present, pool())
        );
        // Composition brings the best session forward beside the best file.
        let composed = chosen(Selector::Compose, pool());
        assert_eq!(composed.len(), 4);
        assert_eq!(&composed[..2], ["file-a", "session-0"]);
        // The present cap: at most two agent-side sessions even when they score highest.
        let mut sessions_first = pool();
        for c in sessions_first.iter_mut().filter(|c| c.side == "agent") {
            c.coverage.share = 1.0;
            c.lexical = Some(0);
        }
        let present = chosen(Selector::Present, sessions_first);
        assert_eq!(
            present
                .iter()
                .filter(|id| id.starts_with("session"))
                .count(),
            2
        );
        let mut sessions_first = pool();
        for c in sessions_first.iter_mut().filter(|c| c.side == "agent") {
            c.coverage.share = 1.0;
            c.lexical = Some(0);
        }
        let uncapped = chosen(Selector::NoCap, sessions_first);
        assert_eq!(
            uncapped
                .iter()
                .filter(|id| id.starts_with("session"))
                .count(),
            3
        );
    }

    #[test]
    fn the_covering_selector_keeps_a_file_beside_the_session_that_worked_on_it() {
        let mut file = candidate("file-a", "working", None, false, 1.0);
        file.lexical = Some(0);
        let other = candidate("file-b", "working", None, false, 0.9);
        let mut session = candidate("session-a", "agent", Some("reference"), true, 0.2);
        session
            .chunk
            .metadata
            .insert("touched".into(), "docs/x.md\ndocs/file-a.md".into());
        let unrelated = candidate("session-b", "agent", Some("reference"), true, 0.2);
        let pool = || {
            vec![
                other.clone(),
                unrelated.clone(),
                session.clone(),
                file.clone(),
            ]
        };
        let covered = chosen(Selector::Cover, pool());
        assert_eq!(&covered[..2], ["file-a", "session-a"], "{covered:?}");
        let present = chosen(Selector::Present, pool());
        assert_eq!(
            present.first().map(String::as_str),
            Some("file-a"),
            "{present:?}"
        );
        assert_ne!(
            present.get(1).map(String::as_str),
            Some("session-a"),
            "{present:?}"
        );
    }

    #[test]
    fn reference_material_ranks_below_current_and_never_stands_alone() {
        let episode = Episode {
            reference: vec![("03_citium/qream".into(), true)],
            ..Episode::default()
        };
        let run = |pool: Vec<HookCandidate>| -> Vec<String> {
            rank_entries(
                pool,
                "lantern relay",
                Instant::now() + Duration::from_secs(5),
                MAX_CONTEXT_CHARS,
                Selector::Present,
                &episode,
            )
            .iter()
            .map(|e| e["id"].as_str().unwrap_or_default().to_owned())
            .collect()
        };
        let mut old = candidate("old", "working", None, false, 1.0);
        old.chunk.file_path = "03_citium/qream/crates/relay.rs".into();
        let mut current = candidate("current", "working", None, false, 0.6);
        current.chunk.file_path = "03_citium/qream_next/crates/relay.rs".into();
        // Current leads; reference material well below it is not attached at all.
        assert_eq!(run(vec![old.clone(), current])[0], "current");
        assert!(
            run(vec![old]).is_empty(),
            "reference material alone is not offered"
        );
    }

    #[test]
    fn a_file_named_by_the_requests_terms_ranks_above_body_only_matches() {
        let mut body = candidate("body", "working", None, false, 1.0);
        body.linked = Some(0);
        let mut named = candidate("named", "working", None, false, 0.6);
        named.linked = Some(5);
        named.path_terms = 2;
        let order = chosen(Selector::Present, vec![body, named]);
        assert_eq!(
            order.first().map(String::as_str),
            Some("named"),
            "{order:?}"
        );
    }

    #[test]
    fn a_linked_candidate_ranks_by_its_place_in_the_relation() {
        let mut direct = candidate("direct", "working", None, false, 0.8);
        direct.lexical = Some(20);
        let mut linked = candidate("linked", "working", None, false, 0.8);
        linked.linked = Some(0);
        let unlinked = candidate("unlinked", "working", None, false, 0.8);
        let order = chosen(Selector::Present, vec![unlinked, direct, linked]);
        assert_eq!(
            order.first().map(String::as_str),
            Some("linked"),
            "{order:?}"
        );
    }

    #[test]
    fn places_are_read_from_paths_and_the_lift_is_off_by_default() {
        let home = std::env::var("HOME").unwrap_or_default();
        assert_eq!(
            place_of(&format!(
                "{home}/06_memory/runs/lorengine/2026-10-25_memory_back/work/L02"
            )),
            (
                Some("lorengine".into()),
                Some("lorengine/2026-10-25_memory_back".into())
            )
        );
        assert_eq!(
            place_of("04_zavent/lorengine/src/lib.rs"),
            (Some("lorengine".into()), None)
        );
        assert_eq!(place_of(".claude/projects/x/s.jsonl"), (None, None));
        let episode = Episode {
            projects: ["lorengine".to_owned()].into(),
            campaign: Some("lorengine/2026-10-25_memory_back".into()),
            named: Default::default(),
            reference: Default::default(),
            most: None,
        };
        let mut own = candidate("own", "working", None, false, 0.6);
        own.chunk.file_path = "06_memory/runs/lorengine/2026-10-25_memory_back/BRIEF.md".into();
        let mut other = candidate("other", "working", None, false, 0.7);
        other.chunk.file_path = "04_zavent/zerde/docs/brief.md".into();
        let mut strong = candidate("strong", "working", None, false, 0.9);
        strong.chunk.file_path = "04_zavent/zerde/docs/plan.md".into();
        let order: Vec<String> = rank_entries(
            vec![other, own, strong],
            "lantern relay",
            Instant::now() + Duration::from_secs(5),
            MAX_CONTEXT_CHARS,
            Selector::Present,
            &episode,
        )
        .iter()
        .map(|e| e["id"].as_str().unwrap_or_default().to_owned())
        .collect();
        // Today the agreement test and the episode gates decide; the lift and the other-project
        // share are settings left off, so the order is the score's.
        assert_eq!(order, ["strong", "other", "own"], "{order:?}");
    }
}

#[cfg(test)]
mod episode_tests {
    use super::*;

    fn chunk(path: &str) -> crate::types::Chunk {
        crate::types::Chunk {
            id: path.into(),
            content_hash: String::new(),
            file_path: path.into(),
            corpus: crate::types::CorpusKind::Project,
            chunk_type: crate::types::ChunkType::Document,
            language: None,
            symbol: None,
            section_headers: Vec::new(),
            content: String::new(),
            line_start: 1,
            line_end: 1,
            modified_at_unix_ms: 0,
            indexed_at_unix_ms: 0,
            session_id: None,
            turn_start: None,
            turn_end: None,
            metadata: Default::default(),
            source_reference: None,
        }
    }

    #[test]
    fn an_episode_resolves_from_the_shapes_real_prompts_take() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        std::fs::create_dir_all(home.join("02_ovrin")).unwrap();
        let campaign = home.join("06_memory/runs/demo/2026-10-25_relay_repair");
        let put = |path: &std::path::Path, text: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        put(&campaign.join("design/DESIGN.md"), "design");
        put(&home.join("04_zavent/demo/src/lib.rs"), "fn relay() {}");
        put(&home.join("04_zavent/other/src/lib.rs"), "fn other() {}");
        put(
            &campaign.join("stage1/T20_relay_gate.md"),
            &format!(
                "# T20\nInputs: `ROOT/design/DESIGN.md`, {}/04_zavent/demo/src/lib.rs.",
                home.display()
            ),
        );
        std::fs::write(
            home.join("ovrin.build.json"),
            r#"{"retired_roots":{"04_memory":"06_memory"}}"#,
        )
        .unwrap();
        let worktree = campaign.join("work/trees/W1");
        std::fs::create_dir_all(&worktree).unwrap();
        let cwd = Some(worktree.to_str().unwrap());
        let resolve = |prompt: &str, cwd: Option<&str>| Scope::resolve_in(prompt, cwd, home);
        for (prompt, cwd, via) in [
            (
                format!(
                    "Read {}/stage1/T20_relay_gate.md and execute it.",
                    campaign.display()
                ),
                None,
                "directive",
            ),
            // Written before the namespace moved: read at its present place.
            (
                format!(
                    "Read {}/04_memory/runs/demo/2026-10-25_relay_repair/stage1/T20_relay_gate.md",
                    home.display()
                ),
                None,
                "directive",
            ),
            (
                "Your directive is **ROOT/stage1/T20_relay_gate.md**.".to_owned(),
                cwd,
                "directive",
            ),
            (
                "Read [the brief](stage1/T20_relay_gate.md) first.".to_owned(),
                Some(campaign.to_str().unwrap()),
                "directive",
            ),
            (
                "Begin T20 of the demo relay repair campaign.".to_owned(),
                None,
                "campaign",
            ),
            (
                "<reserved session W1> Your directive is ready; begin with the gate checks."
                    .to_owned(),
                cwd,
                "cwd",
            ),
            (
                "how does the demo relay work".to_owned(),
                None,
                "named-project",
            ),
            ("how does the harbour work".to_owned(), None, "none"),
        ] {
            assert_eq!(resolve(&prompt, cwd).via, via, "{prompt}");
        }
        let episode = resolve("Begin T20 of the demo relay repair campaign.", None);
        assert!(episode.campaign_known());
        for inside in [
            "06_memory/runs/demo/2026-10-25_relay_repair/OUTCOME.md",
            "06_memory/runs/demo/2026-10-25_relay_repair/design/DESIGN.md",
            "04_zavent/demo/src/lib.rs",
        ] {
            assert!(episode.holds(&chunk(inside)), "{inside}");
        }
        for outside in [
            "06_memory/runs/demo/2026-10-20_lantern/OUTCOME.md",
            "04_zavent/other/src/lib.rs",
            "/somewhere/.claude/projects/x/s.jsonl:line:3",
        ] {
            assert!(!episode.holds(&chunk(outside)), "{outside}");
        }
        let mut reference = chunk("/x/.claude/projects/p/s.jsonl:line:9");
        reference
            .metadata
            .insert("layer".into(), "reference".into());
        reference
            .metadata
            .insert("campaigns".into(), "demo/2026-10-25_relay_repair".into());
        assert!(episode.holds(&reference), "a session of the campaign");
        reference
            .metadata
            .insert("campaigns".into(), "demo/2026-10-20_lantern".into());
        assert!(!episode.holds(&reference));
        reference
            .metadata
            .insert("touched".into(), "04_zavent/demo/src/lib.rs".into());
        assert!(
            episode.holds(&reference),
            "a session that worked on its source"
        );
        // A directive or named campaign is its own folder and its listed inputs, never its
        // project: the project's other source is another episode.
        put(&home.join("04_zavent/demo/src/unlisted.rs"), "fn x() {}");
        assert!(!episode.holds(&chunk("04_zavent/demo/src/unlisted.rs")));
        // A named project: its source and only its latest campaign.
        std::fs::create_dir_all(home.join("06_memory/runs/demo/2026-10-20_lantern")).unwrap();
        let project = resolve("how does the demo relay work", None);
        assert_eq!(project.via, "named-project");
        assert!(project.holds(&chunk("04_zavent/demo/src/unlisted.rs")));
        assert!(project.holds(&chunk(
            "06_memory/runs/demo/2026-10-25_relay_repair/OUTCOME.md"
        )));
        assert!(!project.holds(&chunk("06_memory/runs/demo/2026-10-20_lantern/OUTCOME.md")));
        // The home folder is no campaign and no project.
        assert_eq!(
            resolve("how does the harbour work", Some(home.to_str().unwrap())).via,
            "none"
        );
        // A folder named in a directive admits only its direct files, and a campaign, project,
        // runs or division folder named there is never an input.
        put(
            &home.join("06_memory/runs/demo/2026-10-20_lantern/GATE.md"),
            "gate",
        );
        put(&campaign.join("inputs/notes/a.md"), "a");
        put(&campaign.join("inputs/notes/deep/b.md"), "b");
        let handover = home.join("HANDOVER.md");
        put(
            &handover,
            &format!(
                "Read {h}/06_memory/runs/demo/2026-10-20_lantern/ and {h}/04_zavent/demo/ and {c}/inputs/notes/ then {h}/04_zavent/demo/src/lib.rs",
                h = home.display(),
                c = campaign.display()
            ),
        );
        let loose = resolve(
            &format!("Read {} and carry it out.", handover.display()),
            None,
        );
        assert_eq!(loose.via, "directive");
        assert!(!loose.holds(&chunk("06_memory/runs/demo/2026-10-20_lantern/GATE.md")));
        assert!(!loose.holds(&chunk("04_zavent/demo/src/unlisted.rs")));
        assert!(
            !loose.holds(&chunk("HANDOVER.md")),
            "a hand-over's folder is not the episode"
        );
        assert!(!loose.holds(&chunk("02_ovrin/other.md")));
        assert!(
            loose.holds(&chunk("04_zavent/demo/src/lib.rs")),
            "a listed file"
        );
        assert!(loose.holds(&chunk(
            "06_memory/runs/demo/2026-10-25_relay_repair/inputs/notes/a.md"
        )));
        assert!(!loose.holds(&chunk(
            "06_memory/runs/demo/2026-10-25_relay_repair/inputs/notes/deep/b.md"
        )));
    }
}

#[cfg(test)]
mod turn_tests {
    use super::*;

    #[test]
    fn a_day_is_named_only_when_the_prompt_names_one() {
        let context = crate::planes::episodes::EventContext::from_event(
            &serde_json::json!({"timestamp":"2026-10-25T12:00:00Z"}),
        );
        assert_eq!(
            named_day("what did we do yesterday", &context).as_deref(),
            Some("2026-10-24")
        );
        assert_eq!(
            named_day("the relay on 2026-10-20", &context).as_deref(),
            Some("2026-10-20")
        );
        assert_eq!(
            named_day("what did we decide about the relay", &context),
            None
        );
    }

    #[test]
    fn a_turn_is_placed_by_its_session_working_folder() {
        let mut chunk = crate::types::Chunk {
            id: "t".into(),
            content_hash: String::new(),
            file_path: "x".into(),
            corpus: crate::types::CorpusKind::Conversation,
            chunk_type: crate::types::ChunkType::Conversation,
            language: None,
            symbol: None,
            section_headers: Vec::new(),
            content: String::new(),
            line_start: 1,
            line_end: 1,
            modified_at_unix_ms: 0,
            indexed_at_unix_ms: 0,
            session_id: None,
            turn_start: None,
            turn_end: None,
            metadata: Default::default(),
            source_reference: None,
        };
        chunk.metadata.insert(
            "reopen".into(),
            serde_json::json!({"project_folder":"/h/.claude/projects/-example-operator-06-memory-runs-demo-2026-10-25-relay-work-L02"}).to_string(),
        );
        assert!(typed_in(
            &chunk,
            "/example/operator/06_memory/runs/demo/2026-10-25_relay"
        ));
        assert!(!typed_in(
            &chunk,
            "/example/operator/06_memory/runs/demo/2026-10-25_rel"
        ));
        assert!(!typed_in(
            &chunk,
            "/example/operator/06_memory/runs/demo/2026-10-20_lantern"
        ));
    }
}

#[cfg(test)]
mod reference_tests {
    use super::*;

    #[test]
    fn reference_trees_come_from_the_manifest_and_rank_below_current_sources() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        std::fs::create_dir_all(home.join("03_citium/qream_next")).unwrap();
        std::fs::write(
            home.join("ovrin.build.json"),
            serde_json::json!({"projects":{
                "qream":{"root":"03_citium/qream","state":"reference","superseded_by":"qream_next"},
                "qream_next":{"root":"03_citium/qream_next"},
                "old_tool":{"root":"03_citium/old_tool","state":"reference"},
                "vasm":{"root":"03_citium/vasm","state":"paused"}}})
            .to_string(),
        )
        .unwrap();
        let trees = reference_trees(home);
        assert_eq!(trees.len(), 2, "{trees:?}");
        assert_eq!(
            in_reference("03_citium/qream/crates/x.rs", &trees),
            Some(true)
        );
        assert_eq!(in_reference("03_citium/old_tool/a.md", &trees), Some(false));
        assert_eq!(
            in_reference("03_citium/qream_next/crates/x.rs", &trees),
            None
        );
        assert_eq!(in_reference("03_citium/vasm/README.md", &trees), None);
    }

    #[test]
    fn lorengine_settings_mark_reference_trees_before_the_manifest() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        std::fs::create_dir_all(home.join("03_citium/qream_next")).unwrap();
        // The manifest only names the projects; it marks none.
        std::fs::write(
            home.join("ovrin.build.json"),
            serde_json::json!({"projects":{
                "qream":{"root":"03_citium/qream"},
                "qream_next":{"root":"03_citium/qream_next"},
                "tool":{"root":"03_citium/tool","state":"reference"}}})
            .to_string(),
        )
        .unwrap();
        let settings = home.join("hook-reference.json");
        std::fs::write(
            &settings,
            r#"{"schema":1,"reference":[{"project":"qream","superseded_by":"qream_next","decision":"OD-2026-10-10-18"}]}"#,
        )
        .unwrap();
        let marks = reference_marks_at(&settings);
        assert_eq!(marks, [("qream".to_owned(), Some("qream_next".to_owned()))]);
        let trees: Vec<_> = reference_successors_with(home, marks)
            .into_iter()
            .map(|(root, next)| (root, next.is_some()))
            .collect();
        assert_eq!(in_reference("03_citium/qream/src/a.rs", &trees), Some(true));
        assert_eq!(
            in_reference("03_citium/tool/a.md", &trees),
            Some(false),
            "manifest's own mark"
        );
        assert_eq!(in_reference("03_citium/qream_next/src/a.rs", &trees), None);
        // Settings take precedence over the manifest for the same project.
        std::fs::write(
            home.join("ovrin.build.json"),
            serde_json::json!({"projects":{
                "qream":{"root":"03_citium/qream","state":"reference"},
                "qream_next":{"root":"03_citium/qream_next"}}})
            .to_string(),
        )
        .unwrap();
        let trees = reference_successors_with(home, reference_marks_at(&settings));
        assert_eq!(trees.len(), 1);
        assert!(trees[0].1.is_some(), "the settings' successor stands");
        // Malformed, unknown fields, wrong schema, oversized: nothing is marked.
        for bad in [
            "not json",
            r#"{"schema":1,"reference":[{"project":"qream","extra":1}]}"#,
            r#"{"schema":2,"reference":[{"project":"qream"}]}"#,
        ] {
            std::fs::write(&settings, bad).unwrap();
            assert!(reference_marks_at(&settings).is_empty(), "{bad}");
        }
        std::fs::write(&settings, " ".repeat(5000)).unwrap();
        assert!(reference_marks_at(&settings).is_empty());
        assert!(reference_marks_at(&home.join("absent.json")).is_empty());
    }
}

#[cfg(test)]
mod test_material_tests {
    #[test]
    fn tests_and_their_data_are_recognised() {
        for path in [
            "04_zavent/lorengine/tests/instant_hooks.rs",
            "04_zavent/lorengine/tests/fixtures/transcripts/codex_rollout.jsonl",
            "03_citium/qream_next/crates/qream-session/tests/halt.rs",
            "02_ovrin/soliton/src/test_layout.py",
            "02_ovrin/soliton/src/layout_test.go",
            "02_ovrin/soliton/ui/Pane.test.ts",
            "04_zavent/lorengine/src/decide/checkpoint/job/tests.rs",
        ] {
            assert!(super::is_test_material(path), "{path}");
        }
        for path in [
            "04_zavent/lorengine/src/instant_hooks.rs",
            "fixture/0.md",
            "06_memory/runs/qream/2026-10-21_qream_correction/OUTCOME.md",
            "04_zavent/lorengine/src/testing_notes.md",
        ] {
            assert!(!super::is_test_material(path), "{path}");
        }
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;

    fn chunk(path: &str) -> crate::types::Chunk {
        crate::types::Chunk {
            id: path.into(),
            content_hash: String::new(),
            file_path: path.into(),
            corpus: crate::types::CorpusKind::Project,
            chunk_type: crate::types::ChunkType::Document,
            language: None,
            symbol: None,
            section_headers: Vec::new(),
            content: String::new(),
            line_start: 1,
            line_end: 1,
            modified_at_unix_ms: 0,
            indexed_at_unix_ms: 0,
            session_id: None,
            turn_start: None,
            turn_end: None,
            metadata: Default::default(),
            source_reference: None,
        }
    }

    fn candidate(
        id: &str,
        side: &str,
        layer: Option<&str>,
        session: bool,
        share: f32,
    ) -> HookCandidate {
        let mut metadata = std::collections::BTreeMap::new();
        if let Some(layer) = layer {
            metadata.insert("layer".to_owned(), layer.to_owned());
            metadata.insert("author".to_owned(), "agent".to_owned());
        }
        HookCandidate {
            in_scope: false,
            routed: None,
            path_terms: 0,
            linked: None,
            eligible: true,
            chunk: crate::types::Chunk {
                id: id.into(),
                content_hash: id.into(),
                file_path: format!("docs/{id}.md"),
                corpus: crate::types::CorpusKind::Project,
                chunk_type: crate::types::ChunkType::Document,
                language: None,
                symbol: None,
                section_headers: Vec::new(),
                content: format!("lantern relay {id}"),
                line_start: 1,
                line_end: 1,
                modified_at_unix_ms: 1,
                indexed_at_unix_ms: 0,
                session_id: session.then(|| format!("claude:{id}")),
                turn_start: None,
                turn_end: None,
                metadata,
                source_reference: None,
            },
            side: side.into(),
            lexical: None,
            semantic: None,
            coverage: crate::subject::Coverage {
                matched: 2,
                distinct_matched: 2,
                distinct_total: 2,
                anchored: false,
                weight: 1.0,
                share,
            },
            passage: format!("lantern relay {id}"),
        }
    }

    #[test]
    fn a_record_changed_after_the_clock_keeps_its_earlier_passages() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("status.md");
        std::fs::write(
            &file,
            "# Status\n- 2099-01-09: begun\n- 2099-03-01: planned close, a deadline\n- 2099-01-12: later entry\nmore of the later entry\n",
        )
        .unwrap();
        let changed = time::PrimitiveDateTime::new(
            crate::query_stores::text::parse_iso("2099-01-13").unwrap(),
            time::Time::from_hms(12, 0, 0).unwrap(),
        )
        .assume_utc()
        .unix_timestamp()
            * 1000;
        let passage = |start: u32, end: u32, text: &str| {
            let mut c = chunk(&file.display().to_string());
            c.line_start = start;
            c.line_end = end;
            c.content = text.into();
            c.modified_at_unix_ms = changed;
            c
        };
        let as_of = "2099-01-11T04:59:59Z";
        let day = Some("2099-01-10");
        let mut files = FileDating::default();
        // Before the first later entry: there at the clock, its planned date notwithstanding.
        assert!(written_by(
            &passage(
                1,
                3,
                "# Status\n- 2099-01-09: begun\n- 2099-03-01: planned close"
            ),
            as_of,
            day,
            &mut files
        ));
        // The later entry itself is not.
        assert!(!written_by(
            &passage(4, 5, "- 2099-01-12: later entry\nmore of the later entry"),
            as_of,
            day,
            &mut files
        ));
        // A record with no stamped later entry is judged whole.
        let bare = folder.path().join("OUTCOME.md");
        std::fs::write(&bare, "# Outcome\nno stamps here\n").unwrap();
        let mut whole = passage(1, 2, "# Outcome");
        whole.file_path = bare.display().to_string();
        assert!(!written_by(&whole, as_of, day, &mut files));
        // A session is judged by its own clock.
        let mut session = passage(1, 1, "x");
        session.session_id = Some("claude:x".into());
        assert!(!written_by(&session, as_of, day, &mut files));
        // Without the passage rule, the whole file's change decides.
        let mut early = passage(1, 1, "x");
        early.modified_at_unix_ms = 1;
        assert!(written_by(&early, as_of, day, &mut files));
    }

    #[test]
    fn stamps_are_read_where_they_say_when_a_line_was_written() {
        let day = "2026-10-20";
        assert_eq!(
            leading_day("- 2026-10-21 09:00: done", day).as_deref(),
            Some("2026-10-21")
        );
        assert_eq!(
            leading_day("## 21 Oct 2026, evening", day).as_deref(),
            Some("2026-10-21")
        );
        assert_eq!(
            leading_day("| 3 Nov | wave 2 |", day).as_deref(),
            Some("2026-11-03")
        );
        assert_eq!(
            leading_day("Updated: 22 October 2026", day).as_deref(),
            Some("2026-10-22")
        );
        assert_eq!(
            leading_day("Date: 2026-10-19", day).as_deref(),
            Some("2026-10-19")
        );
        assert_eq!(leading_day("The close is due 2026-10-30.", day), None);
        assert_eq!(leading_day("4 decisions recorded", day), None);
        assert_eq!(leading_day("3 tests passed", day), None);
    }

    #[test]
    fn a_day_only_clock_bounds_what_was_written_by_its_end() {
        let context =
            crate::planes::episodes::EventContext::from_event(&json!({"timestamp": "2026-10-21"}));
        assert_eq!(context.date.as_deref(), Some("2026-10-21"));
        let as_of = context.as_of.expect("a day bounds the instant");
        assert!(as_of.as_str() > "2026-10-21T12:00:00Z");
        assert!(as_of.as_str() <= "2026-10-22T14:00:00Z");
        let exact = crate::planes::episodes::EventContext::from_event(
            &json!({"timestamp": "2026-10-21T10:00:00Z"}),
        );
        assert_eq!(exact.as_of.as_deref(), Some("2026-10-21T10:00:00Z"));
    }

    fn planted_runs(home: &std::path::Path, campaigns: &[(&str, &str, &[&str])]) {
        for (project, campaign, records) in campaigns {
            let root = home.join("06_memory/runs").join(project).join(campaign);
            std::fs::create_dir_all(&root).unwrap();
            for record in *records {
                let path = root.join(record);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "state").unwrap();
            }
        }
    }

    #[test]
    fn the_campaign_routes_offer_a_named_projects_folders_at_the_clock() {
        let home = tempfile::tempdir().unwrap();
        let mut campaigns: Vec<(&str, &str, &[&str])> = vec![
            ("lantern", "2026-10-02_relay_build", &["status.md"]),
            (
                "lantern",
                "2026-10-09_relay_repair",
                &["STATE_OF_PLAY.md", "status.md"],
            ),
            ("lantern", "2026-10-20_after_the_clock", &["status.md"]),
            ("lantern", "2026-09-30_first", &["inbox/status.md"]),
            ("ember", "2026-10-05_relay_audit", &["status.md"]),
        ];
        // A project with many campaigns: only the latest begun by the clock lead.
        let many: Vec<String> = (1..=9).map(|d| format!("2026-10-0{d}_wave_{d}")).collect();
        for name in &many {
            campaigns.push(("quarry", name.as_str(), &["status.md"]));
        }
        planted_runs(home.path(), &campaigns);
        let offer = |prompt: &str, names: bool| -> Vec<String> {
            campaign_offer(
                prompt,
                Some("2026-10-12"),
                None,
                None,
                home.path(),
                names,
                2,
            )
            .into_iter()
            .map(|(_, unit)| unit)
            .collect()
        };
        // Route 2: the named project's folders begun by the clock, latest first.
        assert_eq!(
            offer("what did we do on lantern last week", false),
            [
                "lantern/2026-10-09_relay_repair",
                "lantern/2026-10-02_relay_build"
            ]
        );
        // Many campaigns: the two latest before the clock, never a later one.
        assert_eq!(
            offer("where did quarry stand", false),
            ["quarry/2026-10-09_wave_9", "quarry/2026-10-08_wave_8"]
        );
        // Route 3: two name words reach another project's folder and lead.
        assert_eq!(
            offer("the relay audit we ran", true)[0],
            "ember/2026-10-05_relay_audit"
        );
        // One name word alone reaches nothing without its project.
        assert!(offer("the audit we ran", true).is_empty());
        // One name word beside the named project leads within it.
        assert_eq!(
            offer("lantern relay build", true)[0],
            "lantern/2026-10-02_relay_build"
        );
        let root = home.path().join("06_memory/runs/lantern");
        assert_eq!(
            state_records(&root.join("2026-10-09_relay_repair"), home.path()),
            [
                "06_memory/runs/lantern/2026-10-09_relay_repair/STATE_OF_PLAY.md",
                "06_memory/runs/lantern/2026-10-09_relay_repair/status.md"
            ]
        );
        assert_eq!(
            state_records(&root.join("2026-09-30_first"), home.path()),
            ["06_memory/runs/lantern/2026-09-30_first/inbox/status.md"]
        );
    }

    #[test]
    fn copies_of_campaign_records_are_shadows() {
        for path in [
            "06_memory/runs/qream/2026-10-09_sheet_spine/proof-cases/done/a/campaign/OUTCOME.md",
            "06_memory/runs/x/2026-10-01_y/preparation-revisions/r1-before-fix/ROADMAP.md",
            "06_memory/runs/x/2026-10-01_y/revisions/OUTCOME.md",
            "06_memory/runs/x/2026-10-01_y/switch/packs/z/DEPLOYMENT_ORDER.md",
            "06_memory/runs/x/2026-10-01_y/run_artifacts/a/frozen/status.md",
            "06_memory/runs/x/2026-10-01_y/policy-before/OUTCOME.md",
            "06_memory/runs/x/2026-10-01_y/old_superseded/OUTCOME.md",
            "06_memory/runs/x/2026-10-01_y/done/packfaults-3/OUTCOME.md",
        ] {
            assert!(is_shadow(path), "{path}");
        }
        for path in [
            "06_memory/runs/qream/2026-10-09_sheet_spine/OUTCOME.md",
            "06_memory/runs/fable/2026-10-02_prepared_work/OPERATOR_DECISIONS.json",
            "06_memory/runs/qream/2026-10-10-probe-t24/status.md",
            "04_zavent/lorengine/src/before_after.rs",
        ] {
            assert!(!is_shadow(path), "{path}");
        }
        let home = tempfile::tempdir().unwrap();
        planted_runs(
            home.path(),
            &[(
                "lantern",
                "2026-10-09_relay_repair",
                &["OUTCOME.md", "work/T01/OUTCOME.md", "c01/status.md"],
            )],
        );
        let at = |p: &str| home.path().join(p).display().to_string();
        assert!(copies_root_record(&at(
            "06_memory/runs/lantern/2026-10-09_relay_repair/work/T01/OUTCOME.md"
        )));
        // A sub-unit's own record, with none of that name at the root, is current.
        assert!(!copies_root_record(&at(
            "06_memory/runs/lantern/2026-10-09_relay_repair/c01/status.md"
        )));
        assert!(!copies_root_record(&at(
            "06_memory/runs/lantern/2026-10-09_relay_repair/OUTCOME.md"
        )));
    }

    #[test]
    fn the_routes_fire_only_where_the_words_point_to_the_past() {
        for asked in [
            "where did the hook repair stand yesterday?",
            "what was the state of the audit?",
            "remind me what happened with the shell work",
            "how far did we get before the pause",
            "we decided something about the loadout, find it",
        ] {
            assert!(crate::subject::points_to_past(asked), "{asked}");
        }
        for nothing in [
            "pick up where the last session left off",
            "read the handover and continue where we stopped",
            "where were we?",
        ] {
            assert!(!crate::subject::names_something(nothing), "{nothing}");
        }
        assert!(crate::subject::names_something(
            "where did the hook latency work stop?"
        ));
        for present in [
            "why is the bar widget blank?",
            "make the bar widget blue",
            "what does the qream window show now?",
        ] {
            assert!(!crate::subject::points_to_past(present), "{present}");
        }
    }

    #[test]
    fn the_hits_campaign_leads_when_no_campaign_is_named() {
        let home = tempfile::tempdir().unwrap();
        planted_runs(
            home.path(),
            &[
                ("lantern", "2026-10-09_relay_repair", &["status.md"]),
                ("ember", "2026-10-05_audit", &["status.md"]),
                ("ember", "2026-10-20_later", &["status.md"]),
            ],
        );
        let hit = |path: &str, rank: usize, eligible: bool| {
            let mut c = candidate(path, "working", None, false, 0.5);
            c.chunk.file_path = path.into();
            c.lexical = Some(rank);
            c.eligible = eligible;
            c
        };
        let pool = vec![
            hit(
                "06_memory/runs/lantern/2026-10-09_relay_repair/REPORT.md",
                0,
                true,
            ),
            hit(
                "06_memory/runs/lantern/2026-10-09_relay_repair/work/a.md",
                3,
                true,
            ),
            hit("06_memory/runs/ember/2026-10-05_audit/notes.md", 40, true),
            hit("06_memory/runs/ember/2026-10-05_audit/more.md", 41, false),
            hit("06_memory/runs/ember/2026-10-20_later/REPORT.md", 0, true),
            hit("04_zavent/lantern/src/main.rs", 0, true),
        ];
        let units: Vec<String> = lead_campaigns(&pool, Some("2026-10-12"), home.path(), 2)
            .into_iter()
            .map(|(_, unit)| unit)
            .collect();
        // The later campaign is past the clock; the code folder is no campaign.
        assert_eq!(units, ["lantern/2026-10-09_relay_repair"]);
    }

    #[test]
    fn a_worker_gets_a_state_record_only_for_a_campaign_it_names() {
        let words = |t: &str| -> std::collections::BTreeSet<String> {
            crate::subject::words(t).into_iter().collect()
        };
        let path = "06_memory/runs/lorengine/2026-10-20_hook_repair/status.md";
        assert!(is_state_record(path));
        assert!(is_state_record(
            "06_memory/runs/x/2026-10-01_y/STATE_OF_PLAY.md"
        ));
        assert!(!is_state_record("06_memory/runs/x/2026-10-01_y/REPORT.md"));
        let t = "check the hook repair numbers";
        assert!(names_campaign_of(path, &words(t), t));
        let t = "read 2026-10-20_hook_repair first";
        assert!(names_campaign_of(path, &words(t), t));
        let t = "fix the hook latency";
        assert!(!names_campaign_of(path, &words(t), t));
    }

    #[test]
    fn routed_sessions_are_placed_and_routed_records_are_ranked() {
        let mut pool = Vec::new();
        for (id, place, share, line) in [("a1", 0, 0.2, 5), ("a2", 0, 0.6, 9), ("b1", 1, 0.1, 1)] {
            let mut c = candidate(id, "working", None, false, share);
            c.chunk.file_path = format!("runs/{place}/status.md");
            c.chunk.line_start = line;
            c.routed = Some(place);
            pool.push(c);
        }
        let mut s = candidate("s1", "private", Some("reference"), true, 0.0);
        s.routed = Some(OFFERED_SESSION_PLACE);
        pool.push(s);
        // A word hit on a routed record stays in the pool beside the route's choice.
        let mut other = candidate("a3", "working", None, false, 0.9);
        other.chunk.file_path = "runs/0/status.md".into();
        pool.push(other);
        pool.push(candidate("kept", "working", None, false, 0.5));
        let routed = take_routed(&mut pool);
        let ids: Vec<&str> = routed.iter().map(|c| c.chunk.id.as_str()).collect();
        assert_eq!(ids, ["s1"]);
        // Each record's passage most about the prompt joins the ranked pool, unplaced.
        let rest: Vec<&str> = pool.iter().map(|c| c.chunk.id.as_str()).collect();
        assert_eq!(rest, ["a3", "kept", "a2", "b1"]);
        assert!(pool.iter().all(|c| c.routed.is_none()));
    }
}
