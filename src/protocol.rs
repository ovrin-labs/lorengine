//! Length-prefixed MessagePack protocol shared by CLI and daemon.

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::types::QueryOptions;

/// Existing framing and request names remain version 1.
pub const PROTOCOL_VERSION: u32 = 1;

/// Supported daemon operations. String names preserve the inherited protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestType {
    Query,
    IndexDelta,
    Sync,
    Reindex,
    Status,
    ListIndexed,
    Health,
    GenerationInfo,
    Shutdown,
    PromptAugment,
    RefineQuery,
    Reembed,
    PruneGenerations,
    Plan,
    ActiveJob,
    JobStatus,
    CancelJob,
    PlanPrune,
    ApplyPrune,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestEnvelope {
    #[serde(rename = "type")]
    pub request_type: RequestType,
    #[serde(with = "serde_bytes")]
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub status: String,
    #[serde(with = "serde_bytes")]
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryRequest {
    pub query: String,
    #[serde(default)]
    pub options: QueryOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathRequest {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanRequest {
    pub operation: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub class: String,
    pub message: String,
}

/// Observe the current unique job identity without starting or replaying work.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveJobRequest {}

/// Observe one active or most recently finished process-local job.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobStatusRequest {
    pub job_id: String,
}

/// Explicit cancellation of one known job; no implicit replay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelJobRequest {
    pub job_id: String,
}

/// Apply only a revalidated generation-only plan after explicit operator action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyPruneRequest {
    pub plan: crate::types::GenerationPrunePlan,
}

/// Encode a typed request payload.
pub fn request<T: Serialize>(request_type: RequestType, payload: &T) -> Result<RequestEnvelope> {
    Ok(RequestEnvelope {
        request_type,
        payload: rmp_serde::to_vec_named(payload)?,
    })
}

/// Decode the inner payload of an envelope.
pub fn decode_payload<T: DeserializeOwned>(payload: &[u8]) -> Result<T> {
    rmp_serde::from_slice(payload).map_err(Into::into)
}

/// Build an ok response.
pub fn ok<T: Serialize>(value: &T) -> Result<ResponseEnvelope> {
    Ok(ResponseEnvelope {
        status: "ok".into(),
        payload: rmp_serde::to_vec_named(value)?,
    })
}

/// Build a sanitized error response.
pub fn error(value: &Error) -> Result<ResponseEnvelope> {
    let payload = ErrorResponse {
        class: value.public_class().into(),
        message: value.to_string(),
    };
    Ok(ResponseEnvelope {
        status: "error".into(),
        payload: rmp_serde::to_vec_named(&payload)?,
    })
}

/// Send one request to a daemon and decode its typed response.
pub fn call<T: Serialize, R: DeserializeOwned>(
    socket: &Path,
    request_type: RequestType,
    payload: &T,
    max_frame_bytes: u64,
    timeout: Duration,
) -> Result<R> {
    let mut stream = crate::transport::connect(socket).map_err(|source| Error::Io {
        path: socket.to_path_buf(),
        source,
    })?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|source| Error::Io {
            path: socket.to_path_buf(),
            source,
        })?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|source| Error::Io {
            path: socket.to_path_buf(),
            source,
        })?;
    let envelope = request(request_type, payload)?;
    write_frame(&mut stream, &envelope, max_frame_bytes)?;
    let response: ResponseEnvelope = read_frame(&mut stream, max_frame_bytes)?;
    if response.status == "ok" {
        return decode_payload(&response.payload);
    }
    if response.status == "error" {
        let error: ErrorResponse = decode_payload(&response.payload)?;
        return Err(Error::Protocol(format!(
            "{}: {}",
            error.class, error.message
        )));
    }
    Err(Error::Protocol("unknown response status".into()))
}

/// Read a bounded frame from any stream.
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R, max_frame_bytes: u64) -> Result<T> {
    let mut header = [0_u8; 4];
    reader
        .read_exact(&mut header)
        .map_err(|error| Error::Protocol(format!("could not read frame header: {error}")))?;
    let length = u32::from_be_bytes(header) as u64;
    if length == 0 || length > max_frame_bytes {
        return Err(Error::Protocol(format!("invalid frame length {length}")));
    }
    let mut body = vec![0_u8; length as usize];
    reader
        .read_exact(&mut body)
        .map_err(|error| Error::Protocol(format!("could not read frame body: {error}")))?;
    rmp_serde::from_slice(&body).map_err(Into::into)
}

/// Write a bounded frame to any stream.
pub fn write_frame<W: Write, T: Serialize>(
    writer: &mut W,
    value: &T,
    max_frame_bytes: u64,
) -> Result<()> {
    let body = rmp_serde::to_vec_named(value)?;
    if body.is_empty() || body.len() as u64 > max_frame_bytes || body.len() > u32::MAX as usize {
        return Err(Error::Protocol(format!(
            "frame too large: {} bytes",
            body.len()
        )));
    }
    writer
        .write_all(&(body.len() as u32).to_be_bytes())
        .map_err(|error| Error::Protocol(format!("could not write frame header: {error}")))?;
    writer
        .write_all(&body)
        .map_err(|error| Error::Protocol(format!("could not write frame body: {error}")))?;
    writer
        .flush()
        .map_err(|error| Error::Protocol(format!("could not flush frame: {error}")))?;
    Ok(())
}
