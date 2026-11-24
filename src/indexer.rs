//! Read-only planning and bounded corpus preparation.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::chunking::chunk_file;
use crate::config::Config;
use crate::corpus::CorpusPolicy;
use crate::error::{Error, IoContext, Result};
use crate::query_stores::{self, SpokenSide};
use crate::types::{Chunk, FileRecord, OmissionCode, SourceOmission, WorkPlan};

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct PreparedCorpus {
    #[serde(default)]
    pub omissions: Vec<SourceOmission>,
    pub files: Vec<FileRecord>,
    pub chunks: Vec<Chunk>,
    pub skipped: u64,
    pub bytes: u64,
    /// Policy v2 decisions this walk made, when `indexing.policy_v2` is on.
    #[serde(default)]
    pub policy_census: Option<crate::policy_v2::PolicyCensus>,
}

/// Resolve configured roots beneath the project root.
pub fn configured_roots(project_root: &Path, config: &Config) -> Result<Vec<PathBuf>> {
    let policy = CorpusPolicy::new(project_root, config)?;
    let mut roots = BTreeSet::new();
    for root in config
        .corpus
        .roots
        .iter()
        .chain(config.corpus.chat_paths.iter())
    {
        roots.insert(policy.confine(root)?);
    }
    if roots.is_empty() {
        roots.insert(policy.project_root().to_path_buf());
    }
    Ok(roots.into_iter().collect())
}

/// Estimate a mutation without reading file contents or writing state.
pub fn plan(
    project_root: &Path,
    config: &Config,
    scopes: &[PathBuf],
    operation: &str,
    existing_generation: Option<String>,
) -> Result<WorkPlan> {
    let policy = CorpusPolicy::new(project_root, config)?;
    let mut considered = 0_u64;
    let mut indexable = 0_u64;
    let mut skipped = 0_u64;
    let mut bytes = 0_u64;
    let mut visited = BTreeSet::new();
    for scope in scopes {
        let scope = policy.confine(scope)?;
        if !scope.exists() {
            considered = considered.saturating_add(1);
            skipped = skipped.saturating_add(1);
            continue;
        }
        walk(&policy, &scope, &mut |_: &Path| {}, &mut |path| {
            if !visited.insert(path.to_path_buf()) {
                return Ok(());
            }
            considered = considered.saturating_add(1);
            if policy.should_index(path)? {
                let metadata = fs::metadata(path).at(path)?;
                indexable = indexable.saturating_add(1);
                bytes = bytes.saturating_add(metadata.len());
            } else {
                skipped = skipped.saturating_add(1);
            }
            Ok(())
        })?;
    }
    let mut reasons = Vec::new();
    let (max_files, max_bytes) = policy.job_limits(config);
    if indexable > max_files {
        reasons.push(format!(
            "{} indexable files exceeds max_files_per_job {}",
            indexable, max_files
        ));
    }
    if bytes > max_bytes {
        reasons.push(format!(
            "{} bytes exceeds max_bytes_per_job {}",
            bytes, max_bytes
        ));
    }
    let blocked = !reasons.is_empty();
    Ok(WorkPlan {
        operation: operation.to_owned(),
        scope: if scopes.len() == 1 {
            scopes[0].clone()
        } else {
            project_root.to_path_buf()
        },
        files_considered: considered,
        files_indexable: indexable,
        files_skipped: skipped,
        bytes_indexable: bytes,
        embed_chunks: 0,
        sample_chunks: 0,
        sample_chunks_per_second: 0,
        estimate_threads: 2,
        estimated_milliseconds: 0,
        existing_generation,
        will_write: !blocked,
        blocked,
        reasons,
    })
}

/// Read and chunk every admitted file in the supplied scopes.
pub fn prepare(project_root: &Path, config: &Config, scopes: &[PathBuf]) -> Result<PreparedCorpus> {
    // Preflight the entire job using metadata only: no admitted source is read
    // before both hard caps and every requested scope have been checked.
    let preview = plan(project_root, config, scopes, "prepare", None)?;
    if preview.blocked {
        return Err(Error::Config(preview.reasons.join("; ")));
    }
    let policy = CorpusPolicy::new(project_root, config)?;
    let (max_files, max_bytes) = policy.job_limits(config);
    let mut prepared = PreparedCorpus::default();
    let mut visited = BTreeSet::new();
    let mut pruned_decisions = std::collections::BTreeMap::new();
    for scope in scopes {
        let scope = policy.confine(scope)?;
        if !scope.exists() {
            prepared.skipped = prepared.skipped.saturating_add(1);
            tracing::warn!(path = %scope.display(), "omitted missing scope; retaining explicit deletion semantics");
            continue;
        }
        let mut pruned = |path: &Path| {
            if let Some(decision) = policy
                .boundary_decision(path)
                .filter(|d| d.side == "working")
            {
                pruned_decisions.insert(path.to_path_buf(), decision);
            }
        };
        walk(&policy, &scope, &mut pruned, &mut |path| {
            if !visited.insert(path.to_path_buf()) {
                return Ok(());
            }
            if !policy.should_index(path)? {
                prepared.skipped = prepared.skipped.saturating_add(1);
                tracing::warn!(path = %path.display(), "omitted source by admission policy");
                return Ok(());
            }
            if prepared.files.len() as u64 >= max_files {
                return Err(Error::Config("index job exceeded max_files_per_job".into()));
            }
            let metadata = fs::metadata(path).at(path)?;
            prepared.bytes = prepared.bytes.saturating_add(metadata.len());
            if prepared.bytes > max_bytes {
                return Err(Error::Config("index job exceeded max_bytes_per_job".into()));
            }
            let corpus = policy.corpus_kind(path);
            match chunk_file(path, policy.record_base(path), corpus) {
                Ok((file, chunks)) => {
                    prepared.files.push(file);
                    prepared.chunks.extend(chunks);
                }
                Err(Error::InvalidInput(message)) => {
                    // Locators can themselves contain words like "empty" or "nul".
                    // Classify the refusal, not the source name.
                    let relative = path
                        .strip_prefix(policy.record_base(path))
                        .map_err(|_| Error::PathOutsideRoot(path.to_path_buf()))?
                        .to_string_lossy()
                        .replace('\\', "/");
                    let lower = message
                        .replace(path.to_string_lossy().as_ref(), "")
                        .replace(&relative, "")
                        .to_ascii_lowercase();
                    let code = if lower.contains("empty") {
                        OmissionCode::Empty
                    } else if lower.contains("microphone segments") {
                        OmissionCode::NoMicrophoneSegments
                    } else if lower.contains("collid") || lower.contains("collision") {
                        OmissionCode::LocatorCollision
                    } else if lower.contains("utf-8") || lower.contains("utf8") {
                        OmissionCode::NonUtf8
                    } else if lower.contains("nul") {
                        OmissionCode::NulByte
                    } else if lower.contains("changed") {
                        OmissionCode::ChangedDuringRead
                    } else if lower.contains("no searchable") {
                        OmissionCode::NoSearchableMessages
                    } else {
                        OmissionCode::UnsupportedContent
                    };
                    prepared.skipped += 1;
                    prepared.omissions.push(SourceOmission {
                        path: path
                            .strip_prefix(policy.record_base(path))
                            .map_err(|_| Error::PathOutsideRoot(path.to_path_buf()))?
                            .to_string_lossy()
                            .replace('\\', "/"),
                        code,
                        detail: message,
                    });
                }
                Err(Error::Io { source, .. }) => {
                    prepared.skipped += 1;
                    prepared.omissions.push(SourceOmission {
                        path: path
                            .strip_prefix(policy.record_base(path))
                            .map_err(|_| Error::PathOutsideRoot(path.to_path_buf()))?
                            .to_string_lossy()
                            .replace('\\', "/"),
                        code: OmissionCode::UnsupportedContent,
                        detail: format!("unreadable source: {source}"),
                    });
                }
                Err(error) => return Err(error),
            }
            Ok(())
        })?;
    }
    if config.indexing.policy_v2 {
        let mut tally = census_identity(&policy);
        for (path, d) in &pruned_decisions {
            tally.pruned_boundaries += 1;
            *tally.pruned_by_rule.entry(d.rule.clone()).or_default() += 1;
            let relative = path
                .strip_prefix(project_root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            tally.explanations.insert(relative, d.clone());
        }
        let mut chunk_counts = std::collections::BTreeMap::<&str, u64>::new();
        for chunk in &prepared.chunks {
            *chunk_counts.entry(&chunk.file_path).or_default() += 1;
        }
        for path in &visited {
            if let Some(d) = policy.file_decision(path)?.filter(|d| d.side == "working") {
                let relative = path
                    .strip_prefix(policy.record_base(path))
                    .map_err(|_| Error::PathOutsideRoot(path.clone()))?
                    .to_string_lossy()
                    .replace('\\', "/");
                let chunks = chunk_counts.get(relative.as_str()).copied().unwrap_or(0);
                tally.record(
                    &relative,
                    &d,
                    fs::symlink_metadata(path).at(path)?.len(),
                    chunks,
                );
                if d.admission == "embed" && chunks == 0 {
                    *tally
                        .omissions
                        .entry("unavailable_or_unsearchable".into())
                        .or_default() += 1;
                }
            }
        }
        prepared.policy_census = Some(tally);
    }
    prepared
        .files
        .sort_by(|left, right| left.path.cmp(&right.path));
    prepared.chunks.sort_by(|left, right| {
        left.file_path
            .cmp(&right.file_path)
            .then_with(|| left.line_start.cmp(&right.line_start))
    });
    Ok(prepared)
}

fn walk<P, F>(policy: &CorpusPolicy, scope: &Path, pruned: &mut P, visitor: &mut F) -> Result<()>
where
    P: FnMut(&Path),
    F: FnMut(&Path) -> Result<()>,
{
    walk_observed(policy, scope, None, pruned, visitor)
}

fn walk_observed<P, F>(
    policy: &CorpusPolicy,
    scope: &Path,
    side: Option<&SpokenSide>,
    pruned: &mut P,
    visitor: &mut F,
) -> Result<()>
where
    P: FnMut(&Path),
    F: FnMut(&Path) -> Result<()>,
{
    if side.is_some_and(|side| !policy.may_observe(scope, side)) {
        return Ok(());
    }
    if !scope.exists() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(scope).at(scope)?;
    if metadata.is_file() || metadata.file_type().is_symlink() {
        return visitor(scope);
    }
    if !metadata.is_dir() {
        return Ok(());
    }
    if !policy.should_descend(scope) {
        pruned(scope);
        return Ok(());
    }
    // An unreadable directory is a counted boundary, never an aborted walk.
    let Ok(mut entries) = fs::read_dir(scope).and_then(|r| r.collect::<std::io::Result<Vec<_>>>())
    else {
        pruned(scope);
        return Ok(());
    };
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if side.is_some_and(|side| !policy.may_observe(&path, side)) {
            continue;
        }
        let file_type = entry.file_type().at(&path)?;
        if file_type.is_dir() {
            if policy.should_descend(&path) {
                walk_observed(policy, &path, side, pruned, visitor)?;
            } else {
                pruned(&path);
            }
        } else {
            visitor(&path)?;
        }
    }
    Ok(())
}

/// Read and chunk admitted working text, without loading a model or retaining its contents.
/// Private sources require their dedicated reader; raw private/binary bytes never enter this path.
pub fn census(
    project_root: &Path,
    config: &Config,
    scopes: &[PathBuf],
) -> Result<crate::policy_v2::PolicyCensus> {
    let side = query_stores::spoken_side(None);
    census_for(project_root, config, scopes, &side)
}

/// Configured observation entry: resolve the caller once, before resolving source roots.
pub fn configured_census(
    project_root: &Path,
    config: &Config,
) -> Result<crate::policy_v2::PolicyCensus> {
    let side = query_stores::spoken_side(None);
    let Some(policy) = observation_policy(project_root, config, &side)? else {
        return Ok(Default::default());
    };
    let scopes = observation_scopes(&policy, config, &side)?;
    census_observed(&policy, &scopes, &side)
}

fn observation_policy(
    project_root: &Path,
    config: &Config,
    side: &SpokenSide,
) -> Result<Option<CorpusPolicy>> {
    let absolute = if project_root.is_absolute() {
        project_root.to_path_buf()
    } else {
        std::env::current_dir().at(".")?.join(project_root)
    };
    // This initial root check prevents a private root/alias being opened just to construct policy.
    if !query_stores::may_observe_source(side, &absolute, "working") {
        return Ok(None);
    }
    Ok(Some(CorpusPolicy::new(&absolute, config)?))
}

fn observation_scopes(
    policy: &CorpusPolicy,
    config: &Config,
    side: &SpokenSide,
) -> Result<Vec<PathBuf>> {
    let paths = config
        .corpus
        .roots
        .iter()
        .chain(config.corpus.chat_paths.iter())
        .cloned()
        .collect::<Vec<_>>();
    let paths = if paths.is_empty() {
        vec![policy.project_root().to_path_buf()]
    } else {
        paths
    };
    let mut scopes = BTreeSet::new();
    for path in paths {
        if let Some(path) = policy.observed_scope(&path, side)? {
            scopes.insert(path);
        }
    }
    Ok(scopes.into_iter().collect())
}

fn census_for(
    project_root: &Path,
    config: &Config,
    scopes: &[PathBuf],
    side: &SpokenSide,
) -> Result<crate::policy_v2::PolicyCensus> {
    let Some(policy) = observation_policy(project_root, config, side)? else {
        return Ok(Default::default());
    };
    census_observed(&policy, scopes, side)
}

fn census_observed(
    policy: &CorpusPolicy,
    scopes: &[PathBuf],
    side: &SpokenSide,
) -> Result<crate::policy_v2::PolicyCensus> {
    let project_root = policy.project_root();
    let mut tally = census_identity(policy);
    let mut visited = BTreeSet::new();
    let mut pruned = BTreeSet::new();
    for scope in scopes {
        let Some(scope) = policy.observed_scope(scope, side)? else {
            continue;
        };
        walk_observed(
            policy,
            &scope,
            Some(side),
            &mut |p: &Path| {
                pruned.insert(p.to_path_buf());
            },
            &mut |path| {
                if !visited.insert(path.to_path_buf()) {
                    return Ok(());
                }
                if let Some(d) = policy.file_decision(path)?.filter(|d| {
                    d.side == "working" && query_stores::may_observe_source(side, path, &d.side)
                }) {
                    let chunks = if policy.should_index(path)? {
                        match chunk_file(path, policy.record_base(path), policy.corpus_kind(path)) {
                            Ok((_, chunks)) => chunks.len() as u64,
                            Err(Error::InvalidInput(_) | Error::Io { .. }) => 0,
                            Err(e) => return Err(e),
                        }
                    } else {
                        0
                    };
                    let relative = path
                        .strip_prefix(policy.record_base(path))
                        .map_err(|_| Error::PathOutsideRoot(path.to_path_buf()))?
                        .to_string_lossy()
                        .replace('\\', "/");
                    tally.record(
                        &relative,
                        &d,
                        fs::symlink_metadata(path).at(path)?.len(),
                        chunks,
                    );
                    if side.allowed && d.admission == "embed" && chunks == 0 {
                        *tally
                            .omissions
                            .entry("unavailable_or_unsearchable".into())
                            .or_default() += 1;
                    }
                }
                Ok(())
            },
        )?;
    }
    for path in pruned {
        if let Some(d) = policy.boundary_decision(&path).filter(|d| {
            d.side == "working" && query_stores::may_observe_source(side, &path, &d.side)
        }) {
            tally.pruned_boundaries += 1;
            *tally.pruned_by_rule.entry(d.rule.clone()).or_default() += 1;
            let relative = path
                .strip_prefix(project_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            tally.explanations.insert(relative, d);
        }
    }
    Ok(tally)
}
fn census_identity(policy: &CorpusPolicy) -> crate::policy_v2::PolicyCensus {
    let roots = policy.namespace_roots();
    crate::policy_v2::PolicyCensus {
        policy_sha256: policy.policy_sha256().into(),
        manifest_sha256: roots.manifest_sha256.clone(),
        manifest_index_sha256: roots.manifest_index_sha256.clone(),
        roots: roots.roles.clone(),
        ..Default::default()
    }
}

/// First bounded sample from the same admitted source/chunker path as the census.
pub fn sample(
    project_root: &Path,
    config: &Config,
    scopes: &[PathBuf],
    limit: usize,
) -> Result<Vec<String>> {
    let policy = CorpusPolicy::new(project_root, config)?;
    let mut sample = Vec::new();
    let mut visited = BTreeSet::new();
    for scope in scopes {
        let scope = policy.confine(scope)?;
        walk(&policy, &scope, &mut |_: &Path| {}, &mut |path| {
            if sample.len() < limit
                && visited.insert(path.to_path_buf())
                && policy.should_index(path)?
            {
                match chunk_file(path, policy.record_base(path), policy.corpus_kind(path)) {
                    Ok((_, chunks)) => sample.extend(
                        chunks
                            .into_iter()
                            .take(limit - sample.len())
                            .map(|c| c.content),
                    ),
                    Err(Error::InvalidInput(_) | Error::Io { .. }) => (),
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        })?;
    }
    Ok(sample)
}

/// Selected policy page shared by every thin front.
pub fn policy_page(project_root: &Path, config: &Config) -> Result<String> {
    Ok(CorpusPolicy::new(project_root, config)?.policy_page())
}

/// A working record name with an admission-checked locator, never embedded text.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct ListedPointer {
    pub path: String,
    pub rule: String,
    pub side: String,
}

/// Find listed records by name, reading directory entries and metadata only.
/// Heavy and excluded subtrees stop at their boundary; symlinks are never followed.
/// A limit fails explicitly rather than silently claiming complete discovery.
pub fn listed_pointers(
    project_root: &Path,
    config: &Config,
    query: &str,
) -> Result<Vec<ListedPointer>> {
    let side = query_stores::spoken_side(None);
    listed_pointers_for(project_root, config, query, &side)
}

fn listed_pointers_for(
    project_root: &Path,
    config: &Config,
    query: &str,
    side: &SpokenSide,
) -> Result<Vec<ListedPointer>> {
    let Some(policy) = observation_policy(project_root, config, side)? else {
        return Ok(Vec::new());
    };
    if !config.indexing.policy_v2 || query.trim().is_empty() {
        return Err(Error::InvalidInput(
            "listed lookup needs a governed policy and a name".into(),
        ));
    }
    let query = query.to_lowercase();
    let scopes = observation_scopes(&policy, config, side)?;
    let mut found = std::collections::BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut pending = scopes;
    while let Some(path) = pending.pop() {
        if !policy.may_observe(&path, side) {
            continue;
        }
        if !seen.insert(path.clone()) {
            continue;
        }
        if seen.len() > 100_000 {
            return Err(Error::Config(
                "listed lookup exceeds 100000 metadata entries; narrow corpus roots".into(),
            ));
        }
        let meta = fs::symlink_metadata(&path).at(&path)?;
        if meta.file_type().is_symlink() || !(meta.is_file() || meta.is_dir()) {
            continue;
        }
        let Some(d) = policy.file_decision(&path)? else {
            continue;
        };
        if !query_stores::may_observe_source(side, &path, &d.side)
            || d.side != "working"
            || (d.admission == "never" && (!meta.is_dir() || d.prune))
        {
            continue;
        }
        let relative = path
            .strip_prefix(policy.record_base(&path))
            .map_err(|_| Error::PathOutsideRoot(path.clone()))?
            .to_string_lossy()
            .replace('\\', "/");
        if d.admission == "list_only" && relative.to_lowercase().contains(&query) {
            found.insert(
                relative.clone(),
                ListedPointer {
                    path: relative,
                    rule: d.rule.clone(),
                    side: d.side.clone(),
                },
            );
        }
        if meta.is_dir() && (policy.should_descend(&path) || d.lists_record_names()) {
            // Unreadable record folders list nothing and never abort the lookup.
            if let Ok(entries) = fs::read_dir(&path) {
                pending.extend(entries.filter_map(|e| e.ok().map(|e| e.path())));
            }
        }
    }
    Ok(found.into_values().collect())
}

/// Explain one source using the same pre-observation guard as census and name lookup.
pub fn policy_explain(
    project_root: &Path,
    config: &Config,
    path: &Path,
) -> Result<crate::policy_v2::Decision> {
    let side = query_stores::spoken_side(None);
    policy_explain_for(project_root, config, path, &side)
}
fn policy_explain_for(
    project_root: &Path,
    config: &Config,
    path: &Path,
    side: &SpokenSide,
) -> Result<crate::policy_v2::Decision> {
    let unavailable = || Error::InvalidInput("source unavailable for this caller".into());
    let policy = observation_policy(project_root, config, side)?.ok_or_else(unavailable)?;
    let path = policy.observed_scope(path, side)?.ok_or_else(unavailable)?;
    // The caller may observe the path; what is missing is a policy to explain, not permission.
    if !config.indexing.policy_v2 {
        return Err(Error::Config(
            "no admission policy is configured; pass --config with the working settings".into(),
        ));
    }
    let decision = policy
        .file_decision(&path)?
        .ok_or_else(|| Error::InvalidInput("no admission policy governs this path".into()))?;
    if !query_stores::may_observe_source(side, &path, &decision.side) {
        return Err(unavailable());
    }
    Ok(decision)
}

#[cfg(test)]
#[path = "../tests/L03/observation.rs"]
mod observation_tests;
