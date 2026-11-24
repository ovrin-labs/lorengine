//! Language-aware, deterministic source chunking.

pub mod code_terms;
mod records;

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::corpus::classify;
use crate::error::{Error, IoContext, Result};
use crate::types::{Chunk, ChunkType, CorpusKind, FileRecord, Language};

const MAX_CHUNK_CHARS: usize = 4_000;
const OVERLAP_CHARS: usize = 400;
const CHAT_MAX_CHUNK_CHARS: usize = 6_000;
const CHAT_OVERLAP_CHARS: usize = 600;

#[derive(Debug, Clone)]
struct Region {
    start_line: usize,
    end_line: usize,
    symbol: Option<String>,
    headers: Vec<String>,
}

/// Chunk a single admitted file and return its file record.
pub fn chunk_file(
    absolute: &Path,
    project_root: &Path,
    corpus: CorpusKind,
) -> Result<(FileRecord, Vec<Chunk>)> {
    let before = fs::metadata(absolute).at(absolute)?;
    let bytes = fs::read(absolute).at(absolute)?;
    if bytes.contains(&0) {
        return Err(Error::InvalidInput(format!(
            "binary NUL byte in {}",
            absolute.display()
        )));
    }
    let content = String::from_utf8(bytes.clone())
        .map_err(|_| Error::InvalidInput(format!("non-UTF-8 text file {}", absolute.display())))?;
    let relative = absolute
        .strip_prefix(project_root)
        .map_err(|_| Error::PathOutsideRoot(absolute.to_path_buf()))?;
    let file_path = relative.to_string_lossy().replace('\\', "/");
    let (mut chunk_type, mut language) = classify(absolute, corpus);
    // A script with no extension is code in the language its interpreter line names.
    if corpus != CorpusKind::Conversation && absolute.extension().is_none() {
        if let Some(script) = code_terms::script_language(&content) {
            chunk_type = ChunkType::Code;
            language = Some(script);
        }
    }
    let metadata = fs::metadata(absolute).at(absolute)?;
    let modified_at_unix_ms = metadata
        .modified()
        .ok()
        .and_then(system_time_to_millis)
        .unwrap_or_default();
    let indexed_at_unix_ms = now_unix_ms();

    if before.len() != metadata.len()
        || before.modified().ok() != metadata.modified().ok()
        || bytes.len() as u64 != metadata.len()
        || fs::read(absolute).at(absolute)? != bytes
    {
        return Err(Error::InvalidInput(format!(
            "source changed during read: {}",
            absolute.display()
        )));
    }
    let admitted_hash = blake3::hash(&bytes).to_hex().to_string();
    if corpus == CorpusKind::Conversation
        && matches!(
            absolute.extension().and_then(|s| s.to_str()),
            Some("json" | "jsonl")
        )
    {
        let native = absolute.extension().and_then(|s| s.to_str()) == Some("jsonl");
        let mut records = if native {
            records::parse_native(&content, &file_path, &admitted_hash)?
        } else {
            records::parse(&content, &file_path, &admitted_hash)?
        };
        if native {
            let manifest_path = absolute
                .parent()
                .unwrap_or(project_root)
                .join("manifest.json");
            if manifest_path.is_file() {
                if fs::metadata(&manifest_path).at(&manifest_path)?.len() > 131072 {
                    return Err(Error::InvalidInput(
                        "native custody manifest exceeds 128 KiB".into(),
                    ));
                }
                let manifest_bytes = fs::read(&manifest_path).at(&manifest_path)?;
                if manifest_bytes.len() > 131072 {
                    return Err(Error::InvalidInput(
                        "native custody manifest changed beyond bound".into(),
                    ));
                }
                let manifest: serde_json::Value =
                    serde_json::from_slice(&manifest_bytes).map_err(|e| {
                        Error::InvalidInput(format!("malformed native custody manifest: {e}"))
                    })?;
                records::apply_custody(
                    &mut records,
                    &manifest,
                    absolute
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default(),
                    bytes.len(),
                    content.lines().count(),
                )?;
            }
        }
        let mut chunks = Vec::new();
        for record in records {
            for (part, piece) in
                split_oversized(&record.text, CHAT_MAX_CHUNK_CHARS, CHAT_OVERLAP_CHARS)
                    .into_iter()
                    .enumerate()
            {
                let text_byte_start = piece.start;
                let text_byte_end = piece.start + piece.text.len();
                let mut chunk = build_chunk(
                    &file_path,
                    corpus,
                    if record.reference.source_kind == crate::types::SourceKind::Voxtype {
                        ChunkType::Voice
                    } else {
                        ChunkType::Conversation
                    },
                    None,
                    None,
                    Vec::new(),
                    piece.text,
                    if native {
                        record
                            .reference
                            .annotations
                            .get("admitted_line")
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(record.reference.locator.line_start.unwrap_or(1))
                    } else {
                        1
                    },
                    if native {
                        record
                            .reference
                            .annotations
                            .get("admitted_line")
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(record.reference.locator.line_end.unwrap_or(1))
                    } else {
                        content.lines().count().max(1) as u32
                    },
                    modified_at_unix_ms,
                    indexed_at_unix_ms,
                );
                // Chunk line ranges refer to the admitted JSON envelope; source locators
                // refer to the native record when supplied. JSON pointer disambiguates.
                chunk.session_id = record.reference.locator.session_id.clone();
                chunk.source_reference = Some(record.reference.clone());
                chunk
                    .metadata
                    .insert("record_part".into(), part.to_string());
                chunk.metadata.insert(
                    "record_text_byte_range_half_open".into(),
                    format!("{text_byte_start}..{text_byte_end}"),
                );
                if let Some(existing) = chunks.iter_mut().find(|c: &&mut Chunk| c.id == chunk.id) {
                    let reference = existing
                        .source_reference
                        .as_mut()
                        .expect("record reference");
                    if reference.source_id != record.reference.source_id
                        || reference.locator != record.reference.locator
                    {
                        return Err(Error::InvalidInput(format!("distinct record locators collide under frozen chunk identity in {file_path}; original-owner identity revision required")));
                    }
                    let first_pointer = reference.annotations["admitted_json_pointer"].clone();
                    let key = "admitted_duplicate_json_pointers".to_owned();
                    let pointers = reference.annotations.entry(key).or_insert(first_pointer);
                    if !pointers.split(',').any(|p| p == record.pointer) {
                        pointers.push(',');
                        pointers.push_str(&record.pointer);
                    }
                } else {
                    chunks.push(chunk);
                }
            }
        }
        return Ok((
            FileRecord {
                path: file_path,
                size_bytes: bytes.len() as u64,
                modified_at_unix_ms,
                content_hash: admitted_hash,
                chunk_ids: chunks.iter().map(|c| c.id.clone()).collect(),
                corpus,
            },
            chunks,
        ));
    }
    let lines = split_lines_preserving_empty(&content);
    let regions = regions_for(&lines, chunk_type, language.as_ref());
    let mut chunks = Vec::new();
    for region in regions {
        let start = region.start_line.saturating_sub(1);
        let end = region.end_line.min(lines.len());
        if start >= end {
            continue;
        }
        let body = lines[start..end].join("\n");
        if body.trim().is_empty() {
            continue;
        }
        for piece in split_oversized(
            &body,
            if corpus == CorpusKind::Conversation {
                CHAT_MAX_CHUNK_CHARS
            } else {
                MAX_CHUNK_CHARS
            },
            if corpus == CorpusKind::Conversation {
                CHAT_OVERLAP_CHARS
            } else {
                OVERLAP_CHARS
            },
        ) {
            let line_offset = body[..piece.start]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count();
            let line_count = piece.text.lines().count().max(1);
            let line_start = region.start_line + line_offset;
            let line_end = line_start + line_count.saturating_sub(1);
            chunks.push(build_chunk(
                &file_path,
                corpus,
                chunk_type,
                language.clone(),
                region.symbol.clone(),
                region.headers.clone(),
                piece.text,
                line_start as u32,
                line_end.max(line_start) as u32,
                modified_at_unix_ms,
                indexed_at_unix_ms,
            ));
        }
    }

    for chunk in &mut chunks {
        chunk.source_reference = Some(crate::types::SourceReference {
            schema_version: crate::types::STANDALONE_SCHEMA_VERSION,
            source_id: format!("admitted:{}", admitted_hash),
            source_kind: if corpus == CorpusKind::Conversation {
                crate::types::SourceKind::NativeChat
            } else if chunk_type == ChunkType::Code {
                crate::types::SourceKind::Project
            } else {
                crate::types::SourceKind::Document
            },
            admitted_path: file_path.clone(),
            admitted_blake3: admitted_hash.clone(),
            original_path: None,
            original_blake3: None,
            locator: crate::types::SourceLocator {
                line_start: Some(chunk.line_start),
                line_end: Some(chunk.line_end),
                ..Default::default()
            },
            standing: crate::types::SourceStanding::Unknown,
            authority: crate::types::AuthorityStanding::Unknown,
            supersedes: Vec::new(),
            annotations: Default::default(),
        });
    }
    let content_hash = admitted_hash;
    let record = FileRecord {
        path: file_path,
        size_bytes: metadata.len(),
        modified_at_unix_ms,
        content_hash,
        chunk_ids: chunks.iter().map(|chunk| chunk.id.clone()).collect(),
        corpus,
    };
    Ok((record, chunks))
}

fn regions_for(
    lines: &[String],
    chunk_type: ChunkType,
    language: Option<&Language>,
) -> Vec<Region> {
    if matches!(chunk_type, ChunkType::Conversation | ChunkType::Voice) {
        return conversation_regions(lines);
    }
    match language {
        Some(Language::Python) => python_regions(lines),
        Some(Language::Rust) => brace_language_regions(lines, BraceLanguage::Rust),
        Some(Language::Zig) => brace_language_regions(lines, BraceLanguage::Zig),
        Some(Language::Markdown) => markdown_regions(lines),
        _ if chunk_type == ChunkType::Document => markdown_or_generic_regions(lines),
        _ => generic_regions(lines, 120),
    }
}

fn python_regions(lines: &[String]) -> Vec<Region> {
    let mut starts = Vec::new();
    let mut decorator_start: Option<usize> = None;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let indentation = line.len().saturating_sub(trimmed.len());
        if indentation == 0 && trimmed.starts_with('@') {
            decorator_start.get_or_insert(index);
            continue;
        }
        let declaration = if indentation == 0 {
            ["def ", "async def ", "class "]
                .iter()
                .find(|prefix| trimmed.starts_with(**prefix))
        } else {
            None
        };
        if let Some(prefix) = declaration {
            let start = decorator_start.take().unwrap_or(index);
            let name = extract_identifier(&trimmed[prefix.len()..]);
            starts.push((start, name));
        } else if !trimmed.is_empty() && !trimmed.starts_with('#') {
            decorator_start = None;
        }
    }
    regions_from_starts(lines, starts)
}

#[derive(Debug, Clone, Copy)]
enum BraceLanguage {
    Rust,
    Zig,
}

fn brace_language_regions(lines: &[String], language: BraceLanguage) -> Vec<Region> {
    let mut starts = Vec::new();
    let mut depth = 0_i32;
    let mut attribute_start: Option<usize> = None;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if depth == 0 && is_attribute(trimmed, language) {
            attribute_start.get_or_insert(index);
        }
        if depth == 0 {
            if let Some(name) = declaration_name(trimmed, language) {
                starts.push((attribute_start.take().unwrap_or(index), Some(name)));
            } else if !trimmed.is_empty() && !trimmed.starts_with("//") {
                attribute_start = None;
            }
        }
        depth += brace_delta(line);
        depth = depth.max(0);
    }
    regions_from_starts(lines, starts)
}

fn is_attribute(line: &str, language: BraceLanguage) -> bool {
    match language {
        BraceLanguage::Rust => {
            line.starts_with("#[") || line.starts_with("///") || line.starts_with("//!")
        }
        BraceLanguage::Zig => line.starts_with("///") || line.starts_with("//!"),
    }
}

fn declaration_name(line: &str, language: BraceLanguage) -> Option<String> {
    let normalized = line
        .strip_prefix("pub ")
        .or_else(|| line.strip_prefix("pub(crate) "))
        .unwrap_or(line);
    let prefixes: &[&str] = match language {
        BraceLanguage::Rust => &[
            "async fn ",
            "const fn ",
            "unsafe fn ",
            "fn ",
            "struct ",
            "enum ",
            "trait ",
            "impl ",
            "mod ",
            "type ",
            "const ",
            "static ",
        ],
        BraceLanguage::Zig => &["fn ", "const ", "var ", "test ", "comptime "],
    };
    for prefix in prefixes {
        if let Some(rest) = normalized.strip_prefix(prefix) {
            let name = if *prefix == "impl " {
                rest.split('{').next().unwrap_or(rest).trim().to_owned()
            } else if *prefix == "test " {
                rest.trim_matches('"')
                    .split('"')
                    .next()
                    .unwrap_or(rest)
                    .to_owned()
            } else {
                extract_identifier(rest).unwrap_or_else(|| prefix.trim().to_owned())
            };
            return Some(name);
        }
    }
    None
}

fn markdown_regions(lines: &[String]) -> Vec<Region> {
    let mut starts = Vec::new();
    let mut hierarchy: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let level = trimmed
            .chars()
            .take_while(|character| *character == '#')
            .count();
        if level == 0 || level > 6 || !trimmed[level..].starts_with(' ') {
            continue;
        }
        let heading = trimmed[level..].trim().to_owned();
        hierarchy.truncate(level.saturating_sub(1));
        hierarchy.push(heading.clone());
        starts.push((index, Some((heading, hierarchy.clone()))));
    }
    if starts.is_empty() {
        return generic_regions(lines, 100);
    }

    let mut regions = Vec::new();
    if starts[0].0 > 0 {
        regions.push(Region {
            start_line: 1,
            end_line: starts[0].0,
            symbol: None,
            headers: Vec::new(),
        });
    }
    for (position, (start, metadata)) in starts.iter().enumerate() {
        let end = starts
            .get(position + 1)
            .map_or(lines.len(), |(next, _)| *next);
        let (symbol, headers) = metadata
            .as_ref()
            .map(|(heading, headers)| (Some(heading.clone()), headers.clone()))
            .unwrap_or_default();
        regions.push(Region {
            start_line: start + 1,
            end_line: end,
            symbol,
            headers,
        });
    }
    regions
}

fn markdown_or_generic_regions(lines: &[String]) -> Vec<Region> {
    if lines.iter().any(|line| line.trim_start().starts_with("# ")) {
        markdown_regions(lines)
    } else {
        generic_regions(lines, 100)
    }
}

fn conversation_regions(lines: &[String]) -> Vec<Region> {
    let mut starts = vec![0_usize];
    for (index, line) in lines.iter().enumerate().skip(1) {
        let trimmed = line.trim();
        if trimmed.starts_with("User:")
            || trimmed.starts_with("Assistant:")
            || trimmed.starts_with("Human:")
            || trimmed.starts_with("## Turn ")
            || trimmed.starts_with("### User")
            || trimmed.starts_with("### Assistant")
        {
            starts.push(index);
        }
    }
    starts.sort_unstable();
    starts.dedup();
    let starts = starts.into_iter().map(|start| (start, None)).collect();
    regions_from_starts(lines, starts)
}

fn generic_regions(lines: &[String], lines_per_region: usize) -> Vec<Region> {
    if lines.is_empty() {
        return Vec::new();
    }
    (0..lines.len())
        .step_by(lines_per_region)
        .map(|start| Region {
            start_line: start + 1,
            end_line: (start + lines_per_region).min(lines.len()),
            symbol: None,
            headers: Vec::new(),
        })
        .collect()
}

fn regions_from_starts(lines: &[String], mut starts: Vec<(usize, Option<String>)>) -> Vec<Region> {
    if starts.is_empty() {
        return generic_regions(lines, 120);
    }
    starts.sort_by_key(|(start, _)| *start);
    starts.dedup_by_key(|(start, _)| *start);
    let mut regions = Vec::new();
    if starts[0].0 > 0 {
        regions.push(Region {
            start_line: 1,
            end_line: starts[0].0,
            symbol: None,
            headers: Vec::new(),
        });
    }
    for (position, (start, symbol)) in starts.iter().enumerate() {
        let end = starts
            .get(position + 1)
            .map_or(lines.len(), |(next, _)| *next);
        regions.push(Region {
            start_line: start + 1,
            end_line: end,
            symbol: symbol.clone(),
            headers: Vec::new(),
        });
    }
    regions
}

#[allow(clippy::too_many_arguments)]
fn build_chunk(
    file_path: &str,
    corpus: CorpusKind,
    chunk_type: ChunkType,
    language: Option<Language>,
    symbol: Option<String>,
    section_headers: Vec<String>,
    content: String,
    line_start: u32,
    line_end: u32,
    modified_at_unix_ms: i64,
    indexed_at_unix_ms: i64,
) -> Chunk {
    let content_hash = blake3::hash(content.as_bytes()).to_hex().to_string();
    let identity = format!("{file_path}\0{line_start}\0{line_end}\0{content_hash}");
    let id = blake3::hash(identity.as_bytes()).to_hex().to_string();
    let session_id = if corpus == CorpusKind::Conversation {
        Some(
            Path::new(file_path)
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("conversation")
                .to_owned(),
        )
    } else {
        None
    };
    Chunk {
        id,
        content_hash,
        file_path: file_path.to_owned(),
        corpus,
        chunk_type,
        language,
        symbol,
        section_headers,
        content,
        line_start,
        line_end,
        modified_at_unix_ms,
        indexed_at_unix_ms,
        session_id,
        turn_start: None,
        turn_end: None,
        metadata: Default::default(),
        source_reference: None,
    }
}

#[derive(Debug)]
struct Piece {
    start: usize,
    text: String,
}

fn split_oversized(content: &str, max_chars: usize, overlap_chars: usize) -> Vec<Piece> {
    if content.chars().count() <= max_chars {
        return vec![Piece {
            start: 0,
            text: content.to_owned(),
        }];
    }

    let mut pieces = Vec::new();
    let mut start = 0;
    while start < content.len() {
        let mut end = byte_index_at_char(content, start, max_chars).unwrap_or(content.len());
        if end < content.len() {
            if let Some(newline) = content[start..end].rfind('\n') {
                if newline > max_chars / 2 {
                    end = start + newline;
                }
            }
        }
        if end <= start {
            end = content.len();
        }
        pieces.push(Piece {
            start,
            text: content[start..end].to_owned(),
        });
        if end == content.len() {
            break;
        }
        let overlap_start = end.saturating_sub(overlap_chars);
        start = next_char_boundary(content, overlap_start);
        if start >= end {
            start = end;
        }
    }
    pieces
}

fn byte_index_at_char(content: &str, byte_start: usize, count: usize) -> Option<usize> {
    content[byte_start..]
        .char_indices()
        .nth(count)
        .map(|(offset, _)| byte_start + offset)
}

fn next_char_boundary(content: &str, mut index: usize) -> usize {
    while index < content.len() && !content.is_char_boundary(index) {
        index += 1;
    }
    index
}

fn extract_identifier(input: &str) -> Option<String> {
    let identifier = input
        .trim_start()
        .chars()
        .take_while(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | ':' | '<' | '>')
        })
        .collect::<String>();
    (!identifier.is_empty()).then_some(identifier)
}

fn brace_delta(line: &str) -> i32 {
    let mut delta = 0_i32;
    let mut in_string = false;
    let mut escaped = false;
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        if !in_string && character == '/' && chars.peek() == Some(&'/') {
            break;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' => delta += 1,
            '}' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn split_lines_preserving_empty(content: &str) -> Vec<String> {
    if content.is_empty() {
        return Vec::new();
    }
    content.split('\n').map(ToOwned::to_owned).collect()
}

fn system_time_to_millis(time: SystemTime) -> Option<i64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
}

fn now_unix_ms() -> i64 {
    system_time_to_millis(SystemTime::now()).unwrap_or_default()
}
