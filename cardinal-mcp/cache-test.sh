#!/bin/sh
# 验证持久化索引：第一次建索引，第二次应直接 ready 且计数一致
set -e
BIN="$1"
ROOT=$(mktemp -d)
CACHE=$(mktemp -d)/index.zstd
printf 'alpha\n' > "$ROOT/hit-me.txt"

run() {
  printf '%s\n' \
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' \
    '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"index_status","arguments":{}}}' \
    '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search_files","arguments":{"query":"hit-me"}}}' \
    | CARDINAL_MCP_ROOT="$ROOT" CARDINAL_MCP_CACHE="$CACHE" CARDINAL_MCP_WAIT_SECS=60 "$BIN" \
    | grep -E '"id":(2|3)'
}

echo "== first run (build)"
run
echo "== second run (persistent cache)"
run
rm -rf "$ROOT" "$(dirname "$CACHE")"