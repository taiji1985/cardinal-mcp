//! 把 app 自己的搜索通道暴露成 MCP（Streamable HTTP，127.0.0.1）。
//!
//! Cardinal 常驻并开机自启，所以 MCP 跟着 app 一起在，不需要额外的守护进程：
//! 请求走 UI 用的同一个 search / node_info 通道，复用同一份索引。

use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    thread,
    time::Duration,
};

use crossbeam_channel::{Sender, bounded};
use search_cache::SearchQuery;
use search_cancel::CancellationToken;
use serde_json::{Value, json};
use tracing::{info, warn};

use crate::commands::{NodeInfoRequest, SearchJob, SearchOptionsPayload};

const DEFAULT_PORT: u16 = 18960;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) fn spawn_server(search_tx: Sender<SearchJob>, node_info_tx: Sender<NodeInfoRequest>) {
    let port = env::var("CARDINAL_MCP_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    thread::spawn(move || {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let listener = match TcpListener::bind(addr) {
            Ok(listener) => listener,
            Err(e) => {
                warn!("MCP server: bind {addr} failed: {e}");
                return;
            }
        };
        info!("MCP server listening on http://{addr}/mcp");
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let search_tx = search_tx.clone();
            let node_info_tx = node_info_tx.clone();
            thread::spawn(move || {
                if let Err(e) = serve_conn(stream, &search_tx, &node_info_tx) {
                    warn!("MCP server: connection error: {e}");
                }
            });
        }
    });
}

fn serve_conn(
    mut stream: TcpStream,
    search_tx: &Sender<SearchJob>,
    node_info_tx: &Sender<NodeInfoRequest>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    // HTTP/1.1 keep-alive：客户端会在这条连接上连发多个请求。
    while let Some((method, path, body)) = read_request(&mut reader)? {
        let response = match (method.as_str(), path.trim_end_matches('/')) {
            ("POST", "/mcp") => {
                let msg: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                match dispatch(msg, search_tx, node_info_tx) {
                    Some(response) => ("200 OK", response),
                    // notification：协议规定不回包，但要保持连接可用。
                    None => ("202 Accepted", Value::Null),
                }
            }
            ("GET" | "DELETE", "/mcp") => ("200 OK", Value::Null),
            ("OPTIONS", _) => ("204 No Content", Value::Null),
            _ => {
                return write_response(
                    &mut stream,
                    "404 Not Found",
                    &json!({"error": "not found"}),
                );
            }
        };
        write_response(&mut stream, response.0, &response.1)?;
    }
    Ok(())
}

fn read_request(
    reader: &mut BufReader<TcpStream>,
) -> std::io::Result<Option<(String, String, Vec<u8>)>> {
    let mut line = String::new();
    // 跳过请求之间的空行。
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        if !line.trim().is_empty() {
            break;
        }
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or("/").to_string();

    let mut content_length = 0usize;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok(Some((method, path, body)))
}

fn write_response(stream: &mut TcpStream, status: &str, body: &Value) -> std::io::Result<()> {
    let text = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{text}",
        text.len()
    )?;
    stream.flush()
}

/// 返回 None 表示这是 notification（没有 id），不需要回包。
fn dispatch(
    msg: Value,
    search_tx: &Sender<SearchJob>,
    node_info_tx: &Sender<NodeInfoRequest>,
) -> Option<Value> {
    let method = msg.get("method").and_then(Value::as_str)?;
    let id = msg.get("id").filter(|id| !id.is_null()).cloned()?;
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05"),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "cardinal", "version": env!("CARGO_PKG_VERSION")},
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => call_tool(params, search_tx, node_info_tx),
        other => Err(json!({"code": -32601, "message": format!("method not found: {other}")})),
    };

    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    })
}

fn tools() -> Value {
    json!([
        {
            "name": "search_files",
            "description": "Search every indexed file name on this Mac (Cardinal/Everything syntax). \
                 Space = AND (`report draft`), `*.pdf briefing` = extension filter, `size:>100MB`, \
                 `in:/Users demo` = scope to a folder, `!.psd` = exclude, `tag:Name` = Finder tag, \
                 `content:\"TODO\"` = text inside files, `/report` = prefix, `draft/` = suffix, \
                 `~/**/.DS_Store` = globstar. Returns paths with size/mtime.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Cardinal search query"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 5000, "default": 50},
                    "root": {"type": "string", "description": "Only return results under this path"}
                },
                "required": ["query"],
            },
        },
        {
            "name": "index_status",
            "description": "Report who serves the index (this Cardinal.app process).",
            "inputSchema": {"type": "object", "properties": {}},
        },
    ])
}

fn call_tool(
    params: Value,
    search_tx: &Sender<SearchJob>,
    node_info_tx: &Sender<NodeInfoRequest>,
) -> Result<Value, Value> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    match name {
        "search_files" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or_else(|| json!({"code": -32602, "message": "missing required argument: query"}))?;
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 5000) as usize;
            let root = args.get("root").and_then(Value::as_str).map(PathBuf::from);
            let payload = match search_files(search_tx, node_info_tx, query, limit, root) {
                Ok(payload) => payload,
                Err(message) => json!({"status": "error", "message": message}),
            };
            Ok(text(payload))
        }
        "index_status" => Ok(text(json!({
            "state": "ready",
            "served_by": "Cardinal.app",
        }))),
        other => Err(json!({"code": -32602, "message": format!("unknown tool: {other}")})),
    }
}

fn search_files(
    search_tx: &Sender<SearchJob>,
    node_info_tx: &Sender<NodeInfoRequest>,
    query: &str,
    limit: usize,
    root: Option<PathBuf>,
) -> Result<Value, String> {
    let (result_tx, result_rx) = bounded(1);
    search_tx
        .send(SearchJob {
            query: SearchQuery {
                directory_query: None,
                query: Some(query.to_string()),
            },
            options: SearchOptionsPayload::default(),
            cancellation_token: CancellationToken::new_search(),
            result_tx,
        })
        .map_err(|_| "search channel closed".to_string())?;

    let outcome = result_rx
        .recv_timeout(REQUEST_TIMEOUT)
        .map_err(|_| "search timed out (index still building?)".to_string())?
        .map_err(|e| format!("{e:#}"))?;
    let mut indices = outcome.nodes.unwrap_or_default();
    indices.truncate(limit);

    let (nodes_tx, nodes_rx) = bounded(1);
    node_info_tx
        .send(NodeInfoRequest {
            slab_indices: indices,
            response_tx: nodes_tx,
        })
        .map_err(|_| "node info channel closed".to_string())?;
    let nodes = nodes_rx
        .recv_timeout(REQUEST_TIMEOUT)
        .map_err(|_| "node info timed out".to_string())?;

    let results: Vec<Value> = nodes
        .iter()
        .filter(|node| root.as_ref().is_none_or(|root| node.path.starts_with(root)))
        .map(|node| {
            let (size, mtime) = match node.metadata.as_ref() {
                Some(meta) => (Some(meta.size()), meta.mtime().map(|t| t.get())),
                None => (None, None),
            };
            json!({
                "path": node.path.to_string_lossy(),
                "size": size,
                "mtime": mtime,
                "kind": format!("{:?}", node.metadata.file_type_hint()).to_lowercase(),
            })
        })
        .collect();

    Ok(json!({
        "status": "ok",
        "count": results.len(),
        "results": results,
    }))
}

fn text(value: Value) -> Value {
    json!({"content": [{"type": "text", "text": value.to_string()}]})
}