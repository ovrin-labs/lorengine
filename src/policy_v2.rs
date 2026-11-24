//! Role-based admission shared by enumeration, census and indexing. No model is used here.
use crate::error::IoContext;
use globset::{GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub action: String,
    pub side: String,
    pub place: String,
    pub reason: String,
    #[serde(default)]
    pub prune: bool,
    #[serde(default)]
    pub override_parent: bool,
    /// A copy boundary inside a broader admitted place: like a global refusal, no namespace
    /// class admits below it, so a revision or pack copy never enters as a current record.
    #[serde(default)]
    pub boundary: bool,
    /// An explicit place inside a hidden tree (home scope): the hidden-tree refusal yields to it
    /// and to the folders that lead to it, and to nothing else.
    #[serde(default)]
    pub hidden: bool,
    /// The place admits source only: code by its extension, and a file with no extension when it
    /// opens with an interpreter line and says what it is (checked when the file is read).
    #[serde(default)]
    pub scripts: bool,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EnginePolicy {
    pub default: String,
    pub max_embed_bytes: u64,
    #[serde(default)]
    pub embed_extensions: Vec<String>,
    #[serde(default)]
    pub embed_names: Vec<String>,
    #[serde(default = "unlimited")]
    pub max_kernel_files: u64,
    #[serde(default = "unlimited")]
    pub max_kernel_bytes: u64,
}
fn unlimited() -> u64 {
    u64::MAX
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrivateSource {
    pub kind: String,
    pub place: String,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub schema: String,
    pub engine: EnginePolicy,
    #[serde(rename(serialize = "rules", deserialize = "rule"))]
    pub rule: Vec<Rule>,
    #[serde(default)]
    pub private_source: Vec<PrivateSource>,
}
#[derive(Debug, Clone)]
pub struct CompiledPolicy {
    pub policy: Policy,
    groups: Vec<RuleGroup>,
    patterns: Vec<String>,
    private_globs: Vec<GlobMatcher>,
    private_containers: Vec<(String, String)>,
    pub sha256: String,
}
#[derive(Debug, Clone)]
struct RuleGroup {
    scope: String,
    set: GlobSet,
    indices: Vec<usize>,
}
#[cfg(test)]
thread_local! { static GLOB_COMPILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
fn glob(pattern: &str) -> crate::Result<GlobMatcher> {
    #[cfg(test)]
    GLOB_COMPILES.with(|n| n.set(n.get() + 1));
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| crate::Error::Config(format!("invalid policy glob {pattern}: {e}")))
}
impl CompiledPolicy {
    pub fn parse(bytes: &str) -> crate::Result<Self> {
        let policy: Policy = toml::from_str(bytes)?;
        if policy.schema != "lorengine.policy/v3"
            || policy.engine.default != "never"
            || policy.engine.max_embed_bytes == 0
        {
            return Err(crate::Error::Config(
                "policy requires v3 schema, default never and a nonzero size cap".into(),
            ));
        }
        let mut ids = BTreeSet::new();
        let mut grouped = BTreeMap::<String, (GlobSetBuilder, Vec<usize>)>::new();
        let mut patterns = Vec::new();
        for r in &policy.rule {
            if !ids.insert(&r.id)
                || r.id.is_empty()
                || r.reason.trim().is_empty()
                || !matches!(r.action.as_str(), "embed" | "list_only" | "never")
                || !matches!(r.side.as_str(), "working" | "private")
                || (r.boundary && (r.action == "embed" || !r.prune))
                || (r.hidden && !r.place.starts_with("home:"))
                || (r.scripts && r.action != "embed")
            {
                return Err(crate::Error::Config(format!(
                    "invalid or duplicate policy rule {}",
                    r.id
                )));
            }
            let (scope, pattern) = place(&r.place)?;
            if !matches!(scope, "any" | "home")
                && !scope.starts_with("root:")
                && !scope.starts_with("project:")
            {
                return Err(crate::Error::Config(format!(
                    "invalid policy place {}",
                    r.place
                )));
            }
            let parsed = glob(pattern)?;
            let group = grouped
                .entry(scope.into())
                .or_insert_with(|| (GlobSetBuilder::new(), Vec::new()));
            group.0.add(parsed.glob().clone());
            group.1.push(patterns.len());
            patterns.push(pattern.into());
        }
        let mut private_globs = Vec::new();
        let mut private_containers = Vec::new();
        for s in &policy.private_source {
            if !matches!(
                s.kind.as_str(),
                "claude"
                    | "codex"
                    | "opencode"
                    | "chatgpt"
                    | "voxtype"
                    | "corrected_voice"
                    | "voice_ledger"
            ) {
                return Err(crate::Error::Config("unknown private source kind".into()));
            }
            let (scope, pattern) = place(&s.place)?;
            private_globs.push(glob(pattern)?);
            let mut fixed = pattern
                .split('/')
                .take_while(|part| !part.contains(['*', '?', '[', '{']))
                .collect::<Vec<_>>();
            if fixed
                .last()
                .is_some_and(|last| Path::new(last).extension().is_some())
            {
                fixed.pop();
            }
            let prefix = fixed.join("/");
            if !prefix.is_empty() {
                private_containers.push((scope.into(), prefix));
            }
        }
        Ok(Self {
            policy,
            groups: grouped
                .into_iter()
                .map(|(scope, (builder, indices))| {
                    let set = builder
                        .build()
                        .map_err(|e| crate::Error::Config(format!("invalid policy group: {e}")))?;
                    Ok(RuleGroup {
                        scope,
                        set,
                        indices,
                    })
                })
                .collect::<crate::Result<Vec<_>>>()?,
            patterns,
            private_globs,
            private_containers,
            sha256: hash(bytes.as_bytes()),
        })
    }
    fn matches(&self, path: &str, roots: &NamespaceRoots, directory: bool) -> Vec<usize> {
        let mut found = Vec::new();
        for group in &self.groups {
            for relative in scoped(&group.scope, path, roots) {
                for id in group.set.matches(relative) {
                    found.push(group.indices[id]);
                }
                if directory {
                    for id in group.set.matches(format!("{relative}/")) {
                        found.push(group.indices[id]);
                    }
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        found
    }
    pub fn load(path: &Path) -> crate::Result<Self> {
        Self::parse(&std::fs::read_to_string(path).at(path)?)
    }
}
fn place(value: &str) -> crate::Result<(&str, &str)> {
    let colon = value
        .find(':')
        .ok_or_else(|| crate::Error::Config(format!("invalid place {value}")))?;
    let split = if matches!(&value[..colon], "root" | "project") {
        value
            .find('/')
            .ok_or_else(|| crate::Error::Config(format!("missing path glob in {value}")))?
    } else {
        colon
    };
    let scope = &value[..split];
    let pattern = &value[split + 1..];
    if pattern.is_empty() || pattern.starts_with('/') || pattern.split('/').any(|s| s == "..") {
        return Err(crate::Error::Config(format!("unsafe place {value}")));
    }
    Ok((scope, pattern))
}
const POLICY_BYTES: &str = include_str!("../policy/policy-v3.toml");
static POLICY: OnceLock<CompiledPolicy> = OnceLock::new();
fn compiled() -> &'static CompiledPolicy {
    POLICY
        .get_or_init(|| CompiledPolicy::parse(POLICY_BYTES).expect("validated embedded policy v3"))
}
pub fn policy() -> &'static Policy {
    &compiled().policy
}
pub fn policy_sha256() -> &'static str {
    &compiled().sha256
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct NamespaceRoots {
    pub manifest: PathBuf,
    pub roots: BTreeSet<String>,
    pub projects: BTreeMap<String, String>,
    pub roles: BTreeMap<String, String>,
    pub manifest_sha256: String,
    pub manifest_index_sha256: String,
    pub index: Option<serde_json::Value>,
    #[serde(skip)]
    declarations: Vec<ManifestRule>,
    #[serde(skip)]
    manifest_groups: BTreeMap<Option<String>, ManifestGroup>,
}
#[derive(Debug, Clone)]
struct ManifestGroup {
    set: GlobSet,
    indices: Vec<usize>,
}
#[derive(Debug, Clone)]
struct ManifestRule {
    role: Option<String>,
    value: serde_json::Value,
    paths: Vec<(String, GlobMatcher)>,
    except: Vec<GlobMatcher>,
}
impl ManifestRule {
    fn new(role: Option<String>, value: &serde_json::Value) -> crate::Result<Self> {
        let paths = value["paths"]
            .as_array()
            .ok_or_else(|| crate::Error::Config("manifest class requires paths".into()))?
            .iter()
            .map(|p| {
                let s = p
                    .as_str()
                    .ok_or_else(|| crate::Error::Config("manifest path must be text".into()))?;
                Ok((s.into(), glob(s)?))
            })
            .collect::<crate::Result<Vec<_>>>()?;
        let except = value["except_paths"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                glob(p.as_str().ok_or_else(|| {
                    crate::Error::Config("manifest exception must be text".into())
                })?)
            })
            .collect::<crate::Result<Vec<_>>>()?;
        Ok(Self {
            role,
            value: value.clone(),
            paths,
            except,
        })
    }
}
pub const DEFAULT_MANIFEST: &str = "ovrin.build.json";
pub fn manifest_path(explicit: Option<&Path>) -> PathBuf {
    explicit
        .map(Path::to_path_buf)
        .or_else(|| std::env::var_os("LORENGINE_NAMESPACE_MANIFEST").map(PathBuf::from))
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(DEFAULT_MANIFEST))
                .unwrap_or_else(|| PathBuf::from(DEFAULT_MANIFEST))
        })
}
fn safe_relative(s: &str) -> bool {
    !s.is_empty()
        && !s.contains("//")
        && Path::new(s)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}
fn role_from_dir(dir: &str) -> String {
    let bytes = dir.as_bytes();
    let n = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    let end = n + usize::from(bytes.get(n).is_some_and(u8::is_ascii_uppercase));
    if n > 0 && bytes.get(end) == Some(&b'_') {
        dir[end + 1..].into()
    } else {
        dir.into()
    }
}
pub fn load_roots(path: &Path) -> crate::Result<NamespaceRoots> {
    let fail = || {
        crate::Error::Config(format!(
            "namespace manifest {} is missing, unreadable or invalid; nothing is indexed",
            path.display()
        ))
    };
    let bytes = std::fs::read(path).map_err(|_| fail())?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| fail())?;
    let mut result = NamespaceRoots {
        manifest: path.to_path_buf(),
        manifest_sha256: hash(&bytes),
        ..Default::default()
    };
    for r in value["roots"].as_array().ok_or_else(fail)? {
        let dir = r.as_str().or_else(|| r["dir"].as_str()).ok_or_else(fail)?;
        let role = r
            .get("role")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| role_from_dir(dir));
        if !safe_relative(dir)
            || dir.contains('/')
            || role.is_empty()
            || result.roles.insert(role, dir.into()).is_some()
        {
            return Err(fail());
        }
        result.roots.insert(dir.into());
    }
    if result.roots.is_empty() {
        return Err(fail());
    }
    for (key, p) in value["projects"].as_object().ok_or_else(fail)? {
        let root = p["root"].as_str().ok_or_else(fail)?;
        if !safe_relative(root) {
            return Err(fail());
        }
        result.projects.insert(key.clone(), root.into());
    }
    if let Some(index) = value.get("index") {
        if index["path_base"] != "role_root" || !index["roles"].is_object() {
            return Err(fail());
        }
        // Validate the declaration once, fail closed on unsupported actions/globs.
        for r in index["roles"]
            .as_object()
            .ok_or_else(fail)?
            .values()
            .flat_map(|v| v.as_array().into_iter().flatten())
            .chain(index["exclusions"].as_array().into_iter().flatten())
            .chain(index.get("manifest"))
        {
            if !matches!(r["action"].as_str(), Some("embed" | "list_only" | "never"))
                || r["class"].as_str().is_none()
            {
                return Err(fail());
            }
            for pattern in r["paths"].as_array().ok_or_else(fail)? {
                glob(pattern.as_str().ok_or_else(fail)?)?;
            }
        }
        for (role, rs) in index["roles"].as_object().ok_or_else(fail)? {
            for r in rs.as_array().ok_or_else(fail)? {
                result
                    .declarations
                    .push(ManifestRule::new(Some(role.clone()), r)?);
            }
        }
        for r in index["exclusions"].as_array().into_iter().flatten() {
            result.declarations.push(ManifestRule::new(None, r)?);
        }
        if let Some(r) = index.get("manifest") {
            result
                .declarations
                .push(ManifestRule::new(Some(String::new()), r)?);
        }
        let mut grouped = BTreeMap::<Option<String>, (GlobSetBuilder, Vec<usize>)>::new();
        for (id, declaration) in result.declarations.iter().enumerate() {
            let group = grouped
                .entry(declaration.role.clone())
                .or_insert_with(|| (GlobSetBuilder::new(), Vec::new()));
            for (_, pattern) in &declaration.paths {
                group.0.add(pattern.glob().clone());
                group.1.push(id);
            }
        }
        for (role, (builder, indices)) in grouped {
            let set = builder.build().map_err(|_| fail())?;
            result
                .manifest_groups
                .insert(role, ManifestGroup { set, indices });
        }
        result.manifest_index_sha256 = hash(&serde_json::to_vec(index)?);
        result.index = Some(index.clone());
    }
    Ok(result)
}
static ROOTS: OnceLock<NamespaceRoots> = OnceLock::new();
pub fn default_roots() -> &'static NamespaceRoots {
    ROOTS.get_or_init(|| load_roots(&manifest_path(None)).unwrap_or_default())
}
#[derive(Debug, Deserialize, Serialize)]
pub struct Metadata {
    pub path: String,
    #[serde(default = "file_kind")]
    pub kind: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub material_class: Option<String>,
}
fn file_kind() -> String {
    "file".into()
}
fn admission<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let s = String::deserialize(d)?;
    Ok(match s.as_str() {
        "index" => "embed".into(),
        "exclude" => "never".into(),
        "list-only" => "list_only".into(),
        _ => s,
    })
}
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Decision {
    pub namespace: String,
    pub material: String,
    #[serde(deserialize_with = "admission")]
    pub admission: String,
    pub side: String,
    pub rule: String,
    pub reason: String,
    pub prune: bool,
    #[serde(default)]
    pub tier: String,
    #[serde(default)]
    pub shadowed_rules: Vec<String>,
    #[serde(default)]
    pub overridden_rules: Vec<String>,
    #[serde(default)]
    pub adapter: Option<String>,
}
impl Decision {
    /// Record classes can be traversed for explicit name lookup, never for indexing.
    /// Heavy trees expose their boundary pointer only.
    pub fn lists_record_names(&self) -> bool {
        self.admission == "list_only"
            && ((self.rule.starts_with("list-") && self.rule != "list-upstream")
                || matches!(
                    self.rule.as_str(),
                    "manifest:campaign_reports_reviews_work_scratch"
                        | "manifest:research_reports"
                        | "manifest:reports"
                ))
    }
}
fn decision(namespace: &str, action: &str, id: &str, reason: &str) -> Decision {
    Decision {
        namespace: namespace.into(),
        material: "authored_source".into(),
        admission: action.into(),
        side: "working".into(),
        rule: id.into(),
        reason: reason.into(),
        prune: false,
        tier: "default".into(),
        shadowed_rules: Vec::new(),
        overridden_rules: Vec::new(),
        adapter: None,
    }
}
/// Extensions of source code a source-only place admits.
const CODE_EXTENSIONS: &[&str] = &[
    "rs", "zig", "py", "ts", "tsx", "js", "jsx", "svelte", "css", "sh", "ex", "exs", "kt", "c",
    "h", "cpp", "hpp", "qml",
];
/// Whether `path` is the folder a place of direct files (`folder/*`) names, in the rule's scope.
fn scoped_equals(
    path: &str,
    pattern: &str,
    policy: &CompiledPolicy,
    rule: &str,
    roots: &NamespaceRoots,
) -> bool {
    let Ok(folder) = glob(pattern.trim_end_matches("/*")) else {
        return false;
    };
    policy
        .policy
        .rule
        .iter()
        .find(|r| r.id == rule)
        .and_then(|r| place(&r.place).ok())
        .is_some_and(|(scope, _)| {
            scoped(scope, path, roots)
                .iter()
                .any(|relative| folder.is_match(relative))
        })
}
/// A folder that leads to (or is) the fixed folder of an explicit hidden place.
fn hidden_route(path: &str, directory: bool, policy: &CompiledPolicy) -> bool {
    directory
        && policy
            .policy
            .rule
            .iter()
            .zip(&policy.patterns)
            .filter(|(r, _)| r.hidden && r.action == "embed")
            .any(|(_, pattern)| {
                let fixed = pattern
                    .split('/')
                    .take_while(|p| !p.contains(['*', '?', '[', '{']))
                    .collect::<Vec<_>>()
                    .join("/");
                fixed == path || fixed.starts_with(&format!("{path}/"))
            })
}
fn rank(action: &str) -> u8 {
    match action {
        "never" => 2,
        "list_only" => 1,
        _ => 0,
    }
}
fn prefix(pattern: &str) -> usize {
    pattern
        .split('/')
        .take_while(|p| !p.contains(['*', '?', '[', '{']))
        .count()
}
fn matches(g: &GlobMatcher, _pattern: &str, path: &str, directory: bool) -> bool {
    g.is_match(path) || (directory && g.is_match(format!("{path}/")))
}
fn scoped<'a>(scope: &str, path: &'a str, roots: &NamespaceRoots) -> Vec<&'a str> {
    if scope == "any" {
        return vec![path];
    }
    if scope == "home" {
        return if !roots
            .roots
            .iter()
            .any(|r| path == r || path.starts_with(&format!("{r}/")))
        {
            vec![path]
        } else {
            Vec::new()
        };
    }
    let prefixes: Vec<&str> = if let Some(role) = scope.strip_prefix("root:") {
        roots
            .roles
            .get(role)
            .map(|s| s.as_str())
            .into_iter()
            .collect()
    } else if let Some(key) = scope.strip_prefix("project:") {
        roots
            .projects
            .iter()
            .filter(|(k, _)| key == "*" || *k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    } else {
        Vec::new()
    };
    prefixes
        .into_iter()
        .filter_map(|p| {
            if path == p {
                Some("")
            } else {
                path.strip_prefix(p).and_then(|v| v.strip_prefix('/'))
            }
        })
        .collect()
}
pub fn classify(m: &Metadata) -> Decision {
    classify_in(m, default_roots())
}
pub fn classify_in(m: &Metadata, roots: &NamespaceRoots) -> Decision {
    classify_with(m, roots, compiled())
}
pub fn classify_with(m: &Metadata, roots: &NamespaceRoots, policy: &CompiledPolicy) -> Decision {
    let namespace = m.path.split('/').next().unwrap_or("");
    // A private reader's fixed source container is a traversal boundary, even for
    // sibling files that are not text (audio and metadata must not leak note names).
    let private_container = policy.private_containers.iter().any(|(scope, prefix)| {
        scoped(scope, &m.path, roots)
            .iter()
            .any(|p| *p == prefix || p.starts_with(&format!("{prefix}/")))
    });
    let deny = |id, reason| {
        let mut d = decision(namespace, "never", id, reason);
        d.prune = true;
        d.tier = "safety".into();
        if private_container {
            d.side = "private".into();
        }
        d
    };
    if !safe_relative(&m.path) {
        return deny(
            "unsafe-path",
            "Only confined normalized paths are accepted.",
        );
    }
    if !matches!(m.kind.as_str(), "file" | "directory") {
        return deny(
            "non-regular",
            "Links and nonregular entries are never followed.",
        );
    }
    if m.kind == "directory" && private_container {
        return deny(
            "private-source-boundary",
            "Dedicated private source containers are never traversed by the working walker.",
        );
    }
    if m.visibility.is_some()
        || m.material_class
            .as_deref()
            .is_some_and(|v| v != "authored_source" && v != "record")
    {
        let mut d = deny(
            "explicit-metadata",
            "Explicit private or generated metadata is outside working admission.",
        );
        if m.visibility.is_some() {
            d.side = "private".into();
        }
        return d;
    }
    if m.kind == "file" && m.bytes > policy.policy.engine.max_embed_bytes {
        return deny("oversize", "File exceeds the bounded text admission limit.");
    }
    // These are content-safety constraints, independent of a declaration's path breadth.
    // The tracker adapter describes extracted rows, never admission of its binary payload.
    let extension = Path::new(&m.path)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let payload = matches!(
        extension.as_str(),
        "mp4"
            | "mkv"
            | "mov"
            | "webm"
            | "mp3"
            | "wav"
            | "flac"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "zip"
            | "tar"
            | "gz"
            | "gguf"
            | "safetensors"
            | "onnx"
            | "bin"
            | "so"
    );
    let blocked_app = m.path.split('/').any(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "comfyui" | "davinci resolve" | "davinci_resolve"
        )
    });
    if blocked_app || payload {
        return deny(
            "content-safety",
            "Ineligible application trees and media payloads are outside the kernel.",
        );
    }
    let tracker_adapter_path = roots
        .roles
        .get("memory")
        .is_some_and(|root| m.path == format!("{root}/tracker/live/store/tracker.sqlite"));
    let matched_rules = policy.matches(&m.path, roots, m.kind == "directory");
    // A hidden place a rule names explicitly, or a folder on the way to one, is not refused as
    // hidden; every other refusal still applies.
    let hidden_exempt = matched_rules.iter().any(|i| policy.policy.rule[*i].hidden)
        || hidden_route(&m.path, m.kind == "directory", policy);
    // Shadows are rejected for both sides before any native-reader exception.
    for i in &matched_rules {
        let r = &policy.policy.rule[*i];
        if r.place.starts_with("any:")
            && r.action == "never"
            && r.prune
            && r.id != "never-hidden"
            && !(tracker_adapter_path && r.id == "never-sqlite")
        {
            let mut d = decision(namespace, "never", &r.id, &r.reason);
            d.prune = true;
            d.tier = "pruning_never".into();
            if private_container {
                d.side = "private".into();
            }
            return d;
        }
    }
    // Dedicated private readers submit native source files directly. This explicit source
    // declaration is the exception to general hidden-settings and raw-log exclusions.
    // The working walker never reads these private bytes.
    if m.path == ".local/share/ovrin-private" || m.path.starts_with(".local/share/ovrin-private/") {
        return deny(
            "extremely-private-source",
            "Private storage is not a source corpus.",
        );
    }
    if m.kind == "file" {
        for (source, g) in policy
            .policy
            .private_source
            .iter()
            .zip(&policy.private_globs)
        {
            let (scope, _) = place(&source.place).expect("validated private source place");
            if scoped(scope, &m.path, roots).iter().any(|p| g.is_match(p)) {
                let mut d = decision(
                    namespace,
                    "embed",
                    &format!("private-{}", source.kind),
                    "Native operator words require their dedicated private reader.",
                );
                d.side = "private".into();
                d.tier = "private_source".into();
                return d;
            }
        }
    }
    if private_container {
        return deny(
            "private-source-boundary",
            "Non-reader files within private source containers remain private.",
        );
    }
    // Copy boundaries narrow a broad admitted place (the manifest's classes included).
    // Global refusals (hidden trees included) still win below.
    let refused = matched_rules.iter().any(|i| {
        let r = &policy.policy.rule[*i];
        r.place.starts_with("any:") && r.action == "never" && r.prune
    });
    if let Some(r) = matched_rules
        .iter()
        .map(|i| &policy.policy.rule[*i])
        .find(|r| r.boundary && !refused)
    {
        let mut d = decision(namespace, &r.action, &r.id, &r.reason);
        d.side = r.side.clone();
        d.prune = true;
        d.tier = "copy_boundary".into();
        if d.admission == "list_only" {
            d.material = "record".into();
        }
        return d;
    }
    if m.path == "namespace-root" {
        return decision(
            namespace,
            "list_only",
            "routing",
            "Namespace routing container.",
        );
    }
    let directory = m.kind == "directory";
    let mut candidates = matched_rules
        .iter()
        .map(|i| (*i, &policy.policy.rule[*i], policy.patterns[*i].as_str()))
        .collect::<Vec<_>>();
    // Global refusal boundaries cannot be widened by a broad namespace class.
    // Native private adapters were resolved above and never enter the working walker.
    if hidden_exempt {
        candidates.retain(|(_, r, _)| r.id != "never-hidden");
    }
    if let Some((_, r, _)) = candidates.iter().find(|(_, r, _)| {
        r.place.starts_with("any:")
            && r.action == "never"
            && r.prune
            && !(tracker_adapter_path && r.id == "never-sqlite")
    }) {
        let mut d = decision(namespace, "never", &r.id, &r.reason);
        d.prune = true;
        d.tier = "pruning_never".into();
        return d;
    }
    candidates.sort_by_key(|(i, r, p)| {
        (
            std::cmp::Reverse(r.action == "never" && r.prune),
            std::cmp::Reverse(r.override_parent),
            std::cmp::Reverse(prefix(p)),
            std::cmp::Reverse(rank(&r.action)),
            *i,
        )
    });
    let mut d = if let Some((_, r, winning_pattern)) = candidates.first() {
        let mut d = decision(namespace, &r.action, &r.id, &r.reason);
        d.side = r.side.clone();
        d.prune = r.prune;
        d.tier = if r.prune && r.action == "never" {
            "pruning_never"
        } else if r.override_parent {
            "scoped_exception"
        } else if candidates.get(1).is_some_and(|(_, other, pattern)| {
            prefix(winning_pattern) > prefix(pattern) && !other.override_parent
        }) {
            "literal_prefix"
        } else if candidates
            .get(1)
            .is_some_and(|(_, other, _)| rank(&r.action) > rank(&other.action))
        {
            "stricter_action"
        } else if candidates.len() > 1 {
            "declaration_order"
        } else {
            "single_match"
        }
        .into();
        d.shadowed_rules = candidates
            .iter()
            .skip(1)
            .map(|(_, r, _)| r.id.clone())
            .collect();
        d
    } else {
        decision(
            namespace,
            "never",
            "default",
            "No policy place admits this path.",
        )
    };
    if roots.index.is_some() {
        let role = roots
            .roles
            .iter()
            .find(|(_, dir)| m.path == **dir || m.path.starts_with(&format!("{dir}/")));
        let relative = role
            .map(|(_, dir)| {
                m.path
                    .strip_prefix(dir)
                    .unwrap_or("")
                    .trim_start_matches('/')
            })
            .unwrap_or(&m.path);
        let role_name = role.map(|(r, _)| r.as_str()).unwrap_or("");
        let mut ids = Vec::new();
        for key in [None, Some(role_name.to_owned())] {
            if let Some(group) = roots.manifest_groups.get(&key) {
                for id in group.set.matches(relative) {
                    ids.push(group.indices[id]);
                }
                if directory {
                    for id in group.set.matches(format!("{relative}/")) {
                        ids.push(group.indices[id]);
                    }
                }
            }
        }
        ids.sort_unstable();
        ids.dedup();
        let mut declarations = Vec::new();
        for id in ids {
            let declaration = &roots.declarations[id];
            let r = &declaration.value;
            let exception_applies = r
                .get("except_roles")
                .and_then(|v| v.as_array())
                .is_none_or(|roles| roles.iter().any(|v| v.as_str() == Some(role_name)));
            if exception_applies && declaration.except.iter().any(|g| g.is_match(relative)) {
                continue;
            }
            declarations.push(declaration);
        }
        declarations.sort_by_key(|r| {
            std::cmp::Reverse(rank(r.value["action"].as_str().unwrap_or("never")))
        });
        if let Some(declaration) = declarations.first() {
            let r = &declaration.value;
            let action = r["action"].as_str().unwrap_or("never");
            let mut next = decision(
                namespace,
                action,
                &format!("manifest:{}", r["class"].as_str().unwrap_or("unknown")),
                r["reason"].as_str().unwrap_or("Manifest declaration."),
            );
            next.side = r["side"].as_str().unwrap_or("working").into();
            next.prune = directory
                && (action == "never"
                    || (action == "list_only"
                        && declaration
                            .paths
                            .iter()
                            .any(|(p, g)| p.ends_with("/**") && matches(g, p, relative, true))));
            // List-only containers can route an explicitly excepted exact adapter path.
            if directory
                && action == "list_only"
                && r["except_paths"].as_array().is_some_and(|ps| {
                    ps.iter().any(|p| {
                        p.as_str()
                            .is_some_and(|p| p.starts_with(&format!("{relative}/")))
                    })
                })
            {
                next.prune = false;
            }
            next.tier = "manifest_index".into();
            next.adapter = r["adapter"].as_str().map(str::to_owned);
            next.shadowed_rules = declarations
                .iter()
                .skip(1)
                .map(|r| {
                    format!(
                        "manifest:{}",
                        r.value["class"].as_str().unwrap_or("unknown")
                    )
                })
                .collect();
            next.overridden_rules = candidates
                .iter()
                .filter(|(_, r, _)| r.action != next.admission)
                .map(|(_, r, _)| r.id.clone())
                .collect();
            d = next;
        }
    }
    // Namespace classes grant places, not permission to read arbitrary payload types.
    let name = Path::new(&m.path)
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or("");
    let script_place = policy
        .policy
        .rule
        .iter()
        .zip(&policy.patterns)
        .find(|(r, _)| r.scripts && r.id == d.rule)
        .map(|(_, p)| p.as_str());
    let scripts = script_place.is_some();
    // A place of direct files (`folder/*`) does not reach into its subfolders: an installed kit
    // or cache there is not walked.
    if let Some(pattern) = script_place.filter(|p| p.ends_with("/*")) {
        if m.kind == "directory" && !scoped_equals(&m.path, pattern, policy, d.rule.as_str(), roots)
        {
            d.prune = true;
        }
    }
    if scripts && m.kind == "file" && d.admission == "embed" {
        if extension.is_empty() || CODE_EXTENSIONS.contains(&extension.as_str()) {
            return d;
        }
        return deny(
            "source-only-place",
            "This place admits source and described scripts only.",
        );
    }
    if m.kind == "file"
        && d.admission == "embed"
        && d.side == "working"
        && !policy.policy.engine.embed_extensions.is_empty()
        && !policy
            .policy
            .engine
            .embed_extensions
            .iter()
            .any(|e| e == &extension)
        && !policy.policy.engine.embed_names.iter().any(|n| n == name)
    {
        return deny(
            "unsupported-text-type",
            "Only declared source and text types enter the kernel.",
        );
    }
    if let Some(class) = d.rule.strip_prefix("manifest:") {
        d.material = class.into();
    } else if d.admission == "list_only" {
        d.material = "record".into();
    }
    // A default directory is a route to named descendants, unless it is outside all governed roots.
    if directory && d.rule == "default" {
        d.prune = !hidden_route(&m.path, true, policy)
            && !roots.roots.contains(&m.path)
            && !roots
                .roots
                .iter()
                .any(|r| m.path.starts_with(&format!("{r}/")))
            && !policy
                .policy
                .private_source
                .iter()
                .any(|s| s.place.contains(&m.path));
    }
    d
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Counts {
    pub files: u64,
    pub chunks: u64,
    pub bytes: u64,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct PolicyCensus {
    pub policy_sha256: String,
    pub files: u64,
    pub by_admission: BTreeMap<String, u64>,
    pub by_material: BTreeMap<String, u64>,
    pub by_admission_material: BTreeMap<String, u64>,
    pub pruned_boundaries: u64,
    pub pruned_by_rule: BTreeMap<String, u64>,
    #[serde(default)]
    pub by_rule: BTreeMap<String, Counts>,
    #[serde(default)]
    pub by_action: BTreeMap<String, Counts>,
    #[serde(default)]
    pub by_side: BTreeMap<String, Counts>,
    #[serde(default)]
    pub by_type: BTreeMap<String, Counts>,
    /// Searchable working files/chunks, after explicit content omissions.
    #[serde(default)]
    pub indexed: Counts,
    #[serde(default)]
    pub manifest_sha256: String,
    #[serde(default)]
    pub manifest_index_sha256: String,
    #[serde(default)]
    pub roots: BTreeMap<String, String>,
    #[serde(default)]
    pub overridden_rules: BTreeMap<String, u64>,
    #[serde(default)]
    pub explanations: BTreeMap<String, Decision>,
    #[serde(default)]
    pub omissions: BTreeMap<String, u64>,
}
impl PolicyCensus {
    pub fn explain(&self, path: &str) -> Option<&Decision> {
        self.explanations.get(path)
    }
    /// Remove an indexed file's contribution before its checkpoint replacement.
    pub fn remove(&mut self, path: &str, bytes: u64, chunks: u64) {
        let Some(d) = self.explanations.remove(path) else {
            return;
        };
        self.files = self.files.saturating_sub(1);
        for (map, key) in [
            (&mut self.by_admission, d.admission.clone()),
            (&mut self.by_material, d.material.clone()),
            (
                &mut self.by_admission_material,
                format!("{}/{}", d.admission, d.material),
            ),
        ] {
            if let Some(n) = map.get_mut(&key) {
                *n = n.saturating_sub(1);
            }
        }
        for (map, key) in [
            (&mut self.by_rule, d.rule.clone()),
            (&mut self.by_action, d.admission.clone()),
            (&mut self.by_side, d.side.clone()),
            (&mut self.by_type, source_type(path)),
        ] {
            if let Some(n) = map.get_mut(&key) {
                n.files = n.files.saturating_sub(1);
                n.chunks = n.chunks.saturating_sub(chunks);
                n.bytes = n.bytes.saturating_sub(bytes);
            }
        }
        if d.admission == "embed" && d.side == "working" && chunks > 0 {
            self.indexed.files = self.indexed.files.saturating_sub(1);
            self.indexed.chunks = self.indexed.chunks.saturating_sub(chunks);
            self.indexed.bytes = self.indexed.bytes.saturating_sub(bytes);
        }
        for id in d.overridden_rules {
            if let Some(n) = self.overridden_rules.get_mut(&id) {
                *n = n.saturating_sub(1);
            }
        }
    }
    pub fn record(&mut self, path: &str, d: &Decision, bytes: u64, chunks: u64) {
        self.files += 1;
        *self.by_admission.entry(d.admission.clone()).or_default() += 1;
        *self.by_material.entry(d.material.clone()).or_default() += 1;
        *self
            .by_admission_material
            .entry(format!("{}/{}", d.admission, d.material))
            .or_default() += 1;
        let update = |c: &mut Counts| {
            c.files += 1;
            c.chunks += chunks;
            c.bytes += bytes;
        };
        update(self.by_rule.entry(d.rule.clone()).or_default());
        update(self.by_action.entry(d.admission.clone()).or_default());
        update(self.by_side.entry(d.side.clone()).or_default());
        update(self.by_type.entry(source_type(path)).or_default());
        if d.admission == "embed" && d.side == "working" && chunks > 0 {
            update(&mut self.indexed);
        }
        for id in &d.overridden_rules {
            *self.overridden_rules.entry(id.clone()).or_default() += 1;
        }
        // Names and decisions only; no source text is retained by the census.
        self.explanations.insert(path.into(), d.clone());
    }
}
fn source_type(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "extensionless".into())
}
pub fn census<'a>(
    files: impl IntoIterator<Item = &'a Decision>,
    pruned: impl IntoIterator<Item = &'a Decision>,
) -> PolicyCensus {
    let mut c = PolicyCensus {
        policy_sha256: policy_sha256().into(),
        ..Default::default()
    };
    for d in files {
        c.record("", d, 0, 0);
    }
    c.explanations.clear();
    for d in pruned {
        c.pruned_boundaries += 1;
        *c.pruned_by_rule.entry(d.rule.clone()).or_default() += 1;
    }
    c
}
pub fn translate(path: &str) -> String {
    static MOVES: OnceLock<BTreeMap<String, BTreeMap<String, String>>> = OnceLock::new();
    let moves = MOVES.get_or_init(|| {
        serde_json::from_str(include_str!("../policy/recorded-moves.json"))
            .expect("checked move history")
    });
    if let Some(dest) = moves["recorded_moves"].get(path) {
        return dest.clone();
    }
    moves["project_moves"]
        .iter()
        .filter(|(p, _)| path == **p || path.starts_with(&format!("{p}/")))
        .max_by_key(|(p, _)| p.len())
        .map(|(from, to)| format!("{to}{}", &path[from.len()..]))
        .unwrap_or_else(|| path.into())
}
/// Render exactly the selected policy; no filesystem walk or source body read.
pub fn page() -> String {
    compiled().page()
}
impl CompiledPolicy {
    pub fn page(&self) -> String {
        let mut s = format!("# Lorengine admission policy\n\nSchema `{}`, SHA256 `{}`. Namespace roles and project keys resolve from the manifest. Safety and global pruning refusals win; native private sources use dedicated readers. Manifest declarations then decide classes; fallback precedence is scoped exception, longest literal prefix, stricter action, declaration order. Unmatched files are never. Only declared text types are embedded. Listed records expose names and confined pointers without reading bodies. Checkpoints and census stop at record boundaries; only an explicit name lookup traverses their names. Pruned counts describe boundaries, not unseen files. Links are never followed. Census and prepare share admission and chunking. Checkpoints reconcile changes; edits start nothing.\n\n", self.policy.schema, self.sha256);
        s.push_str(&format!(
            "\nKernel limits: {} files, {} bytes; per source {} bytes. Text extensions: {}.\n\n",
            self.policy.engine.max_kernel_files,
            self.policy.engine.max_kernel_bytes,
            self.policy.engine.max_embed_bytes,
            self.policy.engine.embed_extensions.join(", ")
        ));
        s.push_str("| Rule | Place | Action | Side | Reason |\n|---|---|---|---|---|\n");
        for r in &self.policy.rule {
            s.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                r.id, r.place, r.action, r.side, r.reason
            ));
        }
        s
    }
}

#[cfg(test)]
mod bounded_matching_tests {
    use super::*;
    #[test]
    fn a_thousand_rules_use_one_compiled_group_and_keep_exact_decisions() {
        let mut text =
            "schema='lorengine.policy/v3'\n[engine]\ndefault='never'\nmax_embed_bytes=524288\n"
                .to_owned();
        for i in 0..1000 {
            text.push_str(&format!("\n[[rule]]\nid='r{i}'\naction='embed'\nside='working'\nplace='any:src/f{i}.rs'\nreason='Planted source'\n"));
        }
        let policy = CompiledPolicy::parse(&text).unwrap();
        assert_eq!(policy.groups.len(), 1);
        let before = GLOB_COMPILES.with(|n| n.get());
        for i in 0..1000 {
            let d = classify_with(
                &Metadata {
                    path: format!("src/f{i}.rs"),
                    kind: "file".into(),
                    bytes: 30,
                    visibility: None,
                    material_class: None,
                },
                &NamespaceRoots::default(),
                &policy,
            );
            assert_eq!(d.rule, format!("r{i}"));
        }
        assert_eq!(GLOB_COMPILES.with(|n| n.get()), before);
    }
    #[test]
    fn classification_never_compiles_globs_after_policy_and_manifest_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ovrin.build.json");
        std::fs::write(&path, r#"{"roots":[{"role":"memory","dir":"records"}],"projects":{},"index":{"path_base":"role_root","roles":{"memory":[{"class":"reports","paths":["reports/**"],"action":"list_only","side":"working"}]}}}"#).unwrap();
        let roots = load_roots(&path).unwrap();
        let policy = CompiledPolicy::parse(POLICY_BYTES).unwrap();
        let before = GLOB_COMPILES.with(|n| n.get());
        for _ in 0..1000 {
            let d = classify_with(
                &Metadata {
                    path: "records/reports".into(),
                    kind: "directory".into(),
                    bytes: 0,
                    visibility: None,
                    material_class: None,
                },
                &roots,
                &policy,
            );
            assert!(d.prune);
            assert_eq!(d.admission, "list_only");
        }
        assert_eq!(GLOB_COMPILES.with(|n| n.get()), before);
    }
}

#[cfg(test)]
mod public_manifest_path_tests {
    use super::*;

    #[test]
    fn explicit_manifest_path_wins_over_environment() {
        let supplied = Path::new("/example/workspace/custom-manifest.json");
        assert_eq!(manifest_path(Some(supplied)), supplied);
    }

    #[test]
    fn default_manifest_uses_the_receiving_environment() {
        let expected = std::env::var_os("LORENGINE_NAMESPACE_MANIFEST")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|home| home.join("ovrin.build.json"))
                    .unwrap_or_else(|| PathBuf::from("ovrin.build.json"))
            });
        assert_eq!(manifest_path(None), expected);
    }
}
