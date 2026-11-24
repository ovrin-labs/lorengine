//! Corpus admission and path-safety policy.

use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

use globset::{Glob, GlobSet, GlobSetBuilder};

use crate::config::Config;
use crate::error::{Error, IoContext, Result};
use crate::types::{ChunkType, CorpusKind, Language};

/// Census rule for a directory that cannot be listed.
pub const UNREADABLE_RULE: &str = "unreadable";

const SKIP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".lorengine",
    ".venv",
    "venv",
    "__pycache__",
    "node_modules",
    "target",
    "zig-cache",
    ".zig-cache",
    "zig-out",
    "dist",
    "build",
    "_build",
    ".gradle",
    ".cxx",
    ".svelte-kit",
    ".next",
    "coverage",
    "deps",
    "vendor",
    "models",
    "cache",
    ".cache",
];

const SKIP_EXTENSIONS: &[&str] = &[
    ".gguf",
    ".safetensors",
    ".bin",
    ".pt",
    ".pth",
    ".onnx",
    ".png",
    ".jpg",
    ".jpeg",
    ".gif",
    ".svg",
    ".ico",
    ".webp",
    ".mp3",
    ".mp4",
    ".wav",
    ".flac",
    ".ogg",
    ".zip",
    ".tar",
    ".gz",
    ".bz2",
    ".xz",
    ".lock",
    ".pyc",
];

const CODE_EXTENSIONS: &[&str] = &[
    ".zig", ".rs", ".py", ".ts", ".tsx", ".js", ".jsx", ".svelte", ".css", ".sh", ".ex", ".exs",
    ".eex", ".heex", ".leex", ".kt", ".c", ".h", ".cpp", ".hpp",
];

const DOC_EXTENSIONS: &[&str] = &[".md", ".txt", ".yaml", ".yml", ".toml", ".json", ".jsonl"];

/// Precompiled corpus policy for one project.
#[derive(Debug)]
pub struct CorpusPolicy {
    policy_v2: bool,
    compiled_policy: crate::policy_v2::CompiledPolicy,
    namespace_root: PathBuf,
    /// Policy v2 only: resolved folders of installed skill links outside the namespace (read-only).
    external_roots: Vec<PathBuf>,
    /// Policy v2 only: project roots read at run time from the namespace manifest.
    roots: crate::policy_v2::NamespaceRoots,
    project_root: PathBuf,
    chat_roots: Vec<PathBuf>,
    skip_dirs: HashSet<String>,
    skip_extensions: HashSet<String>,
    index_extensions: HashSet<String>,
    ignore_globs: GlobSet,
    pollution_globs: GlobSet,
    max_file_size: u64,
    follow_symlinks: bool,
}

impl CorpusPolicy {
    /// Build a policy from validated configuration.
    pub fn new(project_root: &Path, config: &Config) -> Result<Self> {
        let root = canonical_or_absolute(project_root)?;
        let chat_roots = config
            .corpus
            .chat_paths
            .iter()
            .map(|path| {
                let resolved = canonical_or_absolute(&root.join(path))?;
                if !resolved.starts_with(&root) {
                    return Err(Error::PathOutsideRoot(resolved));
                }
                Ok(resolved)
            })
            .collect::<Result<Vec<_>>>()?;

        let mut skip_dirs = SKIP_DIRS
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<HashSet<_>>();
        for pattern in &config.indexing.ignore {
            if is_plain_segment(pattern) {
                skip_dirs.insert(pattern.trim_matches('/').to_owned());
            }
        }

        let mut skip_extensions = SKIP_EXTENSIONS
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<HashSet<_>>();
        skip_extensions.extend(config.indexing.skip_extensions.iter().cloned());

        let mut index_extensions = CODE_EXTENSIONS
            .iter()
            .chain(DOC_EXTENSIONS.iter())
            .map(|value| (*value).to_owned())
            .collect::<HashSet<_>>();
        index_extensions.extend(config.indexing.extensions.iter().cloned());

        let manifest =
            crate::policy_v2::manifest_path(config.indexing.namespace_manifest.as_deref());
        let namespace_root = canonical_or_absolute(
            config
                .indexing
                .policy_v2_namespace_root
                .as_deref()
                .unwrap_or_else(|| {
                    if config.indexing.policy_v2 {
                        manifest.parent().unwrap_or(Path::new("."))
                    } else {
                        &root
                    }
                }),
        )?;
        if config.indexing.policy_v2 && !root.starts_with(&namespace_root) {
            return Err(Error::Config(
                "governed project must be beneath its namespace root".into(),
            ));
        }
        let compiled_policy = match &config.indexing.policy_file {
            Some(path) => crate::policy_v2::CompiledPolicy::load(path)?,
            None => {
                crate::policy_v2::CompiledPolicy::parse(include_str!("../policy/policy-v3.toml"))?
            }
        };
        let (external_roots, roots) = if config.indexing.policy_v2 {
            (Vec::new(), crate::policy_v2::load_roots(&manifest)?)
        } else {
            (Vec::new(), crate::policy_v2::NamespaceRoots::default())
        };
        Ok(Self {
            project_root: root,
            compiled_policy,
            namespace_root,
            external_roots,
            roots,
            policy_v2: config.indexing.policy_v2,
            chat_roots,
            skip_dirs,
            skip_extensions,
            index_extensions,
            ignore_globs: compile_globs(&config.indexing.ignore)?,
            pollution_globs: compile_globs(&config.indexing.pollution_paths)?,
            max_file_size: config.indexing.max_file_size,
            follow_symlinks: config.indexing.follow_symlinks,
        })
    }

    /// The same selected policy rendered without opening sources.
    pub fn policy_page(&self) -> String {
        self.compiled_policy.page()
    }

    pub fn job_limits(&self, config: &Config) -> (u64, u64) {
        (
            config
                .indexing
                .max_files_per_job
                .min(self.compiled_policy.policy.engine.max_kernel_files),
            config
                .indexing
                .max_bytes_per_job
                .min(self.compiled_policy.policy.engine.max_kernel_bytes),
        )
    }

    /// Identity of the runtime policy used by this walk.
    pub fn policy_sha256(&self) -> &str {
        &self.compiled_policy.sha256
    }

    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    #[must_use]
    pub const fn follow_symlinks(&self) -> bool {
        self.follow_symlinks
    }

    /// Project roots read from the namespace manifest when this policy was built (policy v2 only).
    #[must_use]
    pub fn namespace_roots(&self) -> &crate::policy_v2::NamespaceRoots {
        &self.roots
    }

    /// External roots discovered at plan time from installed skill links (policy v2 only).
    #[must_use]
    pub fn external_roots(&self) -> &[PathBuf] {
        &self.external_roots
    }

    fn is_external(&self, absolute: &Path) -> bool {
        !absolute.starts_with(&self.project_root)
            && self
                .external_roots
                .iter()
                .any(|root| absolute.starts_with(root))
    }

    /// Base a recorded path is relative to: the project root, or none for an external root, so an
    /// external file is recorded once at its real absolute path.
    #[must_use]
    pub fn record_base(&self, absolute: &Path) -> &Path {
        if self.is_external(absolute) {
            Path::new("")
        } else {
            &self.project_root
        }
    }

    // Project-relative path for ignore globs; an external file uses its governed path.
    fn local_relative(&self, absolute: &Path) -> String {
        match absolute.strip_prefix(&self.project_root) {
            Ok(relative) => normalize_relative(relative),
            Err(_) => self.governed_path(absolute).unwrap_or_default(),
        }
    }

    /// A normalized candidate without any filesystem access. Observation guards run
    /// against this path before confinement, metadata, enumeration or counting.
    pub fn observation_candidate(&self, path: &Path) -> PathBuf {
        normalize_lexically(&if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.project_root.join(path)
        })
    }

    /// Use the shared native caller guard with the policy's side, never a request side.
    pub fn may_observe(&self, absolute: &Path, side: &crate::query_stores::SpokenSide) -> bool {
        if !absolute.starts_with(&self.project_root) && !self.is_external(absolute) {
            return false;
        }
        if let Some(decision) = self.directory_decision(absolute) {
            crate::query_stores::may_observe_source(side, absolute, &decision.side)
        } else if !self.policy_v2 {
            // The legacy project corpus has only a working side; the core still denies private aliases.
            crate::query_stores::may_observe_source(side, absolute, "working")
        } else {
            false
        }
    }

    pub fn observed_scope(
        &self,
        path: &Path,
        side: &crate::query_stores::SpokenSide,
    ) -> Result<Option<PathBuf>> {
        let candidate = self.observation_candidate(path);
        if !self.may_observe(&candidate, side) {
            return Ok(None);
        }
        self.confine(&candidate).map(Some)
    }

    /// Resolve a path and prove that it remains beneath the project root or an external root.
    pub fn confine(&self, path: &Path) -> Result<PathBuf> {
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.project_root.join(path)
        };
        if self.policy_v2 {
            let mut current = candidate.as_path();
            while current.starts_with(&self.project_root) && current != self.project_root {
                if fs::symlink_metadata(current).is_ok_and(|m| m.file_type().is_symlink()) {
                    return Err(Error::InvalidPath(candidate));
                }
                let Some(parent) = current.parent() else {
                    break;
                };
                current = parent;
            }
        }
        let resolved = canonical_or_absolute(&candidate)?;
        if !resolved.starts_with(&self.project_root) && !self.is_external(&resolved) {
            return Err(Error::PathOutsideRoot(resolved));
        }
        Ok(resolved)
    }

    /// Decide whether traversal should enter a directory.
    #[must_use]
    pub fn should_descend(&self, absolute: &Path) -> bool {
        if !absolute.starts_with(&self.project_root) && !self.is_external(absolute) {
            return false;
        }
        if self.policy_v2 {
            let relative = self.local_relative(absolute);
            if self.ignore_globs.is_match(&relative) || self.pollution_globs.is_match(&relative) {
                return false;
            }
            let Some(decision) = self.directory_decision(absolute) else {
                return false;
            };
            return !decision.prune;
        }
        let relative = match absolute.strip_prefix(&self.project_root) {
            Ok(value) => value,
            Err(_) => return false,
        };
        if relative.as_os_str().is_empty() {
            return true;
        }
        if relative.components().any(|component| match component {
            Component::Normal(value) => {
                let value = value.to_string_lossy();
                value.starts_with('.') && value != ".well-known"
            }
            _ => false,
        }) {
            return false;
        }
        if relative.components().any(|component| match component {
            Component::Normal(value) => self
                .skip_dirs
                .contains(&value.to_string_lossy().to_string()),
            _ => false,
        }) {
            return false;
        }
        let normalized = normalize_relative(relative);
        !self.ignore_globs.is_match(&normalized) && !self.pollution_globs.is_match(&normalized)
    }

    /// Decide whether a file is admissible and within configured bounds.
    pub fn should_index(&self, absolute: &Path) -> Result<bool> {
        let relative = match absolute.strip_prefix(&self.project_root) {
            Ok(relative) => relative,
            Err(_) if self.is_external(absolute) => Path::new(""),
            Err(_) => return Err(Error::PathOutsideRoot(absolute.to_path_buf())),
        };
        if relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Ok(false);
        }
        if self.policy_v2 {
            let Some(decision) = self.file_decision(absolute)? else {
                return Ok(false);
            };
            let metadata = fs::symlink_metadata(absolute).at(absolute)?;
            let normalized = self.local_relative(absolute);
            let admitted = metadata.is_file()
                && metadata.len() <= self.max_file_size
                && decision.admission == "embed"
                && decision.adapter.is_none()
                && decision.side == "working"
                && !self.ignore_globs.is_match(&normalized)
                && !self.pollution_globs.is_match(&normalized);
            // A file with no extension enters only as a described script (source-only places).
            if admitted && absolute.extension().is_none() && self.script_rule(&decision.rule) {
                return Ok(described_script(absolute));
            }
            return Ok(admitted);
        }
        if !self.should_descend(absolute.parent().unwrap_or(&self.project_root)) {
            return Ok(false);
        }

        let file_name = absolute
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        if self.skip_dirs.contains(file_name) {
            return Ok(false);
        }
        if file_name.starts_with('.') && file_name != ".lorengine.toml" {
            return Ok(false);
        }

        let normalized = normalize_relative(relative);
        if self.ignore_globs.is_match(&normalized) || self.pollution_globs.is_match(&normalized) {
            return Ok(false);
        }

        let extension = normalized_extension(absolute);
        if extension.is_empty()
            || self.skip_extensions.contains(&extension)
            || !self.index_extensions.contains(&extension)
        {
            return Ok(false);
        }

        let metadata = fs::symlink_metadata(absolute).at(absolute)?;
        if metadata.file_type().is_symlink() && !self.follow_symlinks {
            return Ok(false);
        }
        if !metadata.is_file() {
            return Ok(false);
        }
        if metadata.len() > self.max_file_size {
            return Ok(false);
        }
        Ok(true)
    }

    fn script_rule(&self, rule: &str) -> bool {
        self.compiled_policy
            .policy
            .rule
            .iter()
            .any(|r| r.scripts && r.id == rule)
    }

    /// Policy v2 decision for a directory, as traversal uses it; None when v2 is off or ungoverned.
    pub fn directory_decision(&self, absolute: &Path) -> Option<crate::policy_v2::Decision> {
        if !self.policy_v2 {
            return None;
        }
        let path = self.governed_path(absolute)?;
        Some(crate::policy_v2::classify_with(
            &crate::policy_v2::Metadata {
                path,
                kind: "directory".into(),
                bytes: 0,
                visibility: None,
                material_class: None,
            },
            &self.roots,
            &self.compiled_policy,
        ))
    }

    /// Decision for a directory the walk did not enter: its policy rule when the policy prunes it,
    /// otherwise `unreadable` when it cannot be listed. An unreadable path never aborts a walk.
    pub fn boundary_decision(&self, absolute: &Path) -> Option<crate::policy_v2::Decision> {
        let mut decision = self.directory_decision(absolute)?;
        if decision.prune || fs::read_dir(absolute).is_ok() {
            return Some(decision);
        }
        decision.admission = "never".into();
        decision.rule = UNREADABLE_RULE.into();
        decision.reason =
            "Unreadable entries are skipped and counted; every other source is still read.".into();
        decision.prune = true;
        decision.tier = "safety".into();
        decision.adapter = None;
        Some(decision)
    }

    /// Policy v2 decision for a visited entry, as admission uses it; None when v2 is off or ungoverned.
    pub fn file_decision(&self, absolute: &Path) -> Result<Option<crate::policy_v2::Decision>> {
        if !self.policy_v2 {
            return Ok(None);
        }
        let Some(path) = self.governed_path(absolute) else {
            return Ok(None);
        };
        let metadata = fs::symlink_metadata(absolute).at(absolute)?;
        let kind = if metadata.is_file() {
            "file"
        } else if metadata.is_dir() {
            "directory"
        } else {
            "non-regular"
        };
        Ok(Some(crate::policy_v2::classify_with(
            &crate::policy_v2::Metadata {
                path,
                kind: kind.into(),
                bytes: metadata.len(),
                visibility: None,
                material_class: None,
            },
            &self.roots,
            &self.compiled_policy,
        )))
    }

    // Governed paths use the institutional namespace. Synthetic fixture roots
    // model that namespace; arbitrary standalone roots fail closed under v2.
    fn governed_path(&self, absolute: &Path) -> Option<String> {
        if self.is_external(absolute) {
            let namespace = "external-skills";
            return Some(format!("{namespace}/{}", normalize_relative(absolute)));
        }
        let relative = absolute.strip_prefix(&self.namespace_root).ok()?;
        if relative.as_os_str().is_empty() {
            return Some("namespace-root".into());
        }
        Some(normalize_relative(relative))
    }

    /// Classify a path into the project or conversation corpus.
    #[must_use]
    pub fn corpus_kind(&self, absolute: &Path) -> CorpusKind {
        if self
            .chat_roots
            .iter()
            .any(|root| absolute.starts_with(root))
        {
            return CorpusKind::Conversation;
        }
        let lower = absolute.to_string_lossy().to_ascii_lowercase();
        if [
            "/conversations/",
            "/conversation/",
            "/chat_exports/",
            "/chat-exports/",
            "/sessions/",
            "/transcripts/",
            "/voice_notes/",
            "/voice-notes/",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        {
            return CorpusKind::Conversation;
        }
        CorpusKind::Project
    }
}

/// Infer content type and language from the path and corpus.
#[must_use]
pub fn classify(path: &Path, corpus: CorpusKind) -> (ChunkType, Option<Language>) {
    if corpus == CorpusKind::Conversation {
        let lower = path.to_string_lossy().to_ascii_lowercase();
        if lower.contains("voice") || lower.contains("transcript") {
            return (ChunkType::Voice, None);
        }
        return (ChunkType::Conversation, None);
    }

    let extension = normalized_extension(path);
    let language = match extension.as_str() {
        ".zig" => Some(Language::Zig),
        ".rs" => Some(Language::Rust),
        ".py" => Some(Language::Python),
        ".ts" | ".tsx" => Some(Language::TypeScript),
        ".js" | ".jsx" => Some(Language::JavaScript),
        ".svelte" => Some(Language::Svelte),
        ".css" => Some(Language::Css),
        ".sh" => Some(Language::Shell),
        ".ex" | ".exs" | ".eex" | ".heex" | ".leex" => Some(Language::Elixir),
        ".kt" => Some(Language::Kotlin),
        ".c" | ".h" => Some(Language::C),
        ".cpp" | ".hpp" => Some(Language::Cpp),
        ".md" => Some(Language::Markdown),
        ".yaml" | ".yml" => Some(Language::Yaml),
        ".toml" => Some(Language::Toml),
        ".json" => Some(Language::Json),
        _ => None,
    };
    let chunk_type = if CODE_EXTENSIONS.contains(&extension.as_str()) {
        ChunkType::Code
    } else {
        ChunkType::Document
    };
    (chunk_type, language)
}

/// Bytes read from the top of a file with no extension to decide whether it is a described script.
const SCRIPT_HEAD_BYTES: u64 = 4096;

fn described_script(absolute: &Path) -> bool {
    use std::io::Read;
    let mut head = Vec::new();
    if fs::File::open(absolute)
        .and_then(|f| f.take(SCRIPT_HEAD_BYTES).read_to_end(&mut head))
        .is_err()
        || head.contains(&0)
    {
        return false;
    }
    crate::chunking::code_terms::is_described_script(&String::from_utf8_lossy(&head))
}

fn compile_globs(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        if is_plain_segment(pattern) {
            continue;
        }
        let normalized = pattern.trim_start_matches("./");
        builder.add(Glob::new(normalized).map_err(|error| {
            Error::Config(format!("invalid path pattern `{pattern}`: {error}"))
        })?);
    }
    builder
        .build()
        .map_err(|error| Error::Config(format!("invalid path policy: {error}")))
}

fn is_plain_segment(pattern: &str) -> bool {
    let trimmed = pattern.trim_matches('/');
    !trimmed.is_empty()
        && !trimmed.contains('/')
        && !trimmed.contains('*')
        && !trimmed.contains('?')
        && !trimmed.contains('[')
}

fn normalize_relative(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn normalized_extension(path: &Path) -> String {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{}", value.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn canonical_or_absolute(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return fs::canonicalize(path).at(path);
    }
    if path.is_absolute() {
        return Ok(normalize_lexically(path));
    }
    let cwd = std::env::current_dir().at(".")?;
    Ok(normalize_lexically(&cwd.join(path)))
}

fn normalize_lexically(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}
