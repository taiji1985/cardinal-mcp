#!/bin/sh
# 验证 3 个并发 MCP 客户端只拉起 1 个索引 daemon
set -e
BIN="$1"
ROOT=$(mktemp -d)
CACHE=$(mktemp -d)/index.zstd
printf 'x\n' > "$ROOT/target-file.txt"

req() {
  printf '%s\n' \
    '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_files","arguments":{"query":"target-file"}}}'
}

for _ in 1 2 3; do
  req | CARDINAL_MCP_ROOT="$ROOT" CARDINAL_MCP_CACHE="$CACHE" CARDINAL_MCP_WAIT_SECS=60 "$BIN" &
done
wait

echo "daemon count: $(pgrep -f "$BIN --daemon" | wc -l | tr -d ' ')"
pkill -f "$BIN --daemon" || true
rm -rf "$ROOT" "$(dirname "$CACHE")"