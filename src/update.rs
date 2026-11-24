//! Finite checkpoint reconciliation. No watcher, polling loop or resident worker.
use super::*;
use crate::corpus::{CorpusPolicy, UNREADABLE_RULE};
use crate::error::IoContext;
use crate::light_store::LightStore;
use crate::store::CostMeter;
use crate::types::{FileRecord, OmissionCode, SourceOmission};
use fs2::FileExt;
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

/// Omission detail naming a directory a checkpoint could not list.
const UNREADABLE_DETAIL: &str = "unreadable directory: skipped";

/// Sources have published before this finite pass. The working relation follows the caller's
/// side; the words stores' relations are rebuilt whenever this pass rebuilt their words, in any
/// seat: they are written only beside those private stores and never read back to the caller.
fn publish_relations(
    side: &crate::query_stores::SpokenSide,
    working: &Path,
    words: Option<(&Path, &Path)>, // private, agent
    campaigns: &Path,
    project: &Path,
) -> Result<()> {
    use crate::{planes::episodes, query_stores::may_observe_source};
    if !may_observe_source(side, working, "working") {
        return Ok(());
    }
    let campaigns = may_observe_source(side, &campaigns.join("campaigns.sqlite"), "working")
        .then_some(campaigns);
    episodes::checkpoint(working, campaigns, None, project)?;
    if let Some((private, agent)) = words {
        // The words sync of this same pass read these sources; a relation older than its
        // words store leaves the sessions collection behind its passages.
        for path in [agent, private] {
            if path.is_file() {
                episodes::checkpoint(path, campaigns, Some(working), project)?;
            }
        }
    }
    Ok(())
}

fn private_file(path: &Path) -> Result<File> {
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
        return Err(Error::InvalidPath(path.to_path_buf()));
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .at(path)
}
fn requests(file: &mut File) -> Result<Vec<PathBuf>> {
    file.seek(SeekFrom::Start(0)).at("update queue")?;
    let mut text = String::new();
    file.read_to_string(&mut text).at("update queue")?;
    if text.is_empty() {
        Ok(Vec::new())
    } else {
        Ok(serde_json::from_str(&text)?)
    }
}
fn save(file: &mut File, scopes: &[PathBuf]) -> Result<()> {
    file.set_len(0).at("update queue")?;
    file.seek(SeekFrom::Start(0)).at("update queue")?;
    file.write_all(&serde_json::to_vec(scopes)?)
        .at("update queue")?;
    file.sync_all().at("update queue")
}
fn stamp(m: &fs::Metadata) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec()
    )
}
fn enumerate(
    policy: &CorpusPolicy,
    path: &Path,
    paths: &mut BTreeSet<PathBuf>,
    unreadable: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(Error::Io {
                path: path.to_path_buf(),
                source,
            })
        }
    };
    if metadata.is_dir() {
        if !policy.should_descend(path) {
            return Ok(());
        }
        // An unreadable directory is skipped and counted; every other source is still read.
        let Ok(entries) = fs::read_dir(path).and_then(|r| r.collect::<std::io::Result<Vec<_>>>())
        else {
            unreadable.insert(path.to_path_buf());
            return Ok(());
        };
        for entry in entries {
            enumerate(policy, &entry.path(), paths, unreadable)?;
        }
    } else if policy.should_index(path)?
        || policy.file_decision(path)?.is_some_and(|d| {
            d.side == "working" && matches!(d.admission.as_str(), "list-only" | "list_only")
        })
    {
        paths.insert(path.to_path_buf());
    }
    Ok(())
}

impl Engine {
    /// Reconcile requested scopes at a checkpoint and exit. `None` means queued
    /// behind the existing updater; that owner drains the queue before releasing its lock.
    /// Empty scopes mean the configured roots (including removal from retired roots).
    pub fn update(&self, scopes: &[PathBuf]) -> Result<Option<GenerationManifest>> {
        let side = crate::query_stores::spoken_side(None);
        if !self.store.is_light() {
            return Err(Error::Config(
                "checkpoint update requires the light store".into(),
            ));
        }
        self.ensure_mutation_allowed()?;
        let policy = CorpusPolicy::new(&self.project_root, &self.config)?;
        let scopes = if scopes.is_empty() {
            vec![self.project_root.clone()]
        } else {
            scopes
                .iter()
                .map(|p| policy.confine(p))
                .collect::<Result<Vec<_>>>()?
        };
        let directory = self
            .store
            .light_path()
            .parent()
            .expect("store has parent")
            .to_path_buf();
        crate::store::ensure_private_dir(&directory)?;
        let gate = private_file(&directory.join("update.queue.lock"))?;
        let owner = private_file(&directory.join("update.lock"))?;
        let mut queue = private_file(&directory.join("update.dirty.json"))?;
        let mut inflight = private_file(&directory.join("update.inflight.json"))?;
        gate.lock_exclusive().at(&directory)?;
        let mut pending = requests(&mut queue)?;
        pending.extend(scopes);
        pending.sort();
        pending.dedup();
        save(&mut queue, &pending)?;
        match owner.try_lock_exclusive() {
            Ok(()) => {
                pending.extend(requests(&mut inflight)?);
                pending.sort();
                pending.dedup();
                save(&mut queue, &pending)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                FileExt::unlock(&gate).at(&directory)?;
                return Ok(None);
            }
            Err(source) => {
                return Err(Error::Io {
                    path: directory,
                    source,
                })
            }
        }
        FileExt::unlock(&gate).at(&directory)?;
        loop {
            // Leave requests durable until the pass succeeds, so a stopped updater
            // cannot silently discard its own or another caller's dirty scopes.
            gate.lock_exclusive().at(&directory)?;
            let pass = requests(&mut queue)?;
            save(&mut inflight, &pass)?;
            save(&mut queue, &[])?;
            FileExt::unlock(&gate).at(&directory)?;
            let result = self.reconcile_checkpoint(&pass, &side);
            gate.lock_exclusive().at(&directory)?;
            if result.is_err() {
                let mut retry = requests(&mut queue)?;
                retry.extend(pass);
                retry.sort();
                retry.dedup();
                save(&mut queue, &retry)?;
            }
            save(&mut inflight, &[])?;
            let more = !requests(&mut queue)?.is_empty();
            if result.is_err() || !more {
                FileExt::unlock(&owner).at(&directory)?;
                FileExt::unlock(&gate).at(&directory)?;
                return result.map(Some);
            }
            FileExt::unlock(&gate).at(&directory)?;
        }
    }

    fn reconcile_checkpoint(
        &self,
        requested: &[PathBuf],
        side: &crate::query_stores::SpokenSide,
    ) -> Result<GenerationManifest> {
        let operation = self.begin_mutation("update")?;
        let meter = CostMeter::start();
        let policy = CorpusPolicy::new(&self.project_root, &self.config)?;
        // A policy change invalidates eligibility across the whole old generation,
        // including records outside a caller's requested partial scope.
        let previous = LightStore::open(&self.store.light_path())?.manifest()?;
        let identity = previous.as_ref().and_then(|m| m.policy_census.as_ref());
        let policy_changed = self.config.indexing.policy_v2
            && previous.is_some()
            && identity.is_none_or(|c| {
                c.policy_sha256 != policy.policy_sha256()
                    || c.manifest_sha256 != policy.namespace_roots().manifest_sha256
            });
        let full = policy_changed || requested.iter().any(|s| s == &self.project_root);
        let scopes = if full {
            indexer::configured_roots(&self.project_root, &self.config)?
        } else {
            requested.to_vec()
        };
        let plan = indexer::plan(
            &self.project_root,
            &self.config,
            &scopes,
            "update",
            self.store.active_generation_id()?,
        )?;
        if plan.blocked {
            return Err(Error::Config(plan.reasons.join("; ")));
        }
        let mut live = BTreeSet::new();
        let mut unreadable = BTreeSet::new();
        for scope in &scopes {
            enumerate(&policy, scope, &mut live, &mut unreadable)?;
        }
        let path = self.store.light_path();
        let light = LightStore::open(&path)?;
        let current = light.manifest()?;
        let reuse = current.as_ref().is_some_and(|m| {
            self.ensure_embedding_compatible(m).is_ok()
                && m.embedding_reuse_identity.as_ref() == Some(&self.embedding_reuse_identity())
        });
        let records = light
            .files()?
            .into_iter()
            .map(|f| (f.path.clone(), f))
            .collect::<BTreeMap<_, _>>();
        let stamps = light.stat_fingerprints()?;
        let relative = |p: &Path| {
            p.strip_prefix(policy.record_base(p))
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .map_err(|_| Error::PathOutsideRoot(p.to_path_buf()))
        };
        let live_names = live
            .iter()
            .map(|p| relative(p))
            .collect::<Result<BTreeSet<_>>>()?;
        let scope_names = requested
            .iter()
            .map(|p| relative(p))
            .collect::<Result<Vec<_>>>()?;
        let stale = records
            .keys()
            .filter(|p| {
                (full || scope_names.iter().any(|s| path_matches_scope(p, s)))
                    && !live_names.contains(*p)
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut changed = Vec::new();
        let mut upgraded = Vec::new();
        for absolute in live {
            let name = relative(&absolute)?;
            let metadata = fs::metadata(&absolute).at(&absolute)?;
            let fingerprint = stamp(&metadata);
            let admitted = policy.should_index(&absolute)?;
            let same_admission = records
                .get(&name)
                .is_some_and(|f| admitted != f.chunk_ids.is_empty());
            let same_stat = stamps.get(&name).map_or_else(
                || {
                    records.get(&name).is_some_and(|f| {
                        f.size_bytes == metadata.len()
                            && f.modified_at_unix_ms
                                == metadata.mtime() * 1000 + metadata.mtime_nsec() / 1_000_000
                    })
                },
                |stored| stored == &fingerprint,
            );
            if !reuse || !same_admission || !same_stat {
                changed.push((absolute, name, fingerprint, admitted));
            } else if !stamps.contains_key(&name) {
                // Upgrade older millisecond records without reopening source content.
                upgraded.push((name, fingerprint));
            }
        }
        if !upgraded.is_empty() {
            light.save_stat_fingerprints(&upgraded)?;
        }
        let (mut embedded, mut files_embedded, mut reused) = (0, 0, 0);
        let mut census = current.as_ref().and_then(|m| m.policy_census.clone());
        if policy_changed {
            census = None;
        }
        let bootstrap_census = self.config.indexing.policy_v2 && census.is_none();
        if self.config.indexing.policy_v2 && census.is_none() {
            let roots = indexer::configured_roots(&self.project_root, &self.config)?;
            let mut initial = indexer::census(&self.project_root, &self.config, &roots)?;
            initial
                .explanations
                .retain(|_, d| d.admission != "never" || d.rule == UNREADABLE_RULE);
            census = Some(initial);
        } else if let Some(c) = &mut census {
            for (_, name, _, _) in &changed {
                if let Some(old) = records.get(name) {
                    c.remove(name, old.size_bytes, old.chunk_ids.len() as u64);
                }
            }
            for name in &stale {
                if let Some(old) = records.get(name) {
                    c.remove(name, old.size_bytes, old.chunk_ids.len() as u64);
                }
            }
        }
        // Unreadable boundaries in this pass are recounted from the walk, never accumulated.
        let in_pass = |name: &str| full || scope_names.iter().any(|s| path_matches_scope(name, s));
        let mut boundaries = Vec::new();
        for path in &unreadable {
            if let Some(d) = policy.boundary_decision(path).filter(|d| {
                d.rule == UNREADABLE_RULE
                    && d.side == "working"
                    && crate::query_stores::may_observe_source(side, path, &d.side)
            }) {
                boundaries.push((path, d));
            }
        }
        if let Some(c) = &mut census {
            let old = c
                .explanations
                .iter()
                .filter(|(n, d)| d.rule == UNREADABLE_RULE && in_pass(n))
                .map(|(n, _)| n.clone())
                .collect::<Vec<_>>();
            for name in old {
                c.explanations.remove(&name);
                c.pruned_boundaries = c.pruned_boundaries.saturating_sub(1);
                if let Some(n) = c.pruned_by_rule.get_mut(UNREADABLE_RULE) {
                    *n = n.saturating_sub(1);
                }
            }
            c.pruned_by_rule.retain(|_, n| *n > 0);
            for (path, d) in &boundaries {
                let name = path
                    .strip_prefix(&self.project_root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/");
                c.pruned_boundaries += 1;
                *c.pruned_by_rule.entry(d.rule.clone()).or_default() += 1;
                c.explanations.insert(name, d.clone());
            }
        }
        let mut unreadable_omissions = boundaries
            .iter()
            .map(|(path, _)| {
                relative(path.as_path()).map(|name| SourceOmission {
                    path: name,
                    code: OmissionCode::UnsupportedContent,
                    detail: UNREADABLE_DETAIL.into(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        unreadable_omissions.sort_by(|a, b| a.path.cmp(&b.path));
        let carried = |o: &SourceOmission| {
            let recounted = o.detail == UNREADABLE_DETAIL && in_pass(&o.path);
            !(recounted || stale.iter().any(|s| path_matches_scope(&o.path, s)))
        };
        let mut manifest = current;
        let omissions_changed = manifest
            .as_ref()
            .map_or(!unreadable_omissions.is_empty(), |m| {
                let mut old = m
                    .omissions
                    .iter()
                    .filter(|o| o.detail == UNREADABLE_DETAIL && in_pass(&o.path))
                    .map(|o| o.path.as_str())
                    .collect::<Vec<_>>();
                old.sort_unstable();
                old != unreadable_omissions
                    .iter()
                    .map(|o| o.path.as_str())
                    .collect::<Vec<_>>()
            });
        if !reuse && manifest.is_some() {
            operation.check_cancelled()?;
            manifest = Some(
                self.store.commit_light_scopes(
                    &[""],
                    &[],
                    &[],
                    &BTreeMap::new(),
                    self.embedder.identity(),
                    self.embedder.dimensions(),
                    manifest
                        .as_ref()
                        .map(|m| {
                            m.omissions
                                .iter()
                                .filter(|o| !stale.iter().any(|s| path_matches_scope(&o.path, s)))
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default(),
                    Some(self.embedding_reuse_identity()),
                    census.clone(),
                )?,
            );
        }

        // Keep old content available until every moved source has had a chance to
        // reuse it. Stale paths are removed in the final transaction.
        for batch in changed.chunks(256) {
            let mut files = Vec::new();
            let mut chunks = Vec::new();
            let mut omissions = manifest
                .as_ref()
                .map(|m| {
                    m.omissions
                        .iter()
                        .filter(|o| {
                            !batch
                                .iter()
                                .any(|(_, name, _, _)| path_matches_scope(&o.path, name))
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_else(Vec::new);
            let admitted_paths = batch
                .iter()
                .filter(|(_, _, _, a)| *a)
                .map(|(p, _, _, _)| p.clone())
                .collect::<Vec<_>>();
            if !admitted_paths.is_empty() {
                let prepared = indexer::prepare(&self.project_root, &self.config, &admitted_paths)?;
                files.extend(prepared.files);
                chunks.extend(prepared.chunks);
                omissions.extend(prepared.omissions);
            }
            for (absolute, name, _, admitted) in batch {
                if !*admitted {
                    let m = fs::metadata(absolute).at(absolute)?;
                    files.push(FileRecord {
                        path: name.clone(),
                        size_bytes: m.len(),
                        modified_at_unix_ms: m.mtime() * 1000 + m.mtime_nsec() / 1_000_000,
                        content_hash: String::new(),
                        chunk_ids: Vec::new(),
                        corpus: policy.corpus_kind(absolute),
                    });
                }
            }
            let mut vectors = if reuse {
                light.content_vectors(&chunks)?
            } else {
                BTreeMap::new()
            };
            if let Some(c) = &mut census {
                for f in &files {
                    if let Some(d) = policy.file_decision(&self.project_root.join(&f.path))? {
                        if bootstrap_census {
                            c.remove(&f.path, f.size_bytes, f.chunk_ids.len() as u64);
                        }
                        c.record(&f.path, &d, f.size_bytes, f.chunk_ids.len() as u64);
                    }
                }
            }
            files_embedded += files
                .iter()
                .filter(|f| f.chunk_ids.iter().any(|id| !vectors.contains_key(id)))
                .count() as u64;
            embedded += (chunks.len() - vectors.len()) as u64;
            reused += vectors.len() as u64;
            self.embed_missing(&operation, &chunks, &mut vectors, &omissions)?;
            operation.check_cancelled()?;
            let names = batch
                .iter()
                .map(|(_, n, _, _)| n.as_str())
                .collect::<Vec<_>>();
            manifest = Some(self.store.commit_light_scopes(
                &names,
                &files,
                &chunks,
                &vectors,
                self.embedder.identity(),
                self.embedder.dimensions(),
                omissions,
                Some(self.embedding_reuse_identity()),
                census.clone(),
            )?);
            self.store.record_cost(
                manifest.clone().expect("checkpoint committed"),
                meter.finish(embedded, files_embedded, self.embedder.identity()),
            )?;
            light.save_stat_fingerprints(
                &batch
                    .iter()
                    .map(|(_, n, s, _)| (n.clone(), s.clone()))
                    .collect::<Vec<_>>(),
            )?;
        }
        // Also invalidate unchanged paths on a model change (all live files are in changed).
        operation.begin_publication()?;
        let names = stale.iter().map(|s| s.as_str()).collect::<Vec<_>>();
        if !names.is_empty()
            || manifest.is_none()
            || omissions_changed
            || manifest.as_ref().is_some_and(|m| m.policy_census != census)
        {
            manifest = Some(
                self.store.commit_light_scopes(
                    &names,
                    &[],
                    &[],
                    &BTreeMap::new(),
                    self.embedder.identity(),
                    self.embedder.dimensions(),
                    manifest
                        .as_ref()
                        .map(|m| m.omissions.iter().filter(|o| carried(o)).cloned())
                        .into_iter()
                        .flatten()
                        .chain(unreadable_omissions.iter().cloned())
                        .collect(),
                    Some(self.embedding_reuse_identity()),
                    census.clone(),
                )?,
            );
        }
        light.save_stat_fingerprints(&[])?;
        let manifest = self.store.record_cost(
            manifest.expect("empty store commits a generation"),
            meter.finish(embedded, files_embedded, self.embedder.identity()),
        )?;
        if let Ok(mut evidence) = operation.evidence.lock() {
            evidence.1 = embedded;
            evidence.2 = reused;
        }
        self.sync_words(&manifest)?;
        operation.check_cancelled()?;
        let working = self.store.light_path();
        let words = self
            .private_stores()
            .filter(|_| self.config.indexing.policy_v2);
        let state = self
            .config
            .indexing
            .state_root
            .as_deref()
            .unwrap_or(&self.project_root);
        let campaigns = crate::query_stores::stores_dir(&state.join(".lorengine"));
        publish_relations(
            side,
            &working,
            words
                .as_ref()
                .map(|(private, agent)| (private.as_path(), agent.as_path())),
            &campaigns,
            &self.project_root,
        )?;
        operation.finish(
            crate::types::JobState::Completed,
            Some(manifest.generation_id.clone()),
        );
        Ok(manifest)
    }
}

#[cfg(test)]
mod relation_tests {
    use super::*;
    use crate::{planes::episodes::relation_path, query_stores::SpokenSide};
    use rusqlite::Connection;

    fn source(path: &Path, generation: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        drop(LightStore::open(path).unwrap());
        Connection::open(path)
            .unwrap()
            .execute("INSERT INTO query_revision VALUES(1,?1)", [generation])
            .unwrap();
    }
    fn side(allowed: bool) -> SpokenSide {
        SpokenSide {
            identity: if allowed {
                crate::query_stores::CallerIdentity::Own
            } else {
                crate::query_stores::CallerIdentity::Worker
            },
            allowed,
            reason: "planted test caller".into(),
        }
    }
    fn generations(path: &Path) -> (String, Option<String>) {
        Connection::open(relation_path(path))
            .unwrap()
            .query_row("SELECT generation,working_generation FROM meta", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
    }

    #[test]
    fn relations_bind_published_sources_and_working_companion() {
        let t = tempfile::tempdir().unwrap();
        let working = t.path().join("light.sqlite");
        let agent = t.path().join("agent.sqlite");
        let private = t.path().join("private.sqlite");
        for (path, generation) in [
            (&working, "working-2"),
            (&agent, "agent-3"),
            (&private, "private-4"),
        ] {
            source(path, generation);
        }
        publish_relations(
            &side(true),
            &working,
            Some((&private, &agent)),
            &t.path().join("stores"),
            t.path(),
        )
        .unwrap();
        assert_eq!(generations(&working), ("working-2".into(), None));
        assert_eq!(
            generations(&agent),
            ("agent-3".into(), Some("working-2".into()))
        );
        assert_eq!(
            generations(&private),
            ("private-4".into(), Some("working-2".into()))
        );
    }

    #[test]
    fn denied_caller_checkpoint_keeps_words_relations_current() {
        // A checkpoint unit runs as a denied caller; its words sync rebuilt both stores, so
        // their relations follow, written only beside those stores.
        let t = tempfile::tempdir().unwrap();
        let working = t.path().join("light.sqlite");
        source(&working, "working-1");
        let private_dir = t.path().join(".local/share/ovrin-private");
        let agent = private_dir.join("agent.sqlite");
        let private = private_dir.join("private.sqlite");
        source(&agent, "agent-7");
        source(&private, "private-9");
        publish_relations(
            &side(false),
            &working,
            Some((&private, &agent)),
            &private_dir,
            t.path(),
        )
        .unwrap();
        assert_eq!(generations(&working), ("working-1".into(), None));
        assert_eq!(
            generations(&agent),
            ("agent-7".into(), Some("working-1".into()))
        );
        assert_eq!(
            generations(&private),
            ("private-9".into(), Some("working-1".into()))
        );
        // A store this pass did not build is not created.
        let absent = private_dir.join("absent.sqlite");
        publish_relations(
            &side(false),
            &working,
            Some((&absent, &absent)),
            &private_dir,
            t.path(),
        )
        .unwrap();
        assert!(!relation_path(&absent).exists());
        // A denied caller still never builds a working relation inside the private side.
        let denied_working = private_dir.join("light.sqlite");
        publish_relations(&side(false), &denied_working, None, &private_dir, t.path()).unwrap();
        assert!(!denied_working.exists());
    }

    #[test]
    fn working_publishes_before_agent_and_agent_before_private() {
        let t = tempfile::tempdir().unwrap();
        let working = t.path().join("light.sqlite");
        let agent = t.path().join("agent.sqlite");
        let private = t.path().join("private.sqlite");
        source(&private, "private-1");
        fs::write(&working, "broken working").unwrap();
        source(&agent, "agent-1");
        assert!(publish_relations(
            &side(true),
            &working,
            Some((&private, &agent)),
            t.path(),
            t.path()
        )
        .is_err());
        assert!(!relation_path(&agent).exists());
        fs::remove_file(&working).unwrap();
        source(&working, "working-1");
        fs::write(&agent, "broken agent").unwrap();
        assert!(publish_relations(
            &side(true),
            &working,
            Some((&private, &agent)),
            t.path(),
            t.path()
        )
        .is_err());
        assert!(relation_path(&working).is_file());
        assert!(!relation_path(&private).exists());
    }
}

#[cfg(test)]
mod publish_tests {
    use crate::light_store::LightStore;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn a_reader_during_a_publish_always_sees_a_queryable_generation() {
        let t = tempfile::tempdir().unwrap();
        let source = t.path().join("source");
        std::fs::create_dir(&source).unwrap();
        for i in 0..40 {
            std::fs::write(
                source.join(format!("n{i}.md")),
                format!("nebula orchard {i}"),
            )
            .unwrap();
        }
        let mut config = crate::config::Config::default();
        config.embedding.backend = crate::config::EmbeddingBackendKind::Hashing;
        config.indexing.store = "light".into();
        let engine = crate::engine::Engine::open(&source, config).unwrap();
        engine.sync().unwrap();
        let store = source.join(".lorengine/index/light.sqlite");
        let first = LightStore::open_read_only(&store, Instant::now() + Duration::from_secs(2))
            .unwrap()
            .query_manifest()
            .unwrap()
            .unwrap();
        // More changed files than one batch, so the pass publishes several generations.
        for i in 0..700 {
            std::fs::write(
                source.join(format!("m{i}.md")),
                format!("comet harbour {i}"),
            )
            .unwrap();
        }
        let done = Arc::new(AtomicBool::new(false));
        let reader = {
            let (done, store) = (done.clone(), store.clone());
            std::thread::spawn(move || {
                let (mut reads, mut blank, mut seen) = (0, 0, std::collections::BTreeSet::new());
                while !done.load(Ordering::Acquire) {
                    let answer =
                        LightStore::open_read_only(&store, Instant::now() + Duration::from_secs(2))
                            .and_then(|s| s.query_manifest());
                    reads += 1;
                    match answer {
                        Ok(Some(m)) => {
                            seen.insert(m.generation_id);
                        }
                        _ => blank += 1,
                    }
                }
                (reads, blank, seen)
            })
        };
        let last = engine.update(&[]).unwrap().unwrap();
        done.store(true, Ordering::Release);
        let (reads, blank, seen) = reader.join().unwrap();
        assert!(reads > 0);
        assert_eq!(
            blank, 0,
            "{blank} of {reads} reads found no queryable generation"
        );
        assert!(!seen.is_empty());
        let after = LightStore::open_read_only(&store, Instant::now() + Duration::from_secs(2))
            .unwrap()
            .query_manifest()
            .unwrap()
            .unwrap();
        assert_ne!(after.generation_id, first.generation_id);
        assert_eq!(after.generation_id, last.generation_id);
        assert_eq!(after.chunk_count, last.chunk_count);
    }
}
