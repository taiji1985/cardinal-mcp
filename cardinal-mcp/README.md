# Cardinal + MCP

在 Cardinal 里加了一层 MCP（Streamable HTTP），让 AI 客户端直接查它已经建好的全盘索引。

## 现状：MCP 跑在 Cardinal.app 里（主路径）

`cardinal/src-tauri/src/mcp.rs` 在 app 启动时监听 `127.0.0.1:18960/mcp`，请求走 UI 用的同一组
`search_tx` / `node_info_tx` 通道，复用 app 内存里的索引——不另建索引、不额外占内存、不需要守护进程。

opencode 配置：

```json
"cardinal": { "type": "remote", "url": "http://127.0.0.1:18960/mcp" }
```

app 开着 MCP 就在，app 退出就没了。端口可用 `CARDINAL_MCP_PORT` 覆盖。

工具：

- `search_files { query, limit?, root? }`
- `index_status {}`

查询语法来自 Cardinal（见 `doc/pub/search-syntax.md`）。实际踩过的坑：

- 纯 token 不一定命中，想稳就用 `*keyword*`（例：`*SuperGood*`）；`/prefix`、`suffix/` 分别做前缀/后缀匹配。
- `size:>100MB` 这类过滤器要和名字 token 一起用（`size:>300MB *.dmg`），单独用会得到空结果。

## 构建与部署

```bash
cd cardinal
npm ci && npm run build
npx tauri build --bundles app
# target/release/bundle/macos/Cardinal.app
```

替换 `/Applications/Cardinal.app` 后 **完全磁盘访问权限会失效**（签名从 Developer ID 变成 ad-hoc），
必须在 系统设置 → 隐私与安全性 → 完全磁盘访问权限 里重新添加，否则 app 停在权限引导页、索引不启动。

## 备用：独立 daemon 版（`cardinal-mcp/`）

不修改 app 的独立实现：stdio MCP 前端 + Unix socket 索引 daemon（flock 保证单实例，FSEvents 增量更新）。
app 内置 MCP 可用时不需要它，保留仅为不依赖 app 的场景。

```bash
cargo build -p cardinal-mcp --release
./cardinal-mcp/smoke-test.sh ./target/release/cardinal-mcp
./cardinal-mcp/multi-client-test.sh ./target/release/cardinal-mcp
```

## 与上游的差异

- 去掉 `#![feature(str_from_raw_parts)]`，改用 stable 等价的 `from_utf8_unchecked`，不再需要 nightly toolchain。
- 新增 `cardinal/src-tauri/src/mcp.rs`（app 内置 MCP）和 `cardinal-mcp/` crate（独立版）。
- 托盘菜单新增「偏好设置」，不用先开窗口。
- 全局快捷键可配置（设置 → 呼出快捷键，默认 `Command+Shift+Space`，按一次呼出、再按一次隐藏）；改完会重建托盘菜单显示。
  注册失败（格式不对/被占用）会在设置里提示并保持原快捷键。
- `fswalk` 增加默认屏蔽目录名：`node_modules`、`target`、`build`、`dist`、`.git`、`.next`、`.venv`、`__pycache__`、`.gradle`、`.idea` 等（见 `DEFAULT_IGNORED_DIR_NAMES`）。
  按目录名在任意层级匹配，`include_paths` 仍可把某个子树拉回来。改了这条规则后要重建索引才生效（删掉 `~/Library/Application Support/com.cardinal.one/cardinal.db`）。