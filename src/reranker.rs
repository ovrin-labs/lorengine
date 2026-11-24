//! Optional second-stage reranker. A pinned local command scores (query, document) pairs for the
//! top fused candidates; the stage never runs unless configured and never replaces the
//! fused order on failure (the receipt reports `degraded` instead).

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::RerankConfig;
use crate::embedder::{digest, resolve_program, run_command};
use crate::error::{Error, Result};
use crate::types::{RerankState, RerankStatus};

#[derive(Debug, Clone)]
pub struct Reranker {
    config: RerankConfig,
}

#[derive(Serialize)]
struct Request<'a> {
    model_id: &'a str,
    model_path: Option<&'a Path>,
    query: &'a str,
    documents: &'a [String],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    scores: Vec<f32>,
}

impl Reranker {
    /// `None` when the stage is off. Pinned artifacts are checked at construction.
    pub fn build(config: &RerankConfig) -> Result<Option<Self>> {
        if !config.enabled {
            return Ok(None);
        }
        let mut config = config.clone();
        let program = resolve_program(&config.command[0])
            .map_err(|e| Error::Config(format!("rerank executable unavailable: {e}")))?;
        config.command[0] = program.to_string_lossy().into_owned();
        let reranker = Self { config };
        reranker.verify()?;
        Ok(Some(reranker))
    }

    fn verify(&self) -> Result<()> {
        let c = &self.config;
        if let Some(path) = &c.model_path {
            if !path.is_file() {
                return Err(Error::Config(format!(
                    "rerank model does not exist: {}",
                    path.display()
                )));
            }
            if let Some(expected) = &c.model_blake3 {
                if !digest(path)?.eq_ignore_ascii_case(expected.trim()) {
                    return Err(Error::Config("rerank model digest mismatch".into()));
                }
            }
        }
        if let Some(expected) = &c.command_blake3 {
            if !digest(Path::new(&c.command[0]))?.eq_ignore_ascii_case(expected.trim()) {
                return Err(Error::Config("rerank command digest mismatch".into()));
            }
        }
        Ok(())
    }

    pub fn depth(&self) -> usize {
        self.config.depth
    }

    pub fn status_for(config: &RerankConfig, reranker: Option<&Self>) -> RerankStatus {
        let mut reasons = Vec::new();
        let state = match reranker {
            None => {
                reasons.push("rerank stage is not enabled; fused order is final".into());
                RerankState::Off
            }
            Some(r) => match r.verify() {
                Ok(()) => {
                    reasons.push(
                        "configured and artifacts match pins; no query has exercised it yet".into(),
                    );
                    RerankState::Unverified
                }
                Err(e) => {
                    reasons.push(e.to_string());
                    RerankState::Blocked
                }
            },
        };
        RerankStatus {
            state,
            model_id: config.model_id.clone(),
            depth: config.depth,
            model_path: config.model_path.clone(),
            model_blake3: config.model_blake3.clone(),
            tool_blake3: config.command_blake3.clone(),
            scored: 0,
            reasons,
        }
    }

    /// Relevance scores in input order (higher is better).
    pub fn score(&self, query: &str, documents: &[String]) -> Result<Vec<f32>> {
        self.verify()?;
        if documents.is_empty() {
            return Ok(Vec::new());
        }
        let c = &self.config;
        let limit = c.max_output_bytes as usize;
        let docs: Vec<String> = documents
            .iter()
            .map(|d| d.chars().take(c.max_document_chars).collect())
            .collect();
        let body = serde_json::to_vec(&Request {
            model_id: &c.model_id,
            model_path: c.model_path.as_deref(),
            query,
            documents: &docs,
        })?;
        if body.len() > limit {
            return Err(Error::Embedding("rerank input limit exceeded".into()));
        }
        let out = run_command(
            Path::new(&c.command[0]),
            &c.command[1..],
            &body,
            limit,
            Duration::from_secs(c.timeout_seconds),
        )?;
        let response: Response = serde_json::from_slice(&out)
            .map_err(|e| Error::Embedding(format!("invalid rerank JSON: {e}")))?;
        if response.scores.len() != docs.len() || response.scores.iter().any(|s| !s.is_finite()) {
            return Err(Error::Embedding(
                "rerank backend returned malformed scores".into(),
            ));
        }
        Ok(response.scores)
    }
}
