//! Read-only memory calls through the same query-store core as the CLI.
use super::reader;
use lorengine::{
    query_stores::{
        self,
        ask::{Answer, AskRequest, Hit},
        text::Names,
        Sources, SpokenSide, StoreKind, StoreStatus,
    },
    Result,
};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Session {
    pub folder: PathBuf,
    pub side: SpokenSide,
    names: Names,
}
impl Session {
    #[cfg(test)]
    pub fn fixture(folder: PathBuf, side: SpokenSide) -> Self {
        Self {
            folder,
            side,
            names: Names::default(),
        }
    }
    pub fn open(root: &Path, config_source: Option<&Path>) -> Result<Self> {
        let folder =
            super::super::super::adapter::stores::stores_folder(None, Some(root), config_source)?;
        let sources = Sources::from_environment()?;
        Ok(Self {
            folder,
            side: query_stores::spoken_side(None),
            names: Names::load(&sources.names),
        })
    }
    pub fn default_stores(&self) -> Vec<StoreKind> {
        StoreKind::STORES
            .into_iter()
            .filter(|kind| self.side.allows_store(*kind))
            .collect()
    }
    pub fn status(&self) -> Result<Vec<StoreStatus>> {
        query_stores::status_for(&self.folder, &self.side)
    }
    pub fn ask(&self, request: &AskRequest) -> Result<Answer> {
        reader::ask(&self.folder, &self.names, request, &self.side)
    }
    /// Saves the answer as one file an agent can be handed; returns its path.
    pub fn save(&self, answer: &Answer) -> Result<PathBuf> {
        query_stores::handoff::save(&self.folder, answer, &self.side)
    }
    pub fn open_source(&self, hit: &Hit) -> Result<query_stores::SourceProjection> {
        query_stores::open_source_projection(&self.folder, hit.store, &hit.passage, &self.side)
    }
    pub fn candidates(
        &self,
        since: &str,
        limit: usize,
    ) -> Result<query_stores::contradictions::Report> {
        query_stores::contradictions::contradictions(
            &self.folder,
            &self.names,
            since,
            &[],
            limit,
            &self.side,
        )
    }
    pub fn candidate_source(
        &self,
        side: &query_stores::contradictions::Side,
    ) -> Result<query_stores::SourceProjection> {
        query_stores::open_source_projection(
            &self.folder,
            StoreKind::parse(&side.store)?,
            &side.passage,
            &self.side,
        )
    }
    pub fn refresh_caller(&mut self) -> bool {
        let side = query_stores::spoken_side(None);
        let narrowed = self.side.allowed && !side.allowed;
        self.side = side;
        narrowed
    }
    pub fn caller_label(&self) -> String {
        if self.side.identity == query_stores::CallerIdentity::Own {
            "Your session · own".into()
        } else {
            format!("{} · working", self.side.identity.label())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn l04_shared_session_defaults_status_and_source_open_obey_core() {
        let home = tempfile::tempdir().unwrap();
        let sources = Sources::under_home(home.path());
        std::fs::create_dir_all(&sources.runs).unwrap();
        let campaign = sources.runs.join("lorengine/2026-10-23_proof");
        std::fs::create_dir_all(&campaign).unwrap();
        std::fs::write(
            campaign.join("OUTCOME.md"),
            "# Lorengine checkpoint\n\n## Outcome\nFinite checkpoint evidence stays attributed.\n",
        )
        .unwrap();
        let folder = home.path().join("stores");
        query_stores::update(&folder, &sources, &[StoreKind::Campaigns]).unwrap();
        // A corrupt planted private store demonstrates filtering before any private open.
        std::fs::write(
            folder.join("voice.sqlite"),
            "private fixture is not a database",
        )
        .unwrap();
        let session = Session {
            folder: folder.clone(),
            side: SpokenSide {
                identity: lorengine::query_stores::CallerIdentity::Worker,
                allowed: false,
                reason: "planted worker".into(),
            },
            names: Names::default(),
        };
        assert_eq!(
            session.default_stores(),
            vec![StoreKind::Campaigns, StoreKind::Decisions]
        );
        let status = session.status().unwrap();
        assert!(status.iter().all(|s| s.store != StoreKind::Voice));
        assert_eq!(session.caller_label(), "Worker · working");
        let request = AskRequest {
            question: "checkpoint evidence".into(),
            limit: 20,
            ..Default::default()
        };
        let answer = session.ask(&request).unwrap();
        assert!(!answer.hits.is_empty());
        let source = session.open_source(&answer.hits[0]).unwrap();
        assert!(source
            .text
            .as_deref()
            .unwrap()
            .contains("Finite checkpoint evidence"));
        assert_eq!(source.comparison, query_stores::SourceComparison::Same);
        let receipt = answer.hits[0].passage.indexed_blake3.clone();
        std::fs::write(
            &answer.hits[0].passage.path,
            "# Lorengine checkpoint\n\n## Outcome\nUpdated checkpoint evidence stays attributed.\n",
        )
        .unwrap();
        let changed = session.open_source(&answer.hits[0]).unwrap();
        assert_eq!(changed.comparison, query_stores::SourceComparison::Changed);
        assert_eq!(answer.hits[0].passage.indexed_blake3, receipt);
        let mut legacy = answer.hits[0].clone();
        legacy.passage.indexed_blake3 = None;
        assert_eq!(
            session.open_source(&legacy).unwrap().comparison,
            query_stores::SourceComparison::Unknown
        );
        std::fs::write(&answer.hits[0].passage.path, "short").unwrap();
        let missing = session.open_source(&answer.hits[0]).unwrap();
        assert_eq!(missing.comparison, query_stores::SourceComparison::Changed);
        assert!(missing.text.is_none());
        let mut planted = answer.hits[0].clone();
        planted.store = StoreKind::Voice;
        assert!(session.open_source(&planted).is_err());
        let own = Session {
            folder,
            side: SpokenSide {
                identity: lorengine::query_stores::CallerIdentity::Own,
                allowed: true,
                reason: "planted own".into(),
            },
            names: Names::default(),
        };
        assert_eq!(own.default_stores(), StoreKind::STORES.to_vec());
        assert_eq!(own.caller_label(), "Your session · own");
    }
    #[test]
    fn l04_unknown_badge_renders_the_core_identity_without_promotion() {
        let session = Session::fixture(
            "/example/stores".into(),
            SpokenSide {
                identity: query_stores::CallerIdentity::Unknown,
                allowed: false,
                reason: "planted unknown".into(),
            },
        );
        assert_eq!(session.caller_label(), "Unknown · working");
        assert!(!session.default_stores().contains(&StoreKind::Voice));
    }
    #[test]
    #[ignore = "requires the frozen companion CLI and preserves the actual native caller"]
    fn l04_candidate_report_matches_compiled_cli_for_native_caller() {
        let binary = std::env::var_os("LORENGINE_L04_PARITY_BIN").expect("explicit companion CLI");
        let fixture = tempfile::tempdir().unwrap();
        let sources = Sources::under_home(fixture.path());
        let note = sources
            .voice
            .join("2026-10-21-2026-10-21-18_56/corrected_transcript.md");
        std::fs::create_dir_all(note.parent().unwrap()).unwrap();
        std::fs::write(&note, "# Corrected transcript\n\n---\n\n[0] Shared build folders and shared target folders keep one project build.\n").unwrap();
        std::fs::write(&sources.agents, "# Sample rule\n\nUse private build folders and separate target folders for each project build.\n").unwrap();
        let folder = fixture.path().join("stores");
        query_stores::update(&folder, &sources, &[StoreKind::Voice, StoreKind::Decisions]).unwrap();
        let session = Session {
            folder: folder.clone(),
            side: query_stores::spoken_side(None),
            names: Names::load(&Sources::from_environment().unwrap().names),
        };
        let before: Vec<_> = [StoreKind::Voice, StoreKind::Decisions]
            .into_iter()
            .map(|kind| std::fs::read(kind.file(&folder)).unwrap())
            .collect();
        let report = session.candidates("2026-10-18", 20).unwrap();
        if session.side.allowed {
            assert!(!report.candidates.is_empty());
        } else {
            assert!(report.candidates.is_empty());
        }
        let output = std::process::Command::new(binary)
            .args([
                "contradictions",
                "--since",
                "2026-10-18",
                "--limit",
                "20",
                "--json",
                "--stores-dir",
            ])
            .arg(&folder)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut shown = serde_json::to_value(&report).unwrap();
        let mut cli: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        shown.as_object_mut().unwrap().remove("milliseconds");
        cli.as_object_mut().unwrap().remove("milliseconds");
        assert_eq!(
            shown, cli,
            "complete candidate report differs from compiled CLI"
        );
        let after: Vec<_> = [StoreKind::Voice, StoreKind::Decisions]
            .into_iter()
            .map(|kind| std::fs::read(kind.file(&folder)).unwrap())
            .collect();
        assert_eq!(before, after);
        if let Some(out) = std::env::var_os("LORENGINE_L04_CAPTURE") {
            std::fs::write(std::path::Path::new(&out).join(format!("cli-tui-candidates-parity-{}.json", session.side.identity.label().to_lowercase())), serde_json::to_vec_pretty(&serde_json::json!({"caller":session.side.identity.label(), "native_identity_unchanged":true, "candidate_count":report.candidates.len(), "store_bytes_unchanged":true, "equal":true, "report":shown})).unwrap()).unwrap();
        }
    }
}
