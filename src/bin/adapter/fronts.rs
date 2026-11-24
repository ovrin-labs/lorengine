//! Presentation only: all admission, planning and candidate decisions belong to the library.
use clap::Subcommand;
use lorengine::{config::Config, error::IoContext, policy_v2, Error, Result};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Subcommand)]
pub enum PolicyCommand {
    Page,
    Explain { path: String },
    Find { name: String },
}
#[derive(Debug, Subcommand)]
pub enum DecideCommand {
    Status,
    Train {
        #[arg(long)]
        point: String,
        #[arg(long)]
        set: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    Admit {
        #[arg(long)]
        point: String,
        #[arg(long)]
        candidate: PathBuf,
        #[arg(long)]
        set: PathBuf,
    },
}
pub fn census(root: &Path, config: &Config) -> Result<policy_v2::PolicyCensus> {
    lorengine::indexer::configured_census(root, config)
}
pub fn policy(root: &Path, config: &Config, command: Option<PolicyCommand>) -> Result<Value> {
    match command.unwrap_or(PolicyCommand::Page) {
        PolicyCommand::Page => Ok(Value::String(lorengine::indexer::policy_page(
            root, config,
        )?)),
        PolicyCommand::Explain { path } => Ok(serde_json::to_value(
            lorengine::indexer::policy_explain(root, config, Path::new(&path))?,
        )?),
        PolicyCommand::Find { name } => Ok(serde_json::to_value(
            lorengine::indexer::listed_pointers(root, config, &name)?,
        )?),
    }
}

pub fn status() -> Value {
    serde_json::json!({"installed":lorengine::decide::installed(), "baseline":"rust-rule", "points":["admission","padding","turn-state"], "training_device":"cpu"})
}
fn point(name: &str) -> Result<lorengine::decide::Point> {
    use lorengine::decide::Point;
    match name {
        "admission" => Ok(Point::Admission),
        "padding" => Ok(Point::Padding),
        "turn-state" => Ok(Point::TurnState),
        _ => Err(Error::InvalidInput(
            "point must be admission, padding or turn-state".into(),
        )),
    }
}
pub fn decide(command: Option<DecideCommand>, json: bool) -> Result<()> {
    use lorengine::decide::{self, Decider};
    match command.unwrap_or(DecideCommand::Status) {
        DecideCommand::Status => output(&status(), json),
        DecideCommand::Train {
            point: name,
            set,
            out,
        } => {
            let bytes = std::fs::read(&set).at(&set)?;
            let candidate = decide::train(
                point(&name)?,
                &bytes,
                &decide::TrainingRequest {
                    device: "cpu".into(),
                    ledger_id: None,
                    seed: 42,
                    epochs: 20,
                },
                &Default::default(),
            )?;
            candidate.save(&out)?;
            output(&candidate, json)
        }
        DecideCommand::Admit {
            point: name,
            candidate,
            set,
        } => {
            let candidate = decide::Candidate::load(&candidate)?;
            let point = point(&name)?;
            if candidate.point() != point {
                return Err(Error::InvalidInput("candidate point mismatch".into()));
            }
            let bytes = std::fs::read(&set).at(&set)?;
            let record = decide::admit(&candidate, &decide::Rule(point), &bytes)?;
            output(&record, json)?;
            if !record.admitted() {
                return Err(Error::InvalidInput(format!(
                    "admission refused: {}",
                    record.reasons.join("; ")
                )));
            }
            Ok(())
        }
    }
}
pub fn check_plan(plan: &lorengine::types::WorkPlan) -> Result<()> {
    if plan.blocked {
        Err(Error::InvalidInput(format!(
            "plan refused: {}",
            plan.reasons.join("; ")
        )))
    } else {
        Ok(())
    }
}
/// Field/value table, shared by command output and the scrollable terminal view.
pub fn lines(value: &Value) -> Vec<String> {
    if let Value::String(page) = value {
        return page.lines().map(str::to_owned).collect();
    }
    fn visit(prefix: &str, value: &Value, lines: &mut Vec<String>) {
        match value {
            Value::Object(map) if !map.is_empty() => {
                for (key, value) in map {
                    visit(
                        &if prefix.is_empty() {
                            key.clone()
                        } else {
                            format!("{prefix}.{key}")
                        },
                        value,
                        lines,
                    );
                }
            }
            _ => lines.push(format!("{prefix:<28}  {value}")),
        }
    }
    let mut lines = Vec::new();
    visit("", value, &mut lines);
    lines
}
pub fn output(value: &impl Serialize, json: bool) -> Result<()> {
    if json {
        serde_json::to_writer_pretty(std::io::stdout().lock(), value)?;
        println!();
    } else {
        let value = serde_json::to_value(value)?;
        for line in lines(&value) {
            println!("{line}");
        }
    }
    Ok(())
}
