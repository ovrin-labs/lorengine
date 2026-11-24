//! Native synchronous command hook; never starts another process or a daemon.
//!
//! A slow answer is better than none: the hook is bounded only by a guard against a runaway query.
//! Each prompt's outcome is recorded for the status line (per session, in the user's runtime folder),
//! so the status shows what the hook actually did, never what the index merely looks like.
use lorengine::instant_hooks::{
    filed_voice_notes, outcome_details, respond_noticed, HookSettings, GUARD_MS, MAX_EVENT_BYTES,
};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The guard is a setting (LORENGINE_HOOK_GUARD_MS); it stops a loop, never a slow answer.
fn guard() -> Duration {
    let ms = std::env::var("LORENGINE_HOOK_GUARD_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(GUARD_MS)
        .clamp(1_000, GUARD_MS);
    Duration::from_millis(ms)
}

/// Where this session's outcome is kept: `$XDG_RUNTIME_DIR/lorengine/hooks/<session>.json`
/// (`LORENGINE_HOOK_STATE` overrides the folder). Never /tmp.
fn state_file(session: &str) -> Option<PathBuf> {
    let folder = std::env::var_os("LORENGINE_HOOK_STATE")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("lorengine/hooks"))
        })?;
    let name: String = session
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(80)
        .collect();
    Some(folder.join(format!(
        "{}.json",
        if name.is_empty() { "unknown" } else { &name }
    )))
}

fn record(file: &Option<PathBuf>, value: serde_json::Value) {
    let Some(file) = file else { return };
    let Some(folder) = file.parent() else { return };
    if std::fs::create_dir_all(folder).is_err() {
        return;
    }
    let temporary = file.with_extension("json.new");
    if std::fs::write(&temporary, value.to_string()).is_ok() {
        let _ = std::fs::rename(&temporary, file);
    }
}

/// Where filed voice notes are kept (`LORENGINE_VOICE_FILED` overrides it).
fn voice_root() -> Option<PathBuf> {
    std::env::var_os("LORENGINE_VOICE_FILED")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("06_memory/runs/voice")))
}

/// Notes announced to this session so far, kept at most (today's setting).
const ANNOUNCED_KEPT: usize = 32;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// Lookups a relation self-check times (today's setting).
const CHECK_SAMPLES: usize = 200;

/// `--relation-check STORE [WORKING]`: an offline count of one published relation and its lookup
/// times. The caller's side is settled first; nothing it may not observe is opened or counted.
fn relation_check() -> i32 {
    let args: Vec<PathBuf> = std::env::args_os().skip(2).map(PathBuf::from).collect();
    let Some(store) = args.first() else {
        eprintln!("usage: lorengine-instant-hook --relation-check STORE [WORKING]");
        return 2;
    };
    let side = lorengine::query_stores::spoken_side(None);
    if !args
        .iter()
        .all(|path| lorengine::query_stores::may_observe_source(&side, path, "working"))
    {
        println!("{}", serde_json::json!({"refused": side.reason}));
        return 3;
    }
    match lorengine::planes::episodes::self_check(
        store,
        args.get(1).map(PathBuf::as_path),
        CHECK_SAMPLES,
    ) {
        Ok(check) => {
            println!("{}", serde_json::json!(check));
            0
        }
        Err(error) => {
            println!("{}", serde_json::json!({"failed": error.public_class()}));
            1
        }
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("{} {}", env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--relation-check") {
        std::process::exit(relation_check());
    }
    let start = Instant::now();
    // Off returns before even reading stdin, resolving paths, or inspecting arguments. On, the
    // side is settled once, from the harness's own event (an unreadable event from the environment).
    let (response, log) = if !HookSettings::switched_on() {
        (serde_json::json!({}), Vec::new())
    } else {
        let adapter = std::env::args().nth(1).unwrap_or_default();
        let mut input = Vec::new();
        if std::io::stdin()
            .take(MAX_EVENT_BYTES as u64 + 1)
            .read_to_end(&mut input)
            .is_err()
        {
            (serde_json::json!({}), Vec::new())
        } else {
            let event = serde_json::from_slice::<serde_json::Value>(&input).ok();
            // The session's side is settled from the harness's own event, not the hook's folder.
            let settings = match &event {
                Some(event) => HookSettings::from_event(&adapter, event),
                None => HookSettings::from_environment(),
            };
            let session = event
                .as_ref()
                .and_then(|v| v.get("session_id").and_then(|s| s.as_str()))
                .map(str::to_owned)
                .unwrap_or_default();
            let file = state_file(&session);
            // The session's previous prompt: when it was asked and which voice notes it was told of.
            let previous = file
                .as_ref()
                .and_then(|f| std::fs::read(f).ok())
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
            // A notice preserves a completed real prompt, but must close an unfinished
            // answering record. This keeps the established last-prompt display truthful.
            let notice = event
                .as_ref()
                .and_then(|v| v.get("prompt").and_then(|p| p.as_str()))
                .is_some_and(lorengine::instant_hooks::is_harness_notice);
            let file = if notice
                && previous
                    .as_ref()
                    .and_then(|p| p.get("state"))
                    .and_then(|s| s.as_str())
                    != Some("answering")
            {
                None
            } else {
                file
            };
            let mut announced: Vec<String> = previous
                .as_ref()
                .filter(|_| settings.private_eligible())
                .and_then(|p| p.get("voice"))
                .and_then(|v| v.as_array())
                .map(|v| {
                    v.iter()
                        .filter_map(|n| n.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            // A note filed since the session's previous prompt opens the answer, once per note.
            let fresh = if settings.private_eligible() {
                match (
                    previous
                        .as_ref()
                        .and_then(|p| p.get("at_ms"))
                        .and_then(|v| v.as_u64()),
                    voice_root(),
                ) {
                    (Some(since), Some(root)) => filed_voice_notes(&root, since, &announced),
                    _ => Vec::new(),
                }
            } else {
                Vec::new()
            };
            let notices: Vec<String> = fresh.iter().map(|(_, line)| line.clone()).collect();
            let asked = now_ms();
            // Answering is on record before the work, so a hook the harness cuts off shows as cut off.
            record(
                &file,
                serde_json::json!({"state": "answering", "adapter": adapter, "at_ms": asked,
                    "voice": announced}),
            );
            let (response, log, outcome, shown) =
                respond_noticed(&adapter, &input, &settings, start + guard(), &notices);
            if shown {
                announced.extend(fresh.into_iter().map(|(name, _)| name));
                let surplus = announced.len().saturating_sub(ANNOUNCED_KEPT);
                announced.drain(..surplus);
            }
            // Every recorded start has a final record, including NotAsked. A notice
            // that preserves an already completed prompt never wrote a new start.
            let mut final_record = outcome_details(&outcome, &log, &settings);
            final_record["adapter"] = serde_json::json!(adapter);
            final_record["at_ms"] = serde_json::json!(asked);
            final_record["took_ms"] = serde_json::json!(start.elapsed().as_millis() as u64);
            final_record["voice"] = serde_json::json!(announced);
            record(&file, final_record);
            (response, log)
        }
    };
    // One line per failed side: side and reason word only, never a path, value or store text.
    let mut stderr = std::io::stderr().lock();
    for line in log {
        let _ = writeln!(stderr, "{line}");
    }
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{response}");
}
