//! Explicit, finite extract/assemble operations. All source-bearing output is private.
use super::*;
use crate::error::IoContext;
use crate::source_readers::{self, Kind, SourceRoot};
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const SOURCE_LIMIT: u64 = 256 * 1024 * 1024;
const TEXT_LIMIT: usize = 32768;
const FORMAT: &str = "lorengine.checkpoint-input/v1";
pub mod evaluate;
pub mod model;
mod native;

// Only fixed codes cross the CLI boundary; neither source text nor parser details do.
const CHECK_CODES: &[&str] = &[
    "extract_items_failed",
    "gpu_lease_missing",
    "cpu_rehearsal_required",
    "rule_prediction_hash_mismatch",
    "prediction_count_mismatch",
    "native_json_invalid",
    "native_layout_unsupported",
    "native_turn_range_unavailable",
    "native_operator_line_budget",
    "native_source_selection_failed",
    "freeze_schema_invalid",
    "unsafe_pool_filename",
    "pool_hash_mismatch",
    "validation_hash_mismatch",
    "validation_schema_invalid",
    "validation_pool_hash_mismatch",
    "validation_record_mismatch",
    "pool_id_invalid",
    "json_schema_invalid",
    "private_output_path_invalid",
    "output_exists",
    "source_not_regular",
    "source_byte_limit",
    "unsafe_source_path",
    "native_source_read_failed",
    "source_utf8_invalid",
    "source_changed_during_extract",
    "source_span_empty_or_over_budget",
    "bundle_hash_mismatch",
    "bundle_schema_mismatch",
    "bundle_span_mismatch",
    "packet_identity_mismatch",
    "duplicate_label_id",
    "missing_label_id",
    "extra_label_id",
    "subject_candidate_not_literal",
    "project_selection_invalid",
    "span_bytes_mismatch",
    "input_hash_mismatch",
    "prediction_missing",
    "prediction_duplicate",
    "pool_item_missing",
    "split_missing",
];
fn failed(code: &'static str) -> Error {
    Error::InvalidInput(code.into())
}
/// Safe named checks only. Never echo InvalidInput strings supplied by a caller.
pub fn error_code(error: &Error) -> &'static str {
    match error {
        Error::InvalidInput(detail) => CHECK_CODES
            .iter()
            .copied()
            .find(|c| *c == detail)
            .unwrap_or("invalid_input"),
        Error::Io { source, .. } => match source.kind() {
            std::io::ErrorKind::NotFound => "file_not_found",
            std::io::ErrorKind::PermissionDenied => "permission_denied",
            std::io::ErrorKind::AlreadyExists => "output_exists",
            _ => "io_error",
        },
        _ => error.public_class(),
    }
}

#[derive(Deserialize)]
struct PoolRow {
    id: String,
    locator: Value,
}
#[derive(Deserialize)]
struct Validation {
    input_sha256: String,
    records: Vec<Validated>,
}
#[derive(Deserialize)]
struct Validated {
    id: String,
    locator: Value,
    eligibility: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderedSpan {
    pub locator: String,
    pub turn: Option<u32>,
    /// Exact masked UTF-8 text given to both the label reader and inference.
    pub text: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenItem {
    pub id: String,
    pub path: String,
    pub bytes: u64,
    pub source_sha256: String,
    pub source: SourceIdentity,
    pub locator: String,
    pub spans: Vec<RenderedSpan>,
    pub rendered: String,
    pub rendered_sha256: String,
    pub packets: Vec<ChoicePacket>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub schema: String,
    pub input_hashes: BTreeMap<String, String>,
    pub excluded_ids: Vec<String>,
    pub items: Vec<FrozenItem>,
}
#[derive(Serialize, Deserialize)]
pub struct Receipt {
    pub schema: String,
    pub items: usize,
    pub packets: usize,
    pub sha256: String,
    pub bundle_sha256: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HumanInput {
    labeller_id: String,
    sessions: Vec<SessionSelection>,
    files: Vec<FileSelection>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionSelection {
    id: String,
    subject: SubjectSelection,
    project: LabelSelection,
    substantive: LabelSelection,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubjectSelection {
    candidates: Vec<HumanCandidate>,
    selected: HumanPick,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HumanCandidate {
    value: String,
    locator: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LabelSelection {
    selected: HumanPick,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileSelection {
    id: String,
    selected: HumanPick,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HumanPick {
    value: Option<String>,
    kind: Option<String>,
}
impl HumanPick {
    fn selection(&self, p: &ChoicePacket) -> Result<Selection> {
        match (&self.value, &self.kind) {
            (Some(value), None) => {
                let c = p
                    .candidates
                    .iter()
                    .find(|c| &c.value == value)
                    .ok_or_else(invalid)?;
                Ok(Selection::Candidate(c.id.clone()))
            }
            (None, Some(kind)) => match kind.as_str() {
                "other" => Ok(Selection::Other),
                "unknown" => Ok(Selection::Unknown),
                "abstain" => Ok(Selection::Abstain),
                _ => Err(invalid()),
            },
            _ => Err(invalid()),
        }
    }
}

fn hash(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn read_json<T: serde::de::DeserializeOwned>(p: &Path) -> Result<T> {
    // A public CLI prints only Error::public_class, never this parser's input/error.
    let b = fs::read(p).at(p)?;
    serde_json::from_slice(&b).map_err(|_| failed("json_schema_invalid"))
}
fn write_new(p: &Path, b: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(p)
        .at(p)?;
    f.write_all(b).at(p)?;
    f.sync_all().at(p)
}
fn private_dir(p: &Path, private_root: &Path) -> Result<()> {
    let parent = p.parent().ok_or_else(invalid)?.canonicalize().at(p)?;
    let allowed = private_root.canonicalize().at(private_root)?;
    if !parent.starts_with(&allowed) {
        return Err(failed("private_output_path_invalid"));
    }
    if p.exists() {
        return Err(failed("output_exists"));
    }
    Ok(())
}
fn utf8_prefix(s: &str, n: usize) -> &str {
    let mut end = s.len().min(n);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
fn canonical_locator(source: &str, turn: Option<(u32, u32)>) -> String {
    match turn {
        Some((start, end)) => format!("{source}#turns={start}-{end}"),
        None => format!("{source}#lines=1-prefix"),
    }
}
fn kind_name(kind: LabelKind) -> &'static str {
    match kind {
        LabelKind::Subject => "subject",
        LabelKind::Project => "project",
        LabelKind::Substantive => "substantive",
        LabelKind::AdmissionRecommendation => "admission_recommendation",
    }
}
pub fn packet_id(item: &FrozenItem, p: &ChoicePacket) -> String {
    format!("{}/{}", item.id, kind_name(p.kind))
}

/// Exactly one span renderer, also checked by load_bundle before inference or assembly.
pub fn render(spans: &[RenderedSpan]) -> String {
    spans
        .iter()
        .map(|s| format!("[{}] {}\n", s.locator, s.text))
        .collect()
}
fn add_spans(
    spans: &mut Vec<RenderedSpan>,
    used: &mut usize,
    loc: &str,
    turn: Option<u32>,
    text: &str,
) {
    for line in text.lines() {
        let overhead = loc.len() + 4;
        let available = TEXT_LIMIT.saturating_sub(*used + overhead);
        if available == 0 {
            return;
        }
        let body = utf8_prefix(line, available).to_owned();
        *used += overhead + body.len();
        spans.push(RenderedSpan {
            locator: loc.into(),
            turn,
            text: body,
        });
        if *used >= TEXT_LIMIT {
            return;
        }
    }
}
fn packet(
    item: &FrozenItem,
    kind: LabelKind,
    candidates: Vec<CandidateLabel>,
) -> Result<ChoicePacket> {
    let p = ChoicePacket {
        schema: SCHEMA,
        source: item.source.clone(),
        kind,
        candidates,
        locator: item.locator.clone(),
    };
    p.validate()?;
    Ok(p)
}
fn fixed_packet(item: &FrozenItem, kind: LabelKind, values: &[String]) -> Result<ChoicePacket> {
    packet(
        item,
        kind,
        values
            .iter()
            .map(|v| CandidateLabel {
                id: candidate_id(kind, v),
                value: v.clone(),
                locator: item.locator.clone(),
            })
            .collect(),
    )
}
/// Fingerprint the exact admitted file without copying raw source/secret-bearing records.
fn source_fingerprint(source: &Path) -> Result<(u64, String)> {
    if !fs::symlink_metadata(source).at(source)?.is_file() {
        return Err(failed("source_not_regular"));
    }
    let mut input = fs::File::open(source).at(source)?;
    let mut digest = Sha256::new();
    let mut total = 0;
    let mut buf = [0u8; 65536];
    loop {
        let n = input.read(&mut buf).at(source)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > SOURCE_LIMIT {
            return Err(failed("source_byte_limit"));
        }
        digest.update(&buf[..n]);
    }
    Ok((total, format!("{:x}", digest.finalize())))
}

fn read_item(
    row: &PoolRow,
    session: bool,
    source_root: &Path,
    after_fingerprint: &mut dyn FnMut(&Path),
) -> Result<FrozenItem> {
    let path = row.locator["path"].as_str().ok_or_else(invalid)?;
    let original = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        source_root.join(path)
    };
    let canonical = original.canonicalize().at(&original)?;
    if !canonical.starts_with(source_root.canonicalize().at(source_root)?) || canonical != original
    {
        return Err(failed("unsafe_source_path"));
    }
    let (bytes, source_sha256) = source_fingerprint(&original)?;
    after_fingerprint(&original);
    let captured = (|| -> Result<(String, String, Vec<RenderedSpan>)> {
        if session {
            let id = row.locator["session_id"]
                .as_str()
                .ok_or_else(invalid)?
                .to_owned();
            let start = u32::try_from(row.locator["turn_start"].as_u64().ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
            let end = u32::try_from(row.locator["turn_end"].as_u64().ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
            Ok((
                id.clone(),
                canonical_locator(path, Some((start, end))),
                native::read(&original, &id, start, end)?,
            ))
        } else {
            let mut body = Vec::new();
            fs::File::open(&original)
                .at(&original)?
                .take(TEXT_LIMIT as u64)
                .read_to_end(&mut body)
                .at(&original)?;
            let body = match std::str::from_utf8(&body) {
                Ok(s) => s,
                Err(e) if e.error_len().is_none() => std::str::from_utf8(&body[..e.valid_up_to()])
                    .map_err(|_| failed("source_utf8_invalid"))?,
                Err(_) => return Err(failed("source_utf8_invalid")),
            };
            let masked = source_readers::mask(body);
            let mut spans = Vec::new();
            let mut used = 0;
            for (n, line) in masked.lines().enumerate() {
                add_spans(
                    &mut spans,
                    &mut used,
                    &format!("{path}:line:{}", n + 1),
                    None,
                    line,
                );
            }
            Ok((
                format!("admitted:{path}"),
                canonical_locator(path, None),
                spans,
            ))
        }
    })();
    if source_fingerprint(&original)? != (bytes, source_sha256.clone()) {
        return Err(failed("source_changed_during_extract"));
    }
    let (source_id, locator, spans) = captured?;
    let rendered = render(&spans);
    if spans.is_empty() || rendered.len() > TEXT_LIMIT {
        return Err(failed("source_span_empty_or_over_budget"));
    }
    Ok(FrozenItem {
        id: row.id.clone(),
        path: path.into(),
        bytes,
        source: SourceIdentity {
            id: source_id,
            generation: format!("sha256:{source_sha256}"),
        },
        source_sha256,
        locator,
        spans,
        rendered_sha256: hash(rendered.as_bytes()),
        rendered,
        packets: Vec::new(),
    })
}

/// Explicit checkpoint extraction. The CLI fixes private_root to his private directory.
/// Pool membership, split and validator bytes are verified before any source file is opened.
#[derive(Debug, Serialize)]
pub struct ItemFailure {
    pub id: String,
    pub class: String,
}
pub fn extract(
    pools: &Path,
    validation: &Path,
    source_root: &Path,
    private_root: &Path,
    out: &Path,
) -> Result<Receipt> {
    extract_with_report(pools, validation, source_root, private_root, out, |_| {})
}
/// Reports only frozen pool IDs and static classes, continuing after each item failure.
pub fn extract_with_report(
    pools: &Path,
    validation: &Path,
    source_root: &Path,
    private_root: &Path,
    out: &Path,
    mut report: impl FnMut(ItemFailure),
) -> Result<Receipt> {
    let freeze: Value = read_json(&pools.join("POOL_FREEZE.json"))?;
    let hashes = freeze["hashes"]
        .as_object()
        .ok_or_else(|| failed("freeze_schema_invalid"))?;
    let mut input_hashes = BTreeMap::new();
    for (name, h) in hashes {
        if name.contains('/') || name.contains('\\') {
            return Err(failed("unsafe_pool_filename"));
        }
        let actual = hash(&fs::read(pools.join(name)).at(pools.join(name))?);
        if h.as_str() != Some(&actual) {
            return Err(failed("pool_hash_mismatch"));
        }
        input_hashes.insert(name.clone(), actual);
    }
    let validation_bytes = fs::read(validation).at(validation)?;
    if freeze["policy_validation"]["sha256"].as_str() != Some(&hash(&validation_bytes)) {
        return Err(failed("validation_hash_mismatch"));
    }
    input_hashes.insert("L03_validation".into(), hash(&validation_bytes));
    let valid: Validation = serde_json::from_slice(&validation_bytes)
        .map_err(|_| failed("validation_schema_invalid"))?;
    if valid.input_sha256
        != *input_hashes
            .get("listed-records.json")
            .ok_or_else(|| failed("freeze_schema_invalid"))?
    {
        return Err(failed("validation_pool_hash_mismatch"));
    }
    let sessions: Vec<PoolRow> = read_json(&pools.join("sessions.json"))?;
    let files: Vec<PoolRow> = read_json(&pools.join("listed-records.json"))?;

    let by_id: BTreeMap<_, _> = valid.records.iter().map(|v| (v.id.as_str(), v)).collect();
    if by_id.len() != files.len() || valid.records.len() != files.len() {
        return Err(failed("validation_record_mismatch"));
    }
    let mut seen = BTreeSet::new();
    for row in sessions.iter().chain(&files) {
        if !seen.insert(&row.id)
            || row.id.contains('/')
            || row.id.contains('\\')
            || row.id == "."
            || row.id == ".."
        {
            return Err(invalid());
        }
    }
    private_dir(out, private_root)?;
    let mut items = Vec::new();
    let mut excluded_ids = Vec::new();
    let mut failed_items = 0;
    for (session, rows) in [(true, &sessions), (false, &files)] {
        for row in rows {
            let result = (|| -> Result<Option<FrozenItem>> {
                if !session {
                    let v = by_id
                        .get(row.id.as_str())
                        .ok_or_else(|| failed("validation_record_mismatch"))?;
                    if v.locator != row.locator {
                        return Err(failed("validation_record_mismatch"));
                    }
                    match v.eligibility.as_str() {
                        "excluded" => {
                            excluded_ids.push(row.id.clone());
                            return Ok(None);
                        }
                        "list-only" => {}
                        _ => return Err(failed("validation_record_mismatch")),
                    }
                }
                read_item(row, session, source_root, &mut |_| {}).map(Some)
            })();
            match result {
                Ok(Some(item)) => items.push(item),
                Ok(None) => {}
                Err(error) => {
                    failed_items += 1;
                    report(ItemFailure {
                        id: row.id.clone(),
                        class: error_code(&error).into(),
                    });
                }
            }
        }
    }
    if failed_items > 0 {
        return Err(failed("extract_items_failed"));
    }
    let bundle = Bundle {
        schema: FORMAT.into(),
        input_hashes,
        excluded_ids,
        items,
    };
    let bytes = serde_json::to_vec(&bundle)?;
    let receipt = Receipt {
        schema: FORMAT.into(),
        items: bundle.items.len(),
        packets: bundle.items.iter().map(|i| i.packets.len()).sum(),
        sha256: hash(&bytes),
        bundle_sha256: None,
    };
    let stage = out.with_file_name(format!(".l05-extract-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&stage)
        .at(&stage)?;
    let published = (|| -> Result<()> {
        let spans_dir = stage.join("spans");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&spans_dir)
            .at(&spans_dir)?;
        for item in &bundle.items {
            write_new(
                &spans_dir.join(format!("{}.txt", item.id)),
                item.rendered.as_bytes(),
            )?;
        }
        let identities:Vec<_>=bundle.items.iter().map(|i|serde_json::json!({"id":i.id,"source":i.source,"locator":i.locator,"rendered_sha256":i.rendered_sha256})).collect();
        write_new(
            &stage.join("identity.json"),
            &serde_json::to_vec(&identities)?,
        )?;
        write_new(&stage.join("extraction.json"), &bytes)?;
        write_new(
            &stage.join("EXTRACT_RECEIPT.json"),
            &serde_json::to_vec(&receipt)?,
        )?;
        if out.exists() {
            return Err(failed("output_exists"));
        }
        fs::rename(&stage, out).at(out)?;
        Ok(())
    })();
    if published.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    published?;

    Ok(receipt)
}

/// Inference loads only the assembled immutable bundle; it never reopens live sources.
pub fn load_bundle(path: &Path, expected_hash: &str) -> Result<Bundle> {
    load(path, expected_hash, true)
}
fn load(path: &Path, expected_hash: &str, assembled: bool) -> Result<Bundle> {
    let bytes = fs::read(path).at(path)?;
    if hash(&bytes) != expected_hash {
        return Err(failed("bundle_hash_mismatch"));
    }
    let b: Bundle = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if b.schema != FORMAT {
        return Err(failed("bundle_schema_mismatch"));
    }
    let mut ids = BTreeSet::new();
    for i in &b.items {
        if !ids.insert(i.id.clone())
            || i.rendered != render(&i.spans)
            || i.rendered_sha256 != hash(i.rendered.as_bytes())
            || i.rendered.len() > TEXT_LIMIT
            || i.source.generation != format!("sha256:{}", i.source_sha256)
            || i.locator.is_empty()
            || i.packets.is_empty() == assembled
        {
            return Err(invalid());
        }
        let mut kinds = BTreeSet::new();
        for p in &i.packets {
            if p.source != i.source || p.locator != i.locator || !kinds.insert(kind_name(p.kind)) {
                return Err(invalid());
            }
            p.validate()?;
        }
    }
    Ok(b)
}
/// Baselines use exactly the frozen rendered input which the model must also consume.
pub fn frozen_rules(b: &Bundle) -> Result<Vec<PredictionExport>> {
    b.items
        .iter()
        .flat_map(|i| i.packets.iter().map(move |p| (i, p)))
        .map(|(i, p)| export_prediction(p, &rule(p, &i.rendered, &i.path, i.bytes)?))
        .collect()
}
/// Text-free freeze receipt. This command never accepts or opens a label file.
#[derive(Serialize, Deserialize)]
pub struct RulesReceipt {
    pub schema: String,
    pub bundle_sha256: String,
    pub rule_version: String,
    pub executable_sha256: String,
    pub records: usize,
    pub predictions_sha256: String,
    pub frozen_unix_seconds: u64,
}
/// Freeze the baseline from the exact same immutable bundle loader inference uses.
/// No live source, labeller input, private packet file or public label export is read.
pub fn freeze_rules(
    bundle_path: &Path,
    bundle_sha256: &str,
    expected_records: usize,
    out: &Path,
) -> Result<RulesReceipt> {
    let bundle = load_bundle(bundle_path, bundle_sha256)?;
    let predictions = frozen_rules(&bundle)?;
    if predictions.len() != expected_records {
        return Err(failed("prediction_count_mismatch"));
    }
    let bytes = serde_json::to_vec(&predictions)?;
    let executable = std::env::current_exe().map_err(|source| Error::Io {
        path: PathBuf::from("checkpoint-executable"),
        source,
    })?;
    let receipt = RulesReceipt {
        schema: "lorengine.rule-prediction-freeze/v1".into(),
        bundle_sha256: bundle_sha256.into(),
        rule_version: RULE_VERSION.into(),
        executable_sha256: hash(&fs::read(&executable).at(&executable)?),
        records: predictions.len(),
        predictions_sha256: hash(&bytes),
        frozen_unix_seconds: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| invalid())?
            .as_secs(),
    };
    if out.exists() {
        return Err(failed("output_exists"));
    }
    let stage = out.with_file_name(format!(".l05-rules-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&stage)
        .at(&stage)?;
    let published = (|| -> Result<()> {
        write_new(&stage.join("predictions.json"), &bytes)?;
        write_new(&stage.join("FREEZE.json"), &serde_json::to_vec(&receipt)?)?;
        if out.exists() {
            return Err(failed("output_exists"));
        }
        fs::rename(&stage, out).at(out)?;
        Ok(())
    })();
    if published.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    published?;
    Ok(receipt)
}

/// The chair supplies literal candidates/choices; code alone supplies identities and hashes.
/// Labels and packets are assembled once against the frozen extraction, never live sources.
pub fn assemble(pools: &Path, private: &Path, input: &Path, labels_out: &Path) -> Result<Receipt> {
    let receipt: Receipt = read_json(&private.join("EXTRACT_RECEIPT.json"))?;
    let mut b = load(&private.join("extraction.json"), &receipt.sha256, false)?;
    for (name, h) in &b.input_hashes {
        if name == "L03_validation" {
            continue;
        }
        if name.contains('/')
            || name.contains('\\')
            || hash(&fs::read(pools.join(name)).at(pools.join(name))?) != *h
        {
            return Err(invalid());
        }
    }
    let projects: Vec<String> = read_json(&pools.join("known-projects.json"))?;
    let human: HumanInput = read_json(input)?;
    if human.labeller_id.is_empty() {
        return Err(invalid());
    }
    let mut sessions = BTreeMap::new();
    let mut files = BTreeMap::new();
    for row in &human.sessions {
        if sessions.insert(row.id.as_str(), row).is_some() {
            return Err(failed("duplicate_label_id"));
        }
    }
    for row in &human.files {
        if files.insert(row.id.as_str(), row).is_some() {
            return Err(failed("duplicate_label_id"));
        }
    }
    let mut exports = Vec::new();
    let mut packets = Vec::new();
    for item in &mut b.items {
        let mut selections = Vec::new();
        if item.source.id.starts_with("claude:") || item.source.id.starts_with("codex:") {
            let row = sessions
                .remove(item.id.as_str())
                .ok_or_else(|| failed("missing_label_id"))?;
            let mut candidates = Vec::new();
            for c in &row.subject.candidates {
                if !item.spans.iter().any(|s| {
                    s.locator == c.locator && !c.value.is_empty() && s.text.contains(&c.value)
                }) {
                    return Err(failed("subject_candidate_not_literal"));
                }
                candidates.push(CandidateLabel {
                    id: candidate_id(LabelKind::Subject, &c.value),
                    value: c.value.clone(),
                    locator: c.locator.clone(),
                });
            }
            let subject = packet(item, LabelKind::Subject, candidates)?;
            let project = fixed_packet(item, LabelKind::Project, &projects)?;
            let substantive = fixed_packet(
                item,
                LabelKind::Substantive,
                &["substantive".into(), "chatter".into()],
            )?;
            selections.push(row.subject.selected.selection(&subject)?);
            selections.push(
                row.project
                    .selected
                    .selection(&project)
                    .map_err(|_| failed("project_selection_invalid"))?,
            );
            let sub = row.substantive.selected.selection(&substantive)?;
            if matches!(sub, Selection::Other | Selection::Unknown) {
                return Err(invalid());
            }
            selections.push(sub);
            item.packets = vec![subject, project, substantive];
        } else {
            let row = files
                .remove(item.id.as_str())
                .ok_or_else(|| failed("missing_label_id"))?;
            let admission = fixed_packet(
                item,
                LabelKind::AdmissionRecommendation,
                &["embed".into(), "skip".into()],
            )?;
            let selected = row.selected.selection(&admission)?;
            if matches!(selected, Selection::Other | Selection::Unknown) {
                return Err(invalid());
            }
            selections.push(selected);
            item.packets = vec![admission];
        }
        for (p, selected) in item.packets.iter().zip(selections) {
            exports.push(export_labeller(p, selected, &human.labeller_id)?);
            packets.push(p.clone());
        }
    }
    if !sessions.is_empty() || !files.is_empty() {
        return Err(failed("extra_label_id"));
    }
    // Recheck human-visible span files against the canonical extraction. No silent edits.
    for item in &b.items {
        if fs::read(private.join("spans").join(format!("{}.txt", item.id)))
            .at(private)?
            .as_slice()
            != item.rendered.as_bytes()
        {
            return Err(failed("span_bytes_mismatch"));
        }
    }
    let bytes = serde_json::to_vec(&exports)?;
    let bundle_bytes = serde_json::to_vec(&b)?;
    let receipt = Receipt {
        schema: "lorengine.checkpoint-labels/v1".into(),
        items: b.items.len(),
        packets: exports.len(),
        sha256: hash(&bytes),
        bundle_sha256: Some(hash(&bundle_bytes)),
    };
    let manifest = serde_json::json!({"schema":"lorengine.label-freeze/v1","labels_sha256":receipt.sha256,"bundle_sha256":receipt.bundle_sha256,"packets_sha256":hash(&serde_json::to_vec(&packets)?),"input_sha256":hash(&fs::read(input).at(input)?),"labeller_id":human.labeller_id,"unix_seconds":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|_|invalid())?.as_secs(),"items":receipt.items,"labels":receipt.packets});
    if labels_out.exists() {
        return Err(failed("output_exists"));
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(labels_out)
        .at(labels_out)?;
    write_new(
        &private.join("packets.json"),
        &serde_json::to_vec(&packets)?,
    )?;
    write_new(&private.join("bundle.json"), &bundle_bytes)?;
    write_new(
        &private.join("ASSEMBLE_RECEIPT.json"),
        &serde_json::to_vec(&receipt)?,
    )?;
    write_new(&labels_out.join("labels.json"), &bytes)?;
    write_new(
        &labels_out.join("FREEZE.json"),
        &serde_json::to_vec(&manifest)?,
    )?;
    Ok(receipt)
}

#[cfg(test)]
mod tests;
