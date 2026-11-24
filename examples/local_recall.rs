use lorengine::query_stores::{
    self,
    ask::{self, AskRequest},
    text::Names,
    Sources, SpokenSide, StoreKind,
};
use std::fs;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let sources = Sources::under_home(home.path());
    fs::create_dir_all(sources.names.parent().unwrap())?;
    fs::write(&sources.names, r#"[{"canonical":"Orchard"}]"#)?;
    let source = sources.runs.join("orchard/2026-11-01_demo/OUTCOME.md");
    fs::create_dir_all(source.parent().unwrap())?;
    fs::write(
        &source,
        "# Orchard\n\n## Outcome\nThe orchard irrigation pump uses a cobalt valve.\n",
    )?;
    let stores = home.path().join("stores");
    query_stores::update(&stores, &sources, &[StoreKind::Campaigns])?;
    let side = SpokenSide {
        identity: lorengine::source_readers::CallerIdentity::Worker,
        allowed: false,
        reason: "synthetic example".into(),
    };
    for question in ["Orchard irrigation pump", "unicorn nebula schedule"] {
        let answer = ask::ask(
            &stores,
            &Names::load(&sources.names),
            &AskRequest {
                question: question.into(),
                stores: vec![StoreKind::Campaigns],
                limit: 5,
                ..Default::default()
            },
            &side,
        )?;
        println!("{}", serde_json::to_string_pretty(&answer)?);
    }
    Ok(())
}
