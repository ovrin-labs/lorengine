// Shared CLI adapter includes job controls unavailable over MCP.
#[allow(dead_code)]
mod adapter;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Parser;
use lorengine::protocol::{self, PlanRequest, QueryRequest, RequestType};
use lorengine::types::{ContextPack, HealthInfo, QueryOptions, StatusInfo, WorkPlan};
use lorengine::{Error, Result};
use serde::Serialize;
use serde_json::{json, Value};

const MCP_PROTOCOL_VERSION: &str = "2025-06-18";
const DEFAULT_RESULT_LIMIT: usize = 5;
const MAX_RESULT_LIMIT: usize = 20;
const INDEX_GRANT_DENIAL: &str =
    "lorengine_index_file is disabled until its capability grant contract is ratified";

#[derive(Debug, Parser)]
#[command(name = "lorengine-mcp", version, about = "Lorengine MCP stdio bridge")]
struct Args {
    #[arg(long)]
    project: Option<PathBuf>,
    #[arg(long)]
    config: Option<PathBuf>,
    #[arg(long)]
    socket: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct Empty {}

#[derive(Debug)]
enum PreparedToolCall {
    Query {
        request_type: RequestType,
        request: QueryRequest,
    },
    Status,
    Health,
    Plan(PlanRequest),
    Denied {
        code: &'static str,
        message: &'static str,
    },
}

fn main() {
    if let Err(error) = run() {
        eprintln!("lorengine-mcp: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = Args::parse();
    let root = discover_project(args.project.as_deref())?;
    let loaded = adapter::load(&root, args.config.as_deref(), args.socket.as_deref())?;
    let socket = loaded.config.socket_path(&root);
    let maximum = loaded.config.daemon.max_frame_bytes;
    let timeout = Duration::from_secs(loaded.config.daemon.client_timeout_seconds);
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|error| Error::Protocol(error.to_string()))?;
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(error) => {
                serde_json::to_writer(
                    &mut stdout,
                    &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":error.to_string(),"data":{"code":"invalid_input"}}}),
                )?;
                stdout
                    .write_all(b"\n")
                    .map_err(|e| Error::Protocol(e.to_string()))?;
                stdout.flush().map_err(|e| Error::Protocol(e.to_string()))?;
                continue;
            }
        };
        if request.get("id").is_none()
            && request
                .get("method")
                .and_then(Value::as_str)
                .is_some_and(|method| method.starts_with("notifications/"))
        {
            let _ = handle(&request, &socket, maximum, timeout)?;
            continue;
        }
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let name = request
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or("");
        let handled = if request["method"] == "tools/call" && name == "lorengine_status" {
            match prepare_tool_call(
                name,
                request.pointer("/params/arguments").unwrap_or(&json!({})),
            ) {
                Ok(_) => adapter::status(&root, &loaded).and_then(tool_result),
                Err(error) => tool_error(error.public_class(), &error.to_string()),
            }
        } else if request["method"] == "tools/call"
            && ["lorengine_query", "lorengine_refine", "lorengine_health"].contains(&name)
            && lorengine::service_state::read(&root)?.locked
        {
            tool_error(
                "locked_off",
                &format!(
                    "daemon is locked off: {}",
                    lorengine::service_state::read(&root)?.reason
                ),
            )
        } else {
            handle(&request, &socket, maximum, timeout)
        };
        let handled = if name == "lorengine_health" {
            handled.and_then(|mut value| {
                if value["isError"] == false {
                    value["structuredContent"]["binding"] = adapter::inspect(&root, &loaded)?;
                    value["content"][0]["text"] =
                        Value::String(serde_json::to_string_pretty(&value["structuredContent"])?);
                }
                Ok(value)
            })
        } else {
            handled
        };
        let response = match handled {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err(error) => json!({
                "jsonrpc":"2.0",
                "id":id,
                "error":{"code":-32000,"message":error.to_string(),"data":{"code":adapter::error_parts(&error).0}}
            }),
        };
        serde_json::to_writer(&mut stdout, &response)?;
        stdout
            .write_all(b"\n")
            .map_err(|error| Error::Protocol(error.to_string()))?;
        stdout
            .flush()
            .map_err(|error| Error::Protocol(error.to_string()))?;
    }
    Ok(())
}

fn handle(request: &Value, socket: &Path, maximum: u64, timeout: Duration) -> Result<Value> {
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match method {
        "initialize" => {
            if let Some(version) = request
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
            {
                if version != MCP_PROTOCOL_VERSION {
                    return Err(Error::UnsupportedCapability(format!(
                        "MCP protocol {version} is incompatible; supported {MCP_PROTOCOL_VERSION}"
                    )));
                }
            }
            Ok(initialize_result())
        }
        "notifications/initialized" => Ok(Value::Null),
        "tools/list" => Ok(json!({"tools": tool_definitions()})),
        "tools/call" => call_tool(request, socket, maximum, timeout),
        "ping" => Ok(json!({})),
        other => Err(Error::Protocol(format!("unsupported MCP method `{other}`"))),
    }
}

fn initialize_result() -> Value {
    json!({
        "protocolVersion": MCP_PROTOCOL_VERSION,
        "capabilities":{"tools":{}},
        "serverInfo":{"name":"lorengine","version":env!("CARGO_PKG_VERSION")}
    })
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name":"lorengine_query",
            "description":"Retrieve authority-aware local context with an explicit all, code, or docs scope.",
            "inputSchema":{
                "type":"object",
                "properties":{
                    "query":{"type":"string","minLength":1},
                    "limit":{"type":"integer","minimum":1,"maximum":MAX_RESULT_LIMIT,"default":DEFAULT_RESULT_LIMIT},
                    "scope":{"type":"string","enum":["all","code","docs"],"default":"all"}
                },
                "required":["query"],
                "additionalProperties":false
            }
        }),
        json!({
            "name":"lorengine_refine",
            "description":"Refine a query with path boosting and segment-aware path exclusions.",
            "inputSchema":{
                "type":"object",
                "properties":{
                    "query":{"type":"string","minLength":1},
                    "limit":{"type":"integer","minimum":1,"maximum":MAX_RESULT_LIMIT,"default":DEFAULT_RESULT_LIMIT},
                    "boost_paths":{"type":"array","items":{"type":"string","minLength":1}},
                    "exclude_paths":{"type":"array","items":{"type":"string","minLength":1}}
                },
                "required":["query"],
                "additionalProperties":false
            }
        }),
        json!({
            "name":"lorengine_status",
            "description":"Inspect corpus generation, counts, and queryability.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
        }),
        json!({
            "name":"lorengine_health",
            "description":"Inspect the daemon runtime pulse separately from corpus status.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
        }),
        json!({
            "name":"lorengine_plan",
            "description":"Request a read-only lifecycle preflight. Rust re-embed planning fails closed until a compatible planner exists.",
            "inputSchema":{
                "type":"object",
                "properties":{
                    "operation":{"type":"string","enum":["sync","index","reembed"]},
                    "path":{"type":"string","minLength":1}
                },
                "required":["operation"],
                "additionalProperties":false
            }
        }),
        json!({
            "name":"lorengine_index_file",
            "description":"Reserved write surface. Calls fail closed until the capability grant contract is ratified.",
            "inputSchema":{
                "type":"object",
                "properties":{
                    "path":{"type":"string","minLength":1},
                    "corpus_type":{"type":"string","enum":["code","chat"],"default":"code"}
                },
                "required":["path"],
                "additionalProperties":false
            }
        }),
    ]
}

fn call_tool(request: &Value, socket: &Path, maximum: u64, timeout: Duration) -> Result<Value> {
    let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let prepared = match prepare_tool_call(name, &arguments) {
        Ok(prepared) => prepared,
        Err(error) => return tool_error(error.public_class(), &error.to_string()),
    };
    if let PreparedToolCall::Denied { code, message } = &prepared {
        return tool_error(code, message);
    }
    let execution = (|| -> Result<Value> {
        let value = match prepared {
            PreparedToolCall::Query {
                request_type,
                request,
            } => {
                let pack: ContextPack =
                    protocol::call(socket, request_type, &request, maximum, timeout)?;
                serde_json::to_value(pack)?
            }
            PreparedToolCall::Status => {
                let status: StatusInfo =
                    protocol::call(socket, RequestType::Status, &Empty {}, maximum, timeout)?;
                serde_json::to_value(status)?
            }
            PreparedToolCall::Health => {
                let health: HealthInfo =
                    protocol::call(socket, RequestType::Health, &Empty {}, maximum, timeout)?;
                serde_json::to_value(health)?
            }
            PreparedToolCall::Plan(request) => {
                let plan: WorkPlan =
                    protocol::call(socket, RequestType::Plan, &request, maximum, timeout)?;
                serde_json::to_value(plan)?
            }
            PreparedToolCall::Denied { code, message } => return tool_error(code, message),
        };
        Ok(value)
    })();
    match execution {
        Ok(value) => tool_result(value),
        Err(error) => {
            let (class, message) = adapter::error_parts(&error);
            tool_error(&class, &message)
        }
    }
}

fn prepare_tool_call(name: &str, arguments: &Value) -> Result<PreparedToolCall> {
    let allowed: &[&str] = match name {
        "lorengine_query" => &["query", "limit", "scope"],
        "lorengine_refine" => &["query", "limit", "boost_paths", "exclude_paths"],
        "lorengine_status" | "lorengine_health" => &[],
        "lorengine_plan" => &["operation", "path"],
        "lorengine_index_file" => &["path", "corpus_type"],
        _ => &[],
    };
    if let Some(key) = argument_object(arguments)?
        .keys()
        .find(|key| !allowed.contains(&key.as_str()))
    {
        return Err(Error::InvalidInput(format!(
            "unsupported tool argument `{key}`"
        )));
    }
    match name {
        "lorengine_query" => Ok(PreparedToolCall::Query {
            request_type: RequestType::Query,
            request: query_request(arguments)?,
        }),
        "lorengine_refine" => Ok(PreparedToolCall::Query {
            request_type: RequestType::RefineQuery,
            request: refine_request(arguments)?,
        }),
        "lorengine_status" => Ok(PreparedToolCall::Status),
        "lorengine_health" => Ok(PreparedToolCall::Health),
        "lorengine_plan" => Ok(PreparedToolCall::Plan(plan_request(arguments)?)),
        "lorengine_index_file" => Ok(PreparedToolCall::Denied {
            code: "grant_not_ratified",
            message: INDEX_GRANT_DENIAL,
        }),
        other => Err(Error::InvalidInput(format!("unknown tool `{other}`"))),
    }
}

fn query_request(arguments: &Value) -> Result<QueryRequest> {
    let arguments = argument_object(arguments)?;
    let query = required_string(arguments, "query")?;
    let limit = result_limit(arguments)?;
    adapter::validate_query(&query, limit, false, false)?;
    let scope = arguments
        .get("scope")
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| Error::InvalidInput("scope must be a string".into()))
        })
        .transpose()?
        .unwrap_or("all");
    let (code_only, docs_only) = match scope {
        "all" => (false, false),
        "code" => (true, false),
        "docs" => (false, true),
        other => {
            return Err(Error::InvalidInput(format!(
                "invalid scope `{other}`; expected all, code, or docs"
            )))
        }
    };
    Ok(QueryRequest {
        query,
        options: QueryOptions {
            limit,
            code_only,
            docs_only,
            ..QueryOptions::default()
        },
    })
}

fn refine_request(arguments: &Value) -> Result<QueryRequest> {
    let arguments = argument_object(arguments)?;
    Ok(QueryRequest {
        query: required_string(arguments, "query")?,
        options: QueryOptions {
            limit: result_limit(arguments)?,
            boost_paths: string_list(arguments, "boost_paths")?,
            exclude_paths: string_list(arguments, "exclude_paths")?,
            ..QueryOptions::default()
        },
    })
}

fn plan_request(arguments: &Value) -> Result<PlanRequest> {
    let arguments = argument_object(arguments)?;
    let operation = required_string(arguments, "operation")?.to_ascii_lowercase();
    match operation.as_str() {
        "sync" => Ok(PlanRequest {
            operation,
            path: None,
        }),
        "index" => Ok(PlanRequest {
            operation,
            path: Some(required_string(arguments, "path")?),
        }),
        "reembed" => Err(Error::InvalidInput(
            "reembed planning is unavailable in the Rust daemon; refusing to substitute a different read-only plan".into(),
        )),
        other => Err(Error::InvalidInput(format!(
            "invalid plan operation `{other}`; expected sync, index, or reembed"
        ))),
    }
}

fn argument_object(arguments: &Value) -> Result<&serde_json::Map<String, Value>> {
    arguments
        .as_object()
        .ok_or_else(|| Error::InvalidInput("tool arguments must be an object".into()))
}

fn required_string(arguments: &serde_json::Map<String, Value>, name: &str) -> Result<String> {
    let value = arguments
        .get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::InvalidInput(format!("{name} is required and must be non-empty")))?;
    Ok(value.to_owned())
}

fn result_limit(arguments: &serde_json::Map<String, Value>) -> Result<usize> {
    let Some(value) = arguments.get("limit") else {
        return Ok(DEFAULT_RESULT_LIMIT);
    };
    let value = value
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| (1..=MAX_RESULT_LIMIT).contains(value))
        .ok_or_else(|| {
            Error::InvalidInput(format!(
                "limit must be an integer from 1 through {MAX_RESULT_LIMIT}"
            ))
        })?;
    Ok(value)
}

fn string_list(arguments: &serde_json::Map<String, Value>, name: &str) -> Result<Vec<String>> {
    let Some(value) = arguments.get(name) else {
        return Ok(Vec::new());
    };
    let values = value
        .as_array()
        .ok_or_else(|| Error::InvalidInput(format!("{name} must be an array of strings")))?;
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    Error::InvalidInput(format!("{name} entries must be non-empty strings"))
                })
        })
        .collect()
}

fn tool_result(value: Value) -> Result<Value> {
    Ok(json!({
        "content":[{"type":"text","text":serde_json::to_string_pretty(&value)?}],
        "structuredContent":value,
        "isError":false
    }))
}

fn tool_error(code: &str, message: &str) -> Result<Value> {
    Ok(json!({
        "content":[{"type":"text","text":message}],
        "structuredContent":{"error":{"code":code,"message":message}},
        "isError":true
    }))
}

fn discover_project(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return std::fs::canonicalize(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    let initial = std::env::current_dir().map_err(|source| Error::Io {
        path: PathBuf::from("."),
        source,
    })?;
    let mut current = initial.clone();
    loop {
        if current.join(".lorengine.toml").is_file()
            || current.join(".git").exists()
            || current.join("Cargo.toml").is_file()
            || current.join("build.zig").is_file()
        {
            return Ok(current);
        }
        if !current.pop() {
            return Ok(initial);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_advertises_current_protocol() {
        assert_eq!(
            initialize_result().get("protocolVersion"),
            Some(&Value::String("2025-06-18".to_owned()))
        );
    }

    #[test]
    fn tool_surface_has_exactly_the_current_six_names() {
        let names = tool_definitions()
            .into_iter()
            .map(|definition| {
                definition
                    .get("name")
                    .and_then(Value::as_str)
                    .expect("tool name")
                    .to_owned()
            })
            .collect::<Vec<_>>();

        assert_eq!(
            names,
            [
                "lorengine_query",
                "lorengine_refine",
                "lorengine_status",
                "lorengine_health",
                "lorengine_plan",
                "lorengine_index_file",
            ]
        );
        assert!(!names.iter().any(|name| name == "lorengine_sync_plan"));
    }

    #[test]
    fn query_scope_maps_to_typed_query_options_and_rejects_unknown_values() {
        let all = query_request(&json!({"query":"authority"})).expect("all scope");
        let code = query_request(&json!({"query":"authority","scope":"code"})).expect("code scope");
        let docs = query_request(&json!({"query":"authority","scope":"docs"})).expect("docs scope");

        assert_eq!(all.options.limit, DEFAULT_RESULT_LIMIT);
        assert!(!all.options.code_only && !all.options.docs_only);
        assert!(code.options.code_only && !code.options.docs_only);
        assert!(!docs.options.code_only && docs.options.docs_only);
        assert!(query_request(&json!({"query":"authority","scope":"everything"})).is_err());
    }

    #[test]
    fn refine_maps_boosts_and_exclusions_to_typed_query_options() {
        let prepared = prepare_tool_call(
            "lorengine_refine",
            &json!({
                "query":"authority",
                "limit":7,
                "boost_paths":["src/daemon","docs/governance"],
                "exclude_paths":["target","docs/archive"]
            }),
        )
        .expect("refine request");

        let PreparedToolCall::Query {
            request_type,
            request,
        } = prepared
        else {
            panic!("refine must prepare a query request")
        };
        assert_eq!(request_type, RequestType::RefineQuery);
        assert_eq!(request.options.limit, 7);
        assert_eq!(
            request.options.boost_paths,
            ["src/daemon", "docs/governance"]
        );
        assert_eq!(request.options.exclude_paths, ["target", "docs/archive"]);
    }

    #[test]
    fn status_and_health_remain_distinct_request_shapes() {
        assert!(matches!(
            prepare_tool_call("lorengine_status", &json!({})).expect("status"),
            PreparedToolCall::Status
        ));
        assert!(matches!(
            prepare_tool_call("lorengine_health", &json!({})).expect("health"),
            PreparedToolCall::Health
        ));
    }

    #[test]
    fn plan_uses_current_name_and_only_shapes_supported_read_only_requests() {
        let prepared =
            prepare_tool_call("lorengine_plan", &json!({"operation":"sync"})).expect("sync plan");
        let PreparedToolCall::Plan(request) = prepared else {
            panic!("plan tool must prepare a plan request")
        };
        assert_eq!(request.operation, "sync");
        assert_eq!(request.path, None);

        let error = plan_request(&json!({"operation":"reembed"}))
            .expect_err("unimplemented reembed preflight must fail closed");
        assert!(error.to_string().contains("refusing to substitute"));
    }

    #[test]
    fn index_file_is_denied_before_any_daemon_request_is_shaped() {
        let prepared = prepare_tool_call(
            "lorengine_index_file",
            &json!({"path":"src/lib.rs","corpus_type":"code"}),
        )
        .expect("denial shape");

        let PreparedToolCall::Denied { code, message } = prepared else {
            panic!("indexing must not prepare a daemon request")
        };
        assert_eq!(code, "grant_not_ratified");
        assert_eq!(message, INDEX_GRANT_DENIAL);
    }

    #[test]
    fn tool_results_preserve_direct_typed_content_and_text() {
        let result = tool_result(json!({"queryable":true})).expect("tool result");

        assert_eq!(
            result.get("structuredContent"),
            Some(&json!({"queryable":true}))
        );
        assert!(result
            .pointer("/content/0/text")
            .is_some_and(Value::is_string));
        assert_eq!(result.get("isError"), Some(&Value::Bool(false)));
    }
}
