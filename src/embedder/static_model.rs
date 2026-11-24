//! A bounded, in-process static WordPiece embedding model. No runtime services.
use super::{Embedder, HashingEmbedder};
use crate::{
    error::{Error, IoContext, Result},
    types::{ModelState, ModelStatus, STANDALONE_SCHEMA_VERSION},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

fn invalid(message: &str) -> Error {
    Error::Embedding(message.into())
}

/// Loaded CPU model; all inference is synchronous on the caller's thread.
pub struct StaticEmbedder {
    dir: PathBuf,
    hash: String,
    recipe: String,
    model_id: String,
    dimension: usize,
    values: Vec<f32>,
    vocab: HashMap<String, usize>,
    continuation: HashMap<String, usize>,
    unknown: usize,
    lowercase: bool,
    normalize: bool,
    max_chars: usize,
    prefix: String,
}

impl StaticEmbedder {
    pub fn open(dir: impl AsRef<Path>, expected_blake3: Option<&str>) -> Result<Self> {
        let dir = dir.as_ref();
        let path = dir.join("model.safetensors");
        let mut file = fs::File::open(&path).at(&path)?;
        let mut length = [0; 8];
        file.read_exact(&mut length).at(&path)?;
        let length = u64::from_le_bytes(length);
        if length > 100_000_000 {
            return Err(invalid("safetensors header exceeds 100 MB"));
        }
        let file_len = file.metadata().at(&path)?.len();
        if length > file_len.saturating_sub(8) {
            return Err(invalid("truncated safetensors header"));
        }
        let mut header = vec![0; length as usize];
        file.read_exact(&mut header).at(&path)?;
        let mut hasher = blake3::Hasher::new();
        hasher.update(&length.to_le_bytes());
        hasher.update(&header);
        let header: Value = serde_json::from_slice(&header)?;
        let tensors = header
            .as_object()
            .ok_or_else(|| invalid("invalid tensor header"))?;
        if tensors
            .keys()
            .any(|k| k != "embeddings" && k != "__metadata__")
        {
            return Err(invalid("expected only embeddings tensor"));
        }
        let tensor = &header["embeddings"];
        let shape = tensor["shape"]
            .as_array()
            .ok_or_else(|| invalid("expected a 2-D embeddings tensor"))?;
        if shape.len() != 2 {
            return Err(invalid("expected a 2-D embeddings tensor"));
        }
        let rows = shape[0]
            .as_u64()
            .ok_or_else(|| invalid("invalid tensor shape"))?;
        let dimension = shape[1]
            .as_u64()
            .ok_or_else(|| invalid("invalid tensor shape"))?;
        if rows == 0 || dimension == 0 || dimension > 65_536 {
            return Err(invalid("invalid tensor shape"));
        }
        let width = match tensor["dtype"].as_str() {
            Some("F32") => 4,
            Some("F16") => 2,
            _ => return Err(invalid("unsupported tensor dtype")),
        };
        let size = rows
            .checked_mul(dimension)
            .and_then(|n| n.checked_mul(width))
            .ok_or_else(|| invalid("tensor shape overflow"))?;
        let offsets = tensor["data_offsets"]
            .as_array()
            .ok_or_else(|| invalid("invalid tensor offsets"))?;
        if offsets.len() != 2
            || offsets[0].as_u64() != Some(0)
            || offsets[1].as_u64() != Some(size)
            || file_len - 8 - length != size
            || size > 512_000_000
        {
            return Err(invalid(
                "tensor byte length disagrees with shape or exceeds 512 MB",
            ));
        }
        let tokenizer_path = dir.join("tokenizer.json");
        let config_path = dir.join("config.json");
        let tokenizer_bytes = fs::read(&tokenizer_path).at(&tokenizer_path)?;
        let config_bytes = fs::read(&config_path).at(&config_path)?;
        let tokenizer: Value = serde_json::from_slice(&tokenizer_bytes)?;
        let config: Value = serde_json::from_slice(&config_bytes)?;
        if tokenizer["model"]["type"] != "WordPiece" {
            return Err(invalid("expected WordPiece tokenizer"));
        }
        let entries = tokenizer["model"]["vocab"]
            .as_object()
            .ok_or_else(|| invalid("missing WordPiece vocabulary"))?;
        if entries.len() as u64 != rows {
            return Err(invalid("vocabulary size disagrees with tensor rows"));
        }
        let mut seen = vec![false; entries.len()];
        let mut vocab = HashMap::new();
        let mut continuation = HashMap::new();
        let prefix = tokenizer["model"]["continuing_subword_prefix"]
            .as_str()
            .unwrap_or("##");
        for (word, id) in entries {
            let id = id
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n < seen.len())
                .ok_or_else(|| invalid("vocabulary id outside tensor"))?;
            if seen[id] {
                return Err(invalid("duplicate vocabulary id"));
            }
            seen[id] = true;
            vocab.insert(word.clone(), id);
            if let Some(suffix) = word.strip_prefix(prefix) {
                continuation.insert(suffix.to_owned(), id);
            }
        }
        let unknown = *vocab
            .get(tokenizer["model"]["unk_token"].as_str().unwrap_or("[UNK]"))
            .ok_or_else(|| invalid("missing unknown token"))?;
        let mut bytes = vec![0; size as usize];
        file.read_exact(&mut bytes).at(&path)?;
        // Hash the exact bytes read, including the original header and length.
        hasher.update(&bytes);
        let hash = hasher.finalize().to_hex().to_string();
        if expected_blake3.is_some_and(|pin| !pin.eq_ignore_ascii_case(&hash)) {
            return Err(invalid(&format!(
                "static model blake3 mismatch: the file reads {hash}"
            )));
        }
        let values: Vec<f32> = bytes
            .chunks_exact(width as usize)
            .map(|b| {
                if width == 4 {
                    f32::from_le_bytes([b[0], b[1], b[2], b[3]])
                } else {
                    widen_half(u16::from_le_bytes([b[0], b[1]]))
                }
            })
            .collect();
        if values.iter().any(|n| !n.is_finite()) {
            return Err(invalid("non-finite tensor value"));
        }
        let recipe = blake3::hash(&[tokenizer_bytes, config_bytes].concat())
            .to_hex()
            .to_string();
        let lowercase = tokenizer["normalizer"]["lowercase"]
            .as_bool()
            .unwrap_or(false);
        Ok(Self {
            dir: dir.to_path_buf(),
            hash,
            recipe,
            model_id: config["model_id"]
                .as_str()
                .unwrap_or_else(|| dir.file_name().and_then(|n| n.to_str()).unwrap_or("model"))
                .into(),
            prefix: prefix.into(),
            dimension: dimension as usize,
            values,
            vocab,
            continuation,
            unknown,
            lowercase,
            normalize: config["normalize"].as_bool().unwrap_or(true),
            max_chars: tokenizer["model"]["max_input_chars_per_word"]
                .as_u64()
                .unwrap_or(100) as usize,
        })
    }

    /// Read only vocabulary entries which could occur in this query. The checkpoint
    /// supplies the same verified weights and tokenizer recipe as document embedding.
    pub fn open_prepared(connection: &rusqlite::Connection, text: &str) -> Result<Self> {
        let sql_error = |e: rusqlite::Error| Error::Storage(e.to_string());
        let config: String = connection
            .query_row(
                "SELECT config FROM query_model WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let c: Value = serde_json::from_str(&config)?;
        let dimension = c["dimension"]
            .as_u64()
            .ok_or_else(|| invalid("missing query dimensions"))? as usize;
        let lowercase = c["lowercase"].as_bool().unwrap_or(false);
        let text = if lowercase {
            text.to_lowercase()
        } else {
            text.to_owned()
        };
        let mut tokens = std::collections::BTreeSet::new();
        tokens.insert(
            c["unknown"]
                .as_str()
                .ok_or_else(|| invalid("missing unknown token"))?
                .to_owned(),
        );
        let mut start = 0;
        let mut words = Vec::new();
        for (offset, ch) in text.char_indices() {
            if ch.is_whitespace() || punctuation(ch) || chinese(ch) {
                words.push(&text[start..offset]);
                if !ch.is_whitespace() {
                    words.push(&text[offset..offset + ch.len_utf8()]);
                }
                start = offset + ch.len_utf8();
            }
        }
        words.push(&text[start..]);
        let max_chars = c["max_chars"].as_u64().unwrap_or(100) as usize;
        for word in words {
            if word.chars().count() > max_chars {
                continue;
            }
            let boundaries = word
                .char_indices()
                .map(|(n, _)| n)
                .chain(std::iter::once(word.len()))
                .collect::<Vec<_>>();
            for (i, begin) in boundaries
                .iter()
                .enumerate()
                .take(boundaries.len().saturating_sub(1))
            {
                for end in &boundaries[i + 1..] {
                    if *begin == 0 {
                        tokens.insert(word[*begin..*end].to_owned());
                    } else {
                        tokens.insert(format!(
                            "{}{}",
                            c["prefix"].as_str().unwrap_or("##"),
                            &word[*begin..*end]
                        ));
                    }
                }
            }
        }
        let mut values = Vec::new();
        let mut vocab = HashMap::new();
        let mut continuation = HashMap::new();
        let mut statement = connection
            .prepare("SELECT data FROM query_tokens WHERE token=?1")
            .map_err(sql_error)?;
        use rusqlite::OptionalExtension;
        for token in tokens {
            let bytes: Option<Vec<u8>> = statement
                .query_row([&token], |r| r.get(0))
                .optional()
                .map_err(sql_error)?;
            if let Some(bytes) = bytes {
                let vector = crate::light_store::decode_vector(&bytes, dimension, "f32-le-v1")?;
                let id = values.len() / dimension;
                values.extend(vector);
                vocab.insert(token.clone(), id);
                if let Some(suffix) = token.strip_prefix(c["prefix"].as_str().unwrap_or("##")) {
                    continuation.insert(suffix.to_owned(), id);
                }
            }
        }
        let unknown = *vocab
            .get(c["unknown"].as_str().unwrap_or("[UNK]"))
            .ok_or_else(|| invalid("missing query unknown row"))?;
        Ok(Self {
            dir: c["dir"].as_str().unwrap_or("").into(),
            hash: c["hash"].as_str().unwrap_or("").into(),
            recipe: c["recipe"].as_str().unwrap_or("").into(),
            model_id: c["model_id"].as_str().unwrap_or("").into(),
            prefix: c["prefix"].as_str().unwrap_or("##").into(),
            dimension,
            values,
            vocab,
            continuation,
            unknown,
            lowercase,
            normalize: c["normalize"].as_bool().unwrap_or(true),
            max_chars,
        })
    }

    fn piece(&self, word: &str, start: usize) -> Option<(usize, usize)> {
        let vocab = if start == 0 {
            &self.vocab
        } else {
            &self.continuation
        };
        for end in (start + 1..=word.len()).rev() {
            if word.is_char_boundary(end) {
                if let Some(id) = vocab.get(&word[start..end]) {
                    return Some((end, *id));
                }
            }
        }
        None
    }
    fn add(&self, id: usize, vector: &mut [f64]) {
        for (out, value) in vector
            .iter_mut()
            .zip(&self.values[id * self.dimension..(id + 1) * self.dimension])
        {
            *out += f64::from(*value);
        }
    }
    fn word(&self, word: &str, vector: &mut [f64], count: &mut usize) {
        if word.is_empty() {
            return;
        }
        let mut start = 0;
        let mut valid = word.chars().count() <= self.max_chars;
        while valid && start < word.len() {
            if let Some((end, _)) = self.piece(word, start) {
                start = end;
            } else {
                valid = false;
            }
        }
        if !valid {
            self.add(self.unknown, vector);
            *count += 1;
            return;
        }
        start = 0;
        while let Some((end, id)) = self.piece(word, start) {
            self.add(id, vector);
            *count += 1;
            start = end;
            if start == word.len() {
                break;
            }
        }
    }
    fn embed(&self, text: &str) -> Vec<f32> {
        let text = if self.lowercase {
            text.to_lowercase()
        } else {
            text.to_owned()
        };
        let mut vector = vec![0_f64; self.dimension];
        let mut count = 0;
        let mut start = 0;
        for (offset, c) in text.char_indices() {
            let split = c.is_whitespace() || punctuation(c) || chinese(c);
            if split {
                self.word(&text[start..offset], &mut vector, &mut count);
                if !c.is_whitespace() {
                    self.word(
                        &text[offset..offset + c.len_utf8()],
                        &mut vector,
                        &mut count,
                    );
                }
                start = offset + c.len_utf8();
            }
        }
        self.word(&text[start..], &mut vector, &mut count);
        if count == 0 {
            return HashingEmbedder::new(self.dimension, String::new()).embed_one("");
        }
        for value in &mut vector {
            *value /= count as f64;
        }
        if self.normalize {
            let norm = vector.iter().map(|v| v * v).sum::<f64>().sqrt();
            if norm > 0.0 {
                for value in &mut vector {
                    *value /= norm;
                }
            }
        }
        vector.into_iter().map(|v| v as f32).collect()
    }
}
fn punctuation(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(c as u32, 0x2000..=0x206f | 0x3000..=0x303f | 0xff01..=0xff0f | 0xff1a..=0xff20 | 0xff3b..=0xff40 | 0xff5b..=0xff65)
}
fn chinese(c: char) -> bool {
    matches!(c as u32, 0x4e00..=0x9fff | 0x3400..=0x4dbf | 0x20000..=0x2fa1f)
}
fn widen_half(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exp = (bits >> 10) & 31;
    let fraction = bits & 1023;
    match exp {
        0 => sign * f32::from(fraction) * 2_f32.powi(-24),
        31 => {
            if fraction == 0 {
                sign * f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => sign * (1.0 + f32::from(fraction) / 1024.0) * 2_f32.powi(i32::from(exp) - 15),
    }
}
impl Embedder for StaticEmbedder {
    fn prepare_query(&self, connection: &rusqlite::Connection) -> Result<()> {
        let sql_error = |e: rusqlite::Error| Error::Storage(e.to_string());
        connection.execute_batch("CREATE TABLE IF NOT EXISTS query_model(singleton INTEGER PRIMARY KEY, identity TEXT NOT NULL, config TEXT NOT NULL); CREATE TABLE IF NOT EXISTS query_tokens(token TEXT PRIMARY KEY, data BLOB NOT NULL);").map_err(sql_error)?;
        let prior: Option<String> = {
            use rusqlite::OptionalExtension;
            connection
                .query_row(
                    "SELECT identity FROM query_model WHERE singleton=1",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sql_error)?
        };
        if prior.as_deref() == Some(&self.identity()) {
            let prior_recipe: String = connection
                .query_row(
                    "SELECT json_extract(config,'$.recipe') FROM query_model WHERE singleton=1",
                    [],
                    |r| r.get(0),
                )
                .map_err(sql_error)?;
            if prior_recipe == self.recipe {
                return Ok(());
            }
        }
        let unknown = self
            .vocab
            .iter()
            .find(|(_, id)| **id == self.unknown)
            .map(|(t, _)| t)
            .ok_or_else(|| invalid("missing unknown token"))?;
        let config = serde_json::json!({"dimension":self.dimension,"lowercase":self.lowercase,"normalize":self.normalize,"max_chars":self.max_chars,"unknown":unknown,"prefix":self.prefix,"dir":self.dir,"hash":self.hash,"recipe":self.recipe,"model_id":self.model_id});
        let tx = connection.unchecked_transaction().map_err(sql_error)?;
        tx.execute("DELETE FROM query_tokens", [])
            .map_err(sql_error)?;
        {
            let mut insert = tx
                .prepare("INSERT INTO query_tokens VALUES(?1,?2)")
                .map_err(sql_error)?;
            for (token, id) in &self.vocab {
                let bytes = crate::light_store::encode_vector(
                    &self.values[id * self.dimension..(id + 1) * self.dimension],
                    self.dimension,
                )?;
                insert
                    .execute(rusqlite::params![token, bytes])
                    .map_err(sql_error)?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO query_model VALUES(1,?1,?2)",
            rusqlite::params![self.identity(), config.to_string()],
        )
        .map_err(sql_error)?;
        tx.commit().map_err(sql_error)
    }
    fn identity(&self) -> String {
        format!("static:{}@{}", self.model_id, self.hash)
    }
    fn dimensions(&self) -> usize {
        self.dimension
    }
    fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|s| self.embed(s)).collect())
    }
    fn status(&self) -> ModelStatus {
        ModelStatus {
            schema_version: STANDALONE_SCHEMA_VERSION,
            backend: "static".into(),
            identity: self.identity(),
            dimensions: self.dimension,
            state: ModelState::Ready,
            model_path: Some(self.dir.clone()),
            model_blake3: Some(self.hash.clone()),
            tool_path: None,
            tool_blake3: None,
            tokenizer_identity: Some(self.recipe.clone()),
            preprocessing_identity: Some("static-wordpiece-mean-v1".into()),
            reasons: vec![],
        }
    }
}
