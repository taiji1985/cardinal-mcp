#!/bin/sh
# 冒烟测试：小目录建索引 + MCP 握手 + search_files
set -e
BIN="$1"
ROOT=$(mktemp -d)
mkdir -p "$ROOT/docs" "$ROOT/src"
: > "$ROOT/docs/quarterly-report-draft.pdf"
: > "$ROOT/docs/invoice-2026.pdf"
printf 'fn main() {}\n' > "$ROOT/src/main.rs"
CACHE=$(mktemp -d)/index.zstd

printf '%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
  '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"index_status","arguments":{}}}' \
  '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"search_files","arguments":{"query":"*.pdf"}}}' \
  '{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"search_files","arguments":{"query":"report","root":"'"$ROOT"'/docs"}}}' \
  '{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"search_files","arguments":{"query":"*.zzz"}}}' \
  '{"jsonrpc":"2.0","id":7,"method":"bogus"}' \
  | CARDINAL_MCP_ROOT="$ROOT" CARDINAL_MCP_CACHE="$CACHE" CARDINAL_MCP_WAIT_SECS=60 "$BIN"

rm -rf "$ROOT" "$(dirname "$CACHE")"
pkill -f "cardinal-mcp --daemon" || true