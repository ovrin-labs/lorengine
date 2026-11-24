//! One thin call to the same answer path used by `ask --json`.
use lorengine::query_stores::{
    ask::{self, Answer, AskRequest},
    text::Names,
    SpokenSide,
};
use lorengine::Result;
use std::path::Path;

pub fn ask(
    folder: &Path,
    names: &Names,
    request: &AskRequest,
    side: &SpokenSide,
) -> Result<Answer> {
    ask::ask(folder, names, request, side)
}

/// Result of one finite read. Cancellation discards it; dropping joins the owned read.
/// No detached read may survive leaving the TUI.
pub struct Pending<T> {
    receiver: std::sync::mpsc::Receiver<lorengine::Result<T>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl<T: Send + 'static> Pending<T> {
    pub fn start(read: impl FnOnce() -> lorengine::Result<T> + Send + 'static) -> Self {
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = sender.send(read());
        });
        Self {
            receiver,
            worker: Some(worker),
        }
    }
    pub fn poll(&mut self) -> Option<lorengine::Result<T>> {
        match self.receiver.try_recv() {
            Ok(answer) => {
                self.join();
                Some(answer)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.join();
                Some(Err(lorengine::Error::Protocol(
                    "store read ended without a result".into(),
                )))
            }
        }
    }
    fn join(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lorengine::query_stores::{self, text, Sources, StoreKind};
    use std::{fs, path::Path};

    fn write(path: &Path, value: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value).unwrap();
    }

    #[test]
    fn l04_twenty_questions_match_cli_library_tuples_and_interpretation() {
        let home = tempfile::tempdir().unwrap();
        let sources = Sources::under_home(home.path());
        write(
            &sources.names,
            r#"[{"canonical":"Lorengine"},{"canonical":"QROC"}]"#,
        );
        let campaign = sources.runs.join("lorengine/2026-10-23_checkpoint");
        write(&campaign.join("OUTCOME.md"), "# Lorengine checkpoint\n\n## Outcome\nCheckpoint updates finish with source evidence.\n");
        write(&campaign.join("RETROSPECTIVE.md"), "# Closed 2026-10-23\nVerdict: met. Checkpoint updates finish.\n- Fault: stale source.\n");
        write(&sources.agents, "# Rules\n\n## Checkpoint\nLorengine updates finish at a checkpoint.\n\n## Privacy\nSource evidence stays attributed.\n");
        let folder = home.path().join("stores");
        query_stores::update(
            &folder,
            &sources,
            &[StoreKind::Campaigns, StoreKind::Decisions],
        )
        .unwrap();
        let names = Names::load(&sources.names);
        let side = SpokenSide {
            identity: lorengine::query_stores::CallerIdentity::Worker,
            allowed: false,
            reason: "worker".into(),
        };
        let today = text::parse_iso("2026-10-25").unwrap();
        let questions = [
            "checkpoint update",
            "campaign verdict",
            "Lorengine checkpoint",
            "source evidence",
            "campaigns in October",
            "campaigns yesterday",
            "rules checkpoint",
            "missing zqxv",
            "updates this week",
            "campaign faults",
            "checkpoint timeline",
            "source privacy",
            "updates since 2026-10-01",
            "campaigns on 2026-10-23",
            "Lorengine verdicts",
            "decisions checkpoint",
            "source rules",
            "campaign outcome",
            "checkpoint by date",
            "updates today",
        ];
        let mut nonempty = 0;
        for (i, question) in questions.iter().enumerate() {
            let request = AskRequest {
                question: (*question).into(),
                today: Some(today),
                limit: 20,
                project: (i == 2).then(|| "lorengine".into()),
                from: (i == 3).then(|| "2026-10-01".into()),
                kind: (i == 6).then(|| "rule".into()),
                ..Default::default()
            };
            let shown = ask(&folder, &names, &request, &side).unwrap();
            let cli = ask::ask(&folder, &names, &request, &side).unwrap();
            let tuples = |answer: &Answer| {
                answer
                    .hits
                    .iter()
                    .map(|h| {
                        serde_json::json!([
                            h.store,
                            h.passage.reference,
                            h.passage.path,
                            h.passage.line,
                            h.passage.locator,
                            h.excerpt,
                            h.passage.standing
                        ])
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(tuples(&shown), tuples(&cli), "{question}");
            assert_eq!(
                serde_json::to_value(&shown.interpretation).unwrap(),
                serde_json::to_value(&cli.interpretation).unwrap(),
                "{question}"
            );
            nonempty += usize::from(!shown.hits.is_empty());
        }
        assert!(
            nonempty >= 8,
            "meaningful populated comparisons: {nonempty}/20"
        );
    }

    #[test]
    fn l04_cancelled_read_is_joined_and_cannot_replace_next_answer() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = finished.clone();
        let pending = Pending::start(move || {
            worker_finished.store(true, Ordering::SeqCst);
            Ok("discarded")
        });
        drop(pending);
        assert!(finished.load(Ordering::SeqCst));
        let mut next = Pending::start(|| Ok("new answer"));
        next.worker.take().unwrap().join().unwrap();
        assert_eq!(next.poll().unwrap().unwrap(), "new answer");
    }
    #[test]
    #[ignore = "requires the frozen companion CLI; run through the L04 parity gate"]
    fn l04_twenty_questions_match_compiled_cli_ordered_tuples() {
        use serde_json::{json, Value};
        let binary = std::path::PathBuf::from(
            std::env::var_os("LORENGINE_L04_PARITY_BIN").expect("explicit companion CLI"),
        );
        let fixture = tempfile::tempdir().unwrap();
        let sources = Sources::under_home(fixture.path());
        let campaign = sources.runs.join("lorengine/2026-10-23_checkpoint");
        write(&campaign.join("OUTCOME.md"), "# Lorengine checkpoint\n\n## Outcome\nCheckpoint updates finish with source evidence.\n");
        write(&campaign.join("RETROSPECTIVE.md"), "# Closed 2026-10-23\nVerdict: met. Checkpoint updates finish.\n- Fault: stale source.\n");
        write(&sources.agents, "# Rules\n\n## Checkpoint\nLorengine updates finish at a checkpoint.\n\n## Privacy\nSource evidence stays attributed.\n");
        let folder = fixture.path().join("stores");
        query_stores::update(
            &folder,
            &sources,
            &[StoreKind::Campaigns, StoreKind::Decisions],
        )
        .unwrap();
        let snapshot = || {
            StoreKind::ALL
                .into_iter()
                .filter_map(|kind| {
                    let path = kind.file(&folder);
                    if path.exists() {
                        Some((kind.name(), fs::read(path).unwrap()))
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        let before = snapshot();
        // Both fronts sample the same real native caller/environment and canonical names.
        let side = query_stores::spoken_side(None);
        let names = Names::load(&Sources::from_environment().unwrap().names);
        let today = text::today();
        let questions = [
            "checkpoint update",
            "campaign verdict",
            "Lorengine checkpoint",
            "source evidence",
            "campaigns in October",
            "campaigns yesterday",
            "rules checkpoint",
            "missing zqxv",
            "updates this week",
            "campaign faults",
            "checkpoint timeline",
            "source privacy",
            "updates since 2026-10-01",
            "campaigns on 2026-10-23",
            "Lorengine verdicts",
            "decisions checkpoint",
            "source rules",
            "campaign outcome",
            "checkpoint by date",
            "updates today",
        ];
        let tuples = |value: &Value| {
            value["hits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| {
                    json!([
                        h["store"],
                        h["reference"],
                        h["path"],
                        h["line"],
                        h["locator"],
                        h["excerpt"],
                        h["standing"]
                    ])
                })
                .collect::<Vec<_>>()
        };
        let mut records = Vec::new();
        let mut nonempty = 0;
        for (i, question) in questions.iter().enumerate() {
            let request = AskRequest {
                question: (*question).into(),
                today: Some(today),
                limit: if i == 9 { 40 } else { 20 },
                project: (i == 2).then(|| "lorengine".into()),
                from: (i == 3).then(|| "2026-10-01".into()),
                to: (i == 3).then(|| "2026-10-31".into()),
                kind: (i == 6).then(|| "agents".into()),
                stores: if i == 4 {
                    vec![StoreKind::Campaigns]
                } else if i == 15 {
                    vec![StoreKind::Decisions]
                } else {
                    Vec::new()
                },
            };
            let shown =
                serde_json::to_value(ask(&folder, &names, &request, &side).unwrap()).unwrap();
            let mut command = std::process::Command::new(&binary);
            command
                .args(["ask", question, "--json", "--stores-dir"])
                .arg(&folder)
                .arg("--limit")
                .arg(request.limit.to_string());
            for (flag, value) in [
                ("--about", &request.project),
                ("--from", &request.from),
                ("--to", &request.to),
                ("--kind", &request.kind),
            ] {
                if let Some(value) = value {
                    command.arg(flag).arg(value);
                }
            }
            for store in &request.stores {
                command.arg("--store").arg(store.name());
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{question}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(text::today(), today, "reference day changed during replay");
            let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(tuples(&shown), tuples(&cli), "{question}");
            assert_eq!(shown["interpretation"], cli["interpretation"], "{question}");
            assert_eq!(shown["total"], cli["total"], "{question}");
            nonempty += usize::from(!tuples(&shown).is_empty());
            records.push(json!({"question":question, "limit":request.limit, "interpretation":shown["interpretation"], "tuples":tuples(&shown), "total":shown["total"], "equal":true}));
        }
        assert!(
            nonempty >= 8,
            "meaningful populated comparisons: {nonempty}/20"
        );
        assert_eq!(before, snapshot(), "CLI/TUI reads changed store bytes");
        if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
            std::fs::write(std::path::Path::new(&out).join(format!("cli-tui-twenty-parity-{}.json", side.identity.label().to_lowercase())), serde_json::to_vec_pretty(&json!({"caller":side.identity.label(), "reference_day":text::iso(today), "compiled_cli":binary, "questions":20, "nonempty":nonempty, "store_bytes_unchanged":true, "comparisons":records})).unwrap()).unwrap();
        }
    }
}
