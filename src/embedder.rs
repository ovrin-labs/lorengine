//! Pluggable local embedding backends.

use std::fs;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::{EmbeddingBackendKind, EmbeddingConfig};
use crate::error::{Error, IoContext, Result};
use crate::types::{ModelState, ModelStatus, STANDALONE_SCHEMA_VERSION};

mod static_model;
pub use static_model::StaticEmbedder;

/// Construct a static model directly, without altering legacy backend selection.
pub fn build_static(config: &EmbeddingConfig) -> Result<Box<dyn Embedder>> {
    let dir = config
        .model_path
        .as_ref()
        .ok_or_else(|| Error::Config("static embedding requires model_path".into()))?;
    Ok(Box::new(StaticEmbedder::open(
        dir,
        config.model_blake3.as_deref(),
    )?))
}

/// Timed synchronous sample on exactly one caller thread.
#[derive(Debug)]
pub struct Rate {
    pub chunks_per_second: f64,
    pub sample_size: usize,
    pub wall_time: Duration,
    pub thread_count: usize,
}

pub fn measure_rate(embedder: &dyn Embedder, sample: &[String]) -> Result<Rate> {
    let start = Instant::now();
    // Bound temporary outputs independently of the sample's size.
    for batch in sample.chunks(64) {
        let _ = embedder.embed_batch(batch)?;
    }
    let wall_time = start.elapsed();
    Ok(Rate {
        chunks_per_second: sample.len() as f64 / wall_time.as_secs_f64().max(f64::MIN_POSITIVE),
        sample_size: sample.len(),
        wall_time,
        thread_count: 1,
    })
}

/// Which side of retrieval a text is embedded for. Instruction-tuned embedders apply an
/// asymmetric profile: queries carry an instruction, stored documents carry none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbedRole {
    Document,
    Query,
}

/// A local embedding implementation. Backends must not make network calls.
pub trait Embedder: Send + Sync {
    /// Human-readable backend/model identity recorded in every generation.
    fn identity(&self) -> String;
    /// Fixed output dimensionality.
    fn dimensions(&self) -> usize;
    /// Report capability without executing inference. Unknown implementations fail closed.
    fn status(&self) -> ModelStatus {
        ModelStatus {
            schema_version: STANDALONE_SCHEMA_VERSION,
            backend: "unknown".into(),
            identity: self.identity(),
            dimensions: self.dimensions(),
            state: ModelState::Unverified,
            model_path: None,
            model_blake3: None,
            tool_path: None,
            tool_blake3: None,
            tokenizer_identity: None,
            preprocessing_identity: None,
            reasons: vec!["backend capability has not been verified".into()],
        }
    }
    /// Prepare query-only assets at a checkpoint; never called by a query.
    fn prepare_query(&self, _connection: &rusqlite::Connection) -> Result<()> {
        Ok(())
    }
    /// Embed one or more texts in input order (stored-document side).
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
    /// Embed texts for an explicit retrieval role. Symmetric backends (hashing) ignore it;
    /// the engine embeds query text with `EmbedRole::Query`.
    fn embed_batch_role(&self, texts: &[String], _role: EmbedRole) -> Result<Vec<Vec<f32>>> {
        self.embed_batch(texts)
    }
}

/// Construct the configured backend after provenance checks.
pub fn build(config: &EmbeddingConfig) -> Result<Box<dyn Embedder>> {
    validate(config)?;
    if matches!(config.backend, EmbeddingBackendKind::Static) {
        return build_static(config);
    }
    verify_model(config)?;
    match config.backend {
        EmbeddingBackendKind::Static => build_static(config),
        EmbeddingBackendKind::Hashing => Ok(Box::new(HashingEmbedder::new(
            config.dimensions,
            config.model_id.clone(),
        ))),
        EmbeddingBackendKind::Command => {
            let mut config = config.clone();
            match resolve_program(&config.command[0]) {
                Ok(path) => config.command[0] = path.to_string_lossy().into_owned(),
                // Preserve legacy read-only health even when its unpinned tool is
                // absent. Pinned routes fail configuration; inference always refuses.
                Err(_) if config.command_blake3.is_none() => {}
                Err(e) => {
                    return Err(Error::Config(format!(
                        "embedding executable unavailable: {e}"
                    )))
                }
            }
            verify_tool(&config)?;
            Ok(Box::new(CommandEmbedder { config }))
        }
    }
}

fn verify_model(config: &EmbeddingConfig) -> Result<()> {
    let Some(path) = &config.model_path else {
        if config.model_blake3.is_some() {
            return Err(Error::Config(
                "embedding.model_blake3 requires embedding.model_path".into(),
            ));
        }
        return Ok(());
    };
    if !path.is_file() {
        return Err(Error::Config(format!(
            "embedding model does not exist: {}",
            path.display()
        )));
    }
    if let Some(expected) = &config.model_blake3 {
        let actual = digest(path)?;
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(Error::Config(format!(
                "embedding model digest mismatch for {}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Deterministic feature-hashing fallback used for bootstrap and tests.
///
/// This is a feature-hashing projection, not a replacement for the
/// production sentence-embedding model used by the original implementation.
#[derive(Debug, Clone)]
pub struct HashingEmbedder {
    dimensions: usize,
    model_id: String,
}

impl HashingEmbedder {
    #[must_use]
    pub fn new(dimensions: usize, model_id: String) -> Self {
        Self {
            dimensions,
            model_id,
        }
    }

    fn embed_one(&self, text: &str) -> Vec<f32> {
        let mut vector = vec![0.0_f32; self.dimensions];
        let normalized = text.to_ascii_lowercase();
        let tokens = tokenize(&normalized);
        for (position, token) in tokens.iter().enumerate() {
            add_feature(&mut vector, token.as_bytes(), 1.0);
            if let Some(next) = tokens.get(position + 1) {
                let bigram = format!("{token}\u{1f}{next}");
                add_feature(&mut vector, bigram.as_bytes(), 0.45);
            }
        }
        for window in normalized.as_bytes().windows(3).take(50_000) {
            add_feature(&mut vector, window, 0.08);
        }
        normalize(&mut vector);
        vector
    }
}

impl Embedder for HashingEmbedder {
    fn status(&self) -> ModelStatus {
        let mut status = ModelStatus {
            schema_version: STANDALONE_SCHEMA_VERSION,
            backend: "hashing".into(),
            identity: self.identity(),
            dimensions: self.dimensions(),
            state: ModelState::Bootstrap,
            model_path: None,
            model_blake3: None,
            tool_path: None,
            tool_blake3: None,
            tokenizer_identity: Some("ascii-word-v1".into()),
            preprocessing_identity: Some("ascii-lowercase-trigram-v1".into()),
            reasons: Vec::new(),
        };
        status
            .reasons
            .push("feature hashing does not establish sentence-embedding retrieval".into());
        status
    }

    fn identity(&self) -> String {
        self.model_id.clone()
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|text| self.embed_one(text)).collect())
    }
}

fn validate(config: &EmbeddingConfig) -> Result<()> {
    if !(32..=65_536).contains(&config.dimensions)
        || config.batch_size == 0
        || config.timeout_seconds == 0
        || !(1..=67_108_864).contains(&config.max_output_bytes)
        || config.model_id.trim().is_empty()
    {
        return Err(Error::Config(
            "invalid embedding dimensions, identity or I/O bounds".into(),
        ));
    }
    for hash in [&config.model_blake3, &config.command_blake3]
        .into_iter()
        .flatten()
    {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Config(
                "embedding digests must be 64 hexadecimal characters".into(),
            ));
        }
    }
    if config.model_path.as_ref().is_some_and(|p| !p.is_absolute()) {
        return Err(Error::Config(
            "embedding model path must be absolute".into(),
        ));
    }
    if matches!(config.backend, EmbeddingBackendKind::Command) && config.command.is_empty() {
        return Err(Error::Config("empty embedding command".into()));
    }
    Ok(())
}

pub(crate) fn digest(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).at(path)?;
    let mut hash = blake3::Hasher::new();
    let mut buffer = [0; 65_536];
    loop {
        let n = file.read(&mut buffer).at(path)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hash.finalize().to_hex().to_string())
}

pub(crate) fn resolve_program(program: &str) -> Result<std::path::PathBuf> {
    let path = if program.contains('/') {
        std::path::PathBuf::from(program)
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|p| p.join(program))
            .find(|p| p.is_file())
            .ok_or_else(|| Error::Config("embedding executable is absent from PATH".into()))?
    };
    fs::canonicalize(&path).at(&path)
}

fn verify_tool(config: &EmbeddingConfig) -> Result<()> {
    if let Some(expected) = &config.command_blake3 {
        if !digest(Path::new(&config.command[0]))?.eq_ignore_ascii_case(expected) {
            return Err(Error::Config("embedding command digest mismatch".into()));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct CommandEmbedder {
    config: EmbeddingConfig,
}

// Each invocation owns a process group; deadline/error/drop reaps its direct child
// and stops descendants that retain pipe handles. No daemon or global process is touched.
struct Invocation(std::process::Child);
impl Drop for Invocation {
    fn drop(&mut self) {
        let _ = Command::new("/usr/bin/kill")
            .args(["-KILL", "--", &format!("-{}", self.0.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn backend_io(error: std::io::Error) -> Error {
    Error::Embedding(format!("backend I/O failed: {error}"))
}

fn read_bounded(stream: &mut UnixStream, bytes: &mut Vec<u8>, remaining: usize) -> Result<bool> {
    let mut buffer = [0; 8192];
    let capacity = buffer.len().min(remaining.saturating_add(1));
    match stream.read(&mut buffer[..capacity]) {
        Ok(0) => Ok(true),
        Ok(n) if n > remaining => Err(Error::Embedding("backend output limit exceeded".into())),
        Ok(n) => {
            bytes.extend_from_slice(&buffer[..n]);
            Ok(false)
        }
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
        Err(e) => Err(Error::Embedding(format!("backend output failed: {e}"))),
    }
}

#[derive(Debug, Serialize)]
struct CommandRequest<'a> {
    model_id: &'a str,
    model_path: Option<&'a Path>,
    dimensions: usize,
    texts: &'a [String],
    role: EmbedRole,
}

#[derive(Debug, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum CommandResponse {
    Direct(Vec<Vec<f32>>),
    Wrapped { embeddings: Vec<Vec<f32>> },
}

impl Embedder for CommandEmbedder {
    fn identity(&self) -> String {
        // Unpinned legacy command generations retain their existing identity. Pinned
        // routes bind argv, artifacts, tokenizer and preprocessing to compatibility.
        if self.config.command_blake3.is_some()
            || self.config.model_blake3.is_some()
            || self.config.tokenizer_identity.is_some()
            || self.config.preprocessing_identity.is_some()
        {
            let recipe = (
                &self.config.model_id,
                &self.config.command,
                &self.config.command_blake3,
                &self.config.model_blake3,
                &self.config.tokenizer_identity,
                &self.config.preprocessing_identity,
                "lorengine-l2-f64-nonzero-v2",
            );
            let hash = blake3::hash(&serde_json::to_vec(&recipe).expect("serializable recipe"));
            format!("command:{}:{}", self.config.model_id, hash.to_hex())
        } else {
            format!("command:{}", self.config.model_id)
        }
    }

    fn dimensions(&self) -> usize {
        self.config.dimensions
    }

    fn status(&self) -> ModelStatus {
        let mut reasons = Vec::new();
        if self.config.model_path.is_none()
            || self.config.model_blake3.is_none()
            || self.config.command_blake3.is_none()
            || self
                .config
                .tokenizer_identity
                .as_ref()
                .is_none_or(|s| s.trim().is_empty())
            || self
                .config
                .preprocessing_identity
                .as_ref()
                .is_none_or(|s| s.trim().is_empty())
        {
            reasons
                .push("model/tool/tokenizer/preprocessing provenance is not fully pinned".into());
        }
        if let Err(e) = resolve_program(&self.config.command[0]) {
            reasons.push(format!(
                "embedding executable unavailable; inference refused: {e}"
            ));
        }
        // Metadata alone does not establish a usable runtime or semantic quality.
        reasons.push(
            "real embedding smoke and semantic quality are not established by configuration".into(),
        );
        let state = match verify_model(&self.config).and_then(|_| verify_tool(&self.config)) {
            Ok(()) => ModelState::Unverified,
            Err(e) => {
                reasons.push(e.to_string());
                ModelState::Blocked
            }
        };
        ModelStatus {
            schema_version: STANDALONE_SCHEMA_VERSION,
            backend: "command".into(),
            identity: self.identity(),
            dimensions: self.dimensions(),
            state,
            model_path: self.config.model_path.clone(),
            model_blake3: self.config.model_blake3.clone(),
            tool_path: Some(self.config.command[0].clone().into()),
            tool_blake3: self.config.command_blake3.clone(),
            tokenizer_identity: self.config.tokenizer_identity.clone(),
            preprocessing_identity: self.config.preprocessing_identity.clone(),
            reasons,
        }
    }

    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.invoke(texts, EmbedRole::Document)
    }

    fn embed_batch_role(&self, texts: &[String], role: EmbedRole) -> Result<Vec<Vec<f32>>> {
        self.invoke(texts, role)
    }
}

impl CommandEmbedder {
    fn invoke(&self, texts: &[String], role: EmbedRole) -> Result<Vec<Vec<f32>>> {
        verify_model(&self.config)?;
        verify_tool(&self.config)?;
        let program = resolve_program(&self.config.command[0])
            .map_err(|e| Error::Embedding(format!("embedding executable unavailable: {e}")))?;
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        if texts.len() > self.config.batch_size {
            return Err(Error::Embedding("embedding batch limit exceeded".into()));
        }
        let request = CommandRequest {
            model_id: &self.config.model_id,
            model_path: self.config.model_path.as_deref(),
            dimensions: self.dimensions(),
            texts,
            role,
        };
        // Bound input before serializing, then bound escaped JSON too.
        let limit = self.config.max_output_bytes as usize;
        if texts
            .iter()
            .try_fold(0usize, |n, t| n.checked_add(t.len()))
            .is_none_or(|n| n > limit)
        {
            return Err(Error::Embedding("backend input limit exceeded".into()));
        }
        let body = serde_json::to_vec(&request)?;
        if body.len() > limit {
            return Err(Error::Embedding("backend input limit exceeded".into()));
        }
        let output = run_command(
            &program,
            &self.config.command[1..],
            &body,
            limit,
            Duration::from_secs(self.config.timeout_seconds),
        )?;
        let response: CommandResponse = serde_json::from_slice(&output)
            .map_err(|error| Error::Embedding(format!("invalid backend JSON: {error}")))?;
        let mut embeddings = match response {
            CommandResponse::Direct(value) => value,
            CommandResponse::Wrapped { embeddings } => embeddings,
        };
        if embeddings.len() != texts.len() {
            return Err(Error::Embedding(format!(
                "backend returned {} vectors for {} texts",
                embeddings.len(),
                texts.len()
            )));
        }
        for vector in &mut embeddings {
            if vector.len() != self.dimensions()
                || vector.iter().any(|value| !value.is_finite())
                || vector.iter().all(|v| *v == 0.0)
            {
                return Err(Error::Embedding(
                    "backend returned a malformed embedding vector".into(),
                ));
            }
            normalize(vector);
        }
        Ok(embeddings)
    }
}

/// Run one bounded command invocation in its own process group: JSON in, bytes out.
/// Shared by the embedder and the optional rerank stage.
pub(crate) fn run_command(
    program: &Path,
    args: &[String],
    body: &[u8],
    limit: usize,
    deadline: Duration,
) -> Result<Vec<u8>> {
    let started = Instant::now();
    let (mut input, child_input) = UnixStream::pair().map_err(backend_io)?;
    let (mut stdout, child_output) = UnixStream::pair().map_err(backend_io)?;
    let (mut stderr, child_error) = UnixStream::pair().map_err(backend_io)?;
    input.set_nonblocking(true).map_err(backend_io)?;
    stdout.set_nonblocking(true).map_err(backend_io)?;
    stderr.set_nonblocking(true).map_err(backend_io)?;
    let mut child = Invocation(
        // setpriv execs in place: the kernel delivers SIGKILL if this spawning
        // thread dies, including SIGKILL of Lorengine. No unsafe pre_exec hook.
        Command::new("/usr/bin/setpriv")
            .args([
                "--pdeathsig",
                "KILL",
                "--",
                "/bin/sh",
                "-c",
                r#"[ "$PPID" -eq "$1" ] || exit 125; shift; exec "$@""#,
                "lorengine-child",
            ])
            .arg(std::process::id().to_string())
            .arg(program)
            .args(args)
            .process_group(0)
            .stdin(Stdio::from(OwnedFd::from(child_input)))
            .stdout(Stdio::from(OwnedFd::from(child_output)))
            .stderr(Stdio::from(OwnedFd::from(child_error)))
            .spawn()
            .map_err(|e| Error::Embedding(format!("could not start backend: {e}")))?,
    );
    let mut written = 0;
    let mut input_closed = false;
    let mut output = Vec::new();
    let mut errors = Vec::new();
    let mut out_closed = false;
    let mut err_closed = false;
    let status = loop {
        if started.elapsed() >= deadline {
            return Err(Error::Embedding(
                "backend deadline exceeded; invocation cancelled".into(),
            ));
        }
        if !input_closed {
            if written < body.len() {
                match input.write(&body[written..]) {
                    Ok(0) => return Err(Error::Embedding("backend closed input".into())),
                    Ok(n) => written += n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(Error::Embedding(format!("backend input failed: {e}"))),
                }
            }
            if written == body.len() {
                input
                    .shutdown(std::net::Shutdown::Write)
                    .map_err(backend_io)?;
                input_closed = true;
            }
        }
        if !out_closed {
            let remaining = limit - output.len() - errors.len();
            out_closed = read_bounded(&mut stdout, &mut output, remaining)?;
        }
        if !err_closed {
            let remaining = limit - output.len() - errors.len();
            err_closed = read_bounded(&mut stderr, &mut errors, remaining)?;
        }
        if let Some(status) = child.0.try_wait().map_err(backend_io)? {
            if out_closed && err_closed {
                break status;
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    if !status.success() {
        return Err(Error::Embedding(format!(
            "backend exited unsuccessfully: {}",
            truncate(&String::from_utf8_lossy(&errors), 1_000)
        )));
    }
    Ok(output)
}

fn add_feature(vector: &mut [f32], feature: &[u8], weight: f32) {
    let digest = blake3::hash(feature);
    let bytes = digest.as_bytes();
    let raw = u64::from_le_bytes(bytes[..8].try_into().expect("fixed digest slice"));
    let index = (raw as usize) % vector.len();
    let sign = if bytes[8] & 1 == 0 { 1.0 } else { -1.0 };
    vector[index] += weight * sign;
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .filter(|token| token.len() > 1)
        .take(20_000)
        .map(ToOwned::to_owned)
        .collect()
}

/// L2-normalize every finite nonzero f32 vector in place.
/// Zero vectors remain zero; command output validation refuses them.
/// f64 accumulation represents even squared f32 subnormals without underflow.
pub fn normalize(vector: &mut [f32]) {
    let norm = vector
        .iter()
        .map(|value| f64::from(*value) * f64::from(*value))
        .sum::<f64>()
        .sqrt();
    if norm > 0.0 && norm.is_finite() {
        for value in vector {
            *value = (f64::from(*value) / norm) as f32;
        }
    }
}

pub(crate) fn truncate(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}
