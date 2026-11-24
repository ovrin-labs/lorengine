//! Explicit opt-in storage tooling; does not select or change the standing index.
use clap::{Parser, Subcommand};
use lorengine::{
    light_store::{measure, LightStore},
    store::Store,
};
use std::path::PathBuf;
#[derive(Parser)]
#[command(name = "lorengine-light-store", version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Read one explicitly identified JSON generation into an explicit SQLite file.
    Migrate {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        generation: String,
        #[arg(long)]
        database: PathBuf,
    },
    /// Measure a fresh explicit store, without embedding or changing defaults.
    Measure {
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        generation: String,
        #[arg(long)]
        database: PathBuf,
        #[arg(long)]
        query: String,
        #[arg(long, default_value_t = 20)]
        repeats: usize,
    },
}
fn run() -> lorengine::Result<()> {
    match Args::parse().command {
        Command::Migrate {
            project,
            generation,
            database,
        } => {
            let generation = Store::new(&project).load(&generation)?;
            LightStore::open(&database)?.migrate(&generation)?;
            println!(
                "{}",
                serde_json::json!({"files":generation.manifest.file_count,"chunks":generation.manifest.chunk_count,"dimensions":generation.manifest.embedding_dimensions})
            );
        }
        Command::Measure {
            project,
            generation,
            database,
            query,
            repeats,
        } => {
            let generation = Store::new(&project).load(&generation)?;
            println!(
                "{}",
                serde_json::to_string(&measure(&generation, &database, &query, repeats)?)?
            );
        }
    }
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("{}", error.public_class());
        std::process::exit(1);
    }
}
