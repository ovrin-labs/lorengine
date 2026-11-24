//! Thin fronts over `lorengine::query_stores`: `ask`, `contradictions` and `stores update|status`.
//! They read no project configuration unless `--config` is given, start no daemon and load no model.
use clap::Subcommand;
use lorengine::query_stores::{self, ask::AskRequest, text, Sources, StoreKind};
use lorengine::{error::IoContext, Error, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Subcommand)]
pub enum StoresCommand {
    /// Bring the stores up to date with their sources; only changed sources are re-read.
    Update {
        /// One store (campaigns, voice, decisions); repeat or separate by commas. Default: all.
        #[arg(long = "store", value_delimiter = ',')]
        stores: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show each store's size, passages and when it was last updated; reads only.
    Status {
        #[arg(long)]
        json: bool,
    },
}

/// The stores folder: `--stores`, else the configured state folder, else `~/.lorengine/stores`.
pub fn stores_folder(
    explicit: Option<&Path>,
    project: Option<&Path>,
    config: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        return Ok(dir.to_path_buf());
    }
    if let Some(file) = config {
        let text = std::fs::read_to_string(file).at(file)?;
        let config = lorengine::config::Config::from_toml(&text)?;
        let root = match (config.indexing.state_root, project) {
            (Some(root), _) => root,
            (None, Some(project)) => project.to_path_buf(),
            (None, None) => std::env::current_dir().at(".")?,
        };
        return Ok(query_stores::stores_dir(&root.join(".lorengine")));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| Error::Config("HOME is not set".into()))?;
    Ok(query_stores::stores_dir(&home.join(".lorengine")))
}

fn kinds(words: &[String]) -> Result<Vec<StoreKind>> {
    words
        .iter()
        .filter(|w| !w.trim().is_empty())
        .map(|w| StoreKind::parse(w))
        .collect()
}

fn print(lines: Vec<String>) {
    for line in lines {
        println!("{line}");
    }
}

fn print_json(value: &impl serde::Serialize) -> Result<()> {
    serde_json::to_writer_pretty(std::io::stdout().lock(), value)?;
    println!();
    Ok(())
}

pub fn stores(command: StoresCommand, folder: &Path) -> Result<()> {
    match command {
        StoresCommand::Update { stores, json } => {
            let sources = Sources::from_environment()?;
            let receipts = query_stores::update(folder, &sources, &kinds(&stores)?)?;
            if json {
                return print_json(&receipts);
            }
            print(
                receipts
                    .iter()
                    .map(|r| {
                        format!(
                            "{}: {} sources, {} re-read, {} removed, {} passages, {} bytes, {} ms -- {}",
                            r.store.name(),
                            r.units,
                            r.changed,
                            r.removed,
                            r.passages,
                            r.bytes,
                            r.milliseconds,
                            r.path.display()
                        )
                    })
                    .collect(),
            );
        }
        StoresCommand::Status { json } => {
            let status = query_stores::status(folder)?;
            if json {
                return print_json(&status);
            }
            print(
                status
                    .iter()
                    .map(|s| {
                        if s.built {
                            format!(
                                "{}: {} sources, {} passages, {} bytes, updated {} in {} ms -- {}",
                                s.store.name(),
                                s.units,
                                s.passages,
                                s.bytes,
                                s.updated_at.as_deref().unwrap_or("?"),
                                s.update_ms.as_deref().unwrap_or("?"),
                                s.path.display()
                            )
                        } else {
                            format!("{}: not built -- {}", s.store.name(), s.path.display())
                        }
                    })
                    .collect(),
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn ask(
    folder: &Path,
    question: &[String],
    stores: &[String],
    about: Option<String>,
    from: Option<String>,
    to: Option<String>,
    kind: Option<String>,
    limit: usize,
    directive: Option<&Path>,
    json: bool,
    save: bool,
) -> Result<()> {
    let question = question.join(" ");
    if question.trim().is_empty() && about.is_none() && from.is_none() && kind.is_none() {
        return Err(Error::InvalidInput(
            "ask needs words or a filter (--about, --from, --kind)".into(),
        ));
    }
    let sources = Sources::from_environment()?;
    let names = text::Names::load(&sources.names);
    let spoken = query_stores::spoken_side(directive);
    let answer = query_stores::ask::ask(
        folder,
        &names,
        &AskRequest {
            question,
            stores: kinds(stores)?,
            project: about,
            from,
            to,
            kind,
            limit,
            today: None,
        },
        &spoken,
    )?;
    // The saved path goes to standard error so `--json` output stays one document.
    if save {
        let path = query_stores::handoff::save(folder, &answer, &spoken)?;
        eprintln!("saved for an agent: {}", path.display());
    }
    if json {
        return print_json(&answer);
    }
    print(answer.lines());
    Ok(())
}

/// One reference-day default shared by CLI and memory candidates.
pub fn contradiction_since(since: Option<String>) -> String {
    match since {
        Some(day) => day,
        None => text::iso(
            text::today()
                .checked_sub(time::Duration::days(7))
                .unwrap_or_else(text::today),
        ),
    }
}

pub fn contradictions(
    folder: &Path,
    since: Option<String>,
    rule_files: &[PathBuf],
    limit: usize,
    directive: Option<&Path>,
    json: bool,
) -> Result<()> {
    let since = contradiction_since(since);
    let sources = Sources::from_environment()?;
    let names = text::Names::load(&sources.names);
    let spoken = query_stores::spoken_side(directive);
    let report = query_stores::contradictions::contradictions(
        folder, &names, &since, rule_files, limit, &spoken,
    )?;
    if json {
        return print_json(&report);
    }
    print(report.lines());
    Ok(())
}
