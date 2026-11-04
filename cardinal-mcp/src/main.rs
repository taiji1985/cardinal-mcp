//! Cardinal 索引 daemon + MCP (stdio) 前端。
//!
//! opencode 会为每个项目目录各起一个 MCP 进程，所以索引不能放在 stdio 进程里：
//! 默认模式只做 MCP 协议与转发，真正的索引由单例 daemon（Unix socket）持有。
//!
//! Env:
//!   CARDINAL_MCP_ROOT       目录索引根（默认 $HOME；全盘用 `/`）
//!   CARDINAL_MCP_CACHE      持久化索引文件（默认 ~/Library/Caches/cardinal-mcp/index.zstd）
//!   CARDINAL_MCP_WAIT_SECS  搜索最多等索引就绪的秒数（默认 60）
//!   CARDINAL_MCP_IDLE_SECS  daemon 空闲多少秒后退出（默认 1800）

use std::{
    env, fs,
    io::{self, BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, atomic::AtomicBool},
    thread,
    time::Duration,
};

use cardinal_sdk::EventWatcher;
use fs2::FileExt;
use search_cache::{HandleFSEError, SearchCache, SearchOptions, SearchResultNode};
use search_cancel::CancellationToken;
use serde_json::{Value, json};

static STOP: AtomicBool = AtomicBool::new(false);

const SERVER_NAME: &str = "cardinal-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const PROTOCOL_VERSION: &str = "2024-11-05";
// APFS 把同一个卷挂两次，索引它会让每个文件出现两遍。
const SYSTEM_IGNORE: &str = "/System/Volumes/Data";

struct Index {
    cache: Option<SearchCache>,
    root: PathBuf,
    cache_path: PathBuf,
    building: bool,
    from_cache: bool,
    last_error: Option<String>,
}

type Shared = Arc<(Mutex<Index>, Condvar)>;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--daemon") {
        run_daemon();
    } else {
        run_stdio();
    }
}

fn home() -> PathBuf {
    PathBuf::from(env::var("HOME").unwrap_or_else(|_| "/".into()))
}

fn index_root() -> PathBuf {
    env::var("CARDINAL_MCP_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home())
}

fn cache_path() -> PathBuf {
    env::var("CARDINAL_MCP_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join("Library/Caches/cardinal-mcp/index.zstd"))
}

fn sock_path() -> PathBuf {
    cache_path().with_file_name("sock")
}

fn wait_secs() -> Duration {
    Duration::from_secs(
        env::var("CARDINAL_MCP_WAIT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60),
    )
}

fn idle_secs() -> u64 {
    env::var("CARDINAL_MCP_IDLE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1800)
}

// ---------------------------------------------------------------- daemon

fn run_daemon() {
    let sock = sock_path();
    let Some(parent) = sock.parent() else { return };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    // opencode 会并发拉起多个 stdio 前端，用文件锁保证只有一个 daemon 建索引。
    let lock_path = sock.with_file_name("daemon.lock");
    let Ok(lock) = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
    else {
        return;
    };
    if lock.try_lock_exclusive().is_err() {
        return;
    }
    let _ = fs::remove_file(&sock);
    let listener = match UnixListener::bind(&sock) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("{SERVER_NAME}: bind {} failed: {e}", sock.display());
            return;
        }
    };

    let shared: Shared = Arc::new((
        Mutex::new(Index {
            cache: None,
            root: index_root(),
            cache_path: cache_path(),
            building: true,
            from_cache: false,
            last_error: None,
        }),
        Condvar::new(),
    ));
    spawn_indexer(shared.clone(), index_root(), cache_path());
    spawn_watcher(shared.clone());

    let activity = Arc::new(Mutex::new(std::time::Instant::now()));
    {
        let shared = shared.clone();
        let activity = activity.clone();
        thread::spawn(move || loop {
            thread::sleep(Duration::from_secs(60));
            if activity.lock().unwrap().elapsed().as_secs() < idle_secs() {
                continue;
            }
            // 退出前把索引落盘，下次启动直接读。
            let (lock, _) = &*shared;
            let mut guard = lock.lock().unwrap();
            if guard.cache.is_some() && guard.cache_path.parent().is_some() {
                let path = guard.cache_path.clone();
                if let Some(cache) = guard.cache.as_mut() {
                    let _ = cache.flush_snapshot_to_file(&path);
                }
            }
            let _ = fs::remove_file(sock_path());
            std::process::exit(0);
        });
    }

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        *activity.lock().unwrap() = std::time::Instant::now();
        let shared = shared.clone();
        thread::spawn(move || {
            let _ = handle_connection(stream, &shared);
        });
    }
}

fn handle_connection(stream: UnixStream, shared: &Shared) -> anyhow::Result<()> {
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(());
    }
    let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
    let response = match request.get("op").and_then(Value::as_str) {
        Some("status") => status_json(shared, wait_secs().min(Duration::from_secs(5))),
        Some("search") => search_json(
            shared,
            request.get("query").and_then(Value::as_str).unwrap_or_default(),
            request.get("limit").and_then(Value::as_u64).unwrap_or(50),
            request.get("root").and_then(Value::as_str).map(PathBuf::from),
            wait_secs(),
        ),
        _ => json!({"status": "error", "message": "unknown op"}),
    };
    writeln!(writer, "{response}")?;
    writer.flush()?;
    Ok(())
}

fn status_json(shared: &Shared, wait: Duration) -> Value {
    let (lock, cvar) = &**shared;
    let guard = lock.lock().unwrap();
    let (guard, _) = cvar
        .wait_timeout_while(guard, wait, |state| state.cache.is_none() && state.building)
        .unwrap();
    json!({
        "state": if guard.building { "building" } else { "ready" },
        "indexed_files": guard.cache.as_ref().map(SearchCache::get_total_files),
        "root": guard.root,
        "cache_path": guard.cache_path,
        "loaded_from_cache": guard.from_cache,
        "last_error": guard.last_error,
    })
}

fn search_json(
    shared: &Shared,
    query: &str,
    limit: u64,
    root: Option<PathBuf>,
    wait: Duration,
) -> Value {
    let (lock, cvar) = &**shared;
    let guard = lock.lock().unwrap();
    let (mut guard, _) = cvar
        .wait_timeout_while(guard, wait, |state| state.cache.is_none() && state.building)
        .unwrap();
    let Some(cache) = guard.cache.as_mut() else {
        return json!({
            "status": "indexing",
            "root": guard.root,
            "last_error": guard.last_error,
            "hint": "Index is still being built; retry in a bit.",
        });
    };

    let mut indices = match cache.search_with_options(
        query,
        SearchOptions::default(),
        CancellationToken::noop(),
    ) {
        Ok(outcome) => outcome.nodes.unwrap_or_default(),
        Err(e) => return json!({"status": "error", "message": format!("{e:#}")}),
    };
    if let Some(root) = root {
        indices.retain(|index| {
            cache
                .node_path(*index)
                .is_some_and(|path| path.starts_with(&root))
        });
    }
    indices.truncate(limit.clamp(1, 5000) as usize);
    let results: Vec<Value> = cache
        .expand_file_nodes(&indices)
        .iter()
        .map(node_json)
        .collect();
    json!({
        "status": "ok",
        "count": results.len(),
        "total_indexed": cache.get_total_files(),
        "results": results,
    })
}

/// 读持久化索引，没有/不匹配就重建。建索引慢，放后台，MCP 握手不用等。
fn spawn_indexer(shared: Shared, root: PathBuf, cache_path: PathBuf) {
    thread::spawn(move || {
        let ignores = vec![PathBuf::from(SYSTEM_IGNORE)];
        let loaded =
            SearchCache::try_read_persistent_cache(&root, &cache_path, &ignores, &vec![], &STOP);
        let (mut cache, error, fresh) = match loaded {
            Ok(cache) => (cache, None, false),
            Err(e) => (
                SearchCache::walk_fs_with_ignore(&root, &ignores),
                Some(format!("{e:#}")),
                true,
            ),
        };
        if fresh {
            if let Some(parent) = cache_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Err(e) = cache.flush_snapshot_to_file(&cache_path) {
                eprintln!("{SERVER_NAME}: cache write failed: {e:#}");
            }
        }
        let (lock, cvar) = &*shared;
        let mut guard = lock.lock().unwrap();
        guard.cache = Some(cache);
        guard.building = false;
        guard.from_cache = !fresh;
        guard.last_error = error;
        cvar.notify_all();
    });
}

/// 索引是静态快照的话，新建的文件就搜不到；这里接 FSEvents 增量维护。
fn spawn_watcher(shared: Shared) {
    thread::spawn(move || {
        let (lock, cvar) = &*shared;
        let mut guard = lock.lock().unwrap();
        while guard.cache.is_none() {
            guard = cvar.wait(guard).unwrap();
        }
        let root = guard.root.to_string_lossy().into_owned();
        let (since, ignores, includes) = {
            let cache = guard.cache.as_mut().unwrap();
            (
                cache.last_event_id(),
                cache.ignore_paths(),
                cache.include_paths(),
            )
        };
        drop(guard);

        let watcher = EventWatcher::spawn(root, since, 0.2, ignores, includes).1;
        for events in watcher.iter() {
            let (lock, _) = &*shared;
            let mut guard = lock.lock().unwrap();
            let Some(cache) = guard.cache.as_mut() else {
                continue;
            };
            if let Err(HandleFSEError::Rescan) = cache.handle_fs_events(events) {
                eprintln!("{SERVER_NAME}: fsevent queue overflow, rescanning");
                cache.rescan();
            }
        }
    });
}

// ---------------------------------------------------------------- MCP stdio

fn run_stdio() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            continue;
        };
        // 没有 id = notification，按 JSON-RPC 不回包。
        let Some(id) = msg.get("id").filter(|v| !v.is_null()).cloned() else {
            continue;
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let response = match dispatch(method, params) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(err) => json!({"jsonrpc": "2.0", "id": id, "error": err}),
        };
        if writeln!(stdout, "{response}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
}

fn rpc_error(code: i64, message: impl Into<String>) -> Value {
    json!({"code": code, "message": message.into()})
}

fn dispatch(method: &str, params: Value) -> Result<Value, Value> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => call_tool(params),
        _ => Err(rpc_error(-32601, format!("method not found: {method}"))),
    }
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
                    "root": {"type": "string", "description": "Only return results under this path (client-side filter)"}
                },
                "required": ["query"],
            },
        },
        {
            "name": "index_status",
            "description": "Report index state: building/ready, indexed file count, root and cache path.",
            "inputSchema": {"type": "object", "properties": {}},
        },
    ])
}

fn call_tool(params: Value) -> Result<Value, Value> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    let request = match name {
        "search_files" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .ok_or_else(|| rpc_error(-32602, "missing required argument: query"))?;
            json!({
                "op": "search",
                "query": query,
                "limit": args.get("limit").and_then(Value::as_u64).unwrap_or(50),
                "root": args.get("root").and_then(Value::as_str),
            })
        }
        "index_status" => json!({"op": "status"}),
        other => return Err(rpc_error(-32602, format!("unknown tool: {other}"))),
    };
    let response = match daemon_call(&request) {
        Ok(value) => value,
        Err(e) => json!({"status": "error", "message": format!("{e:#}")}),
    };
    Ok(text(response))
}

fn text(value: Value) -> Value {
    json!({"content": [{"type": "text", "text": value.to_string()}]})
}

// ---------------------------------------------------------------- daemon client

fn ensure_daemon() -> anyhow::Result<()> {
    let sock = sock_path();
    if UnixStream::connect(&sock).is_ok() {
        return Ok(());
    }
    if let Some(parent) = sock.parent() {
        fs::create_dir_all(parent)?;
    }
    let exe = env::current_exe()?;
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(sock.with_file_name("daemon.log"))?;
    Command::new(exe)
        .arg("--daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()?;
    Ok(())
}

fn daemon_call(request: &Value) -> anyhow::Result<Value> {
    ensure_daemon()?;
    let mut last_error = None;
    for _ in 0..50 {
        match UnixStream::connect(sock_path()) {
            Ok(mut stream) => {
                writeln!(stream, "{request}")?;
                stream.flush()?;
                let mut line = String::new();
                BufReader::new(stream).read_line(&mut line)?;
                return Ok(serde_json::from_str(&line)?);
            }
            Err(e) => {
                last_error = Some(e);
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Err(anyhow::anyhow!(
        "daemon not reachable: {}",
        last_error.map(|e| e.to_string()).unwrap_or_default()
    ))
}

fn node_json(node: &SearchResultNode) -> Value {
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
}