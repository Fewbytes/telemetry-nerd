#!/usr/bin/env bash
# Smoke test of the release binaries (69ix.43), run by release.yml's `binaries` job on every
# target and by ci.yml's `rust-static` job:
#
#   scripts/smoke-binaries.sh <telemetry-nerd binary> <tn-shell binary>
#
# - both start (`--version`);
# - on Linux both are static executables (musl: no glibc floor, run on any distro);
# - the daemon serves: /api/health answers ok (and `telemetry-nerd health` agrees), the data
#   dir gets its SQLite and DuckDB stores,
#   and an MCP `plot_data` call writes an inline dataset through DuckDB;
# - TN_SMOKE_UI=1: the UI embedded at build time is served at / (release builds embed ui/dist).
#
# Prints the sizes (bytes, and gzip -9) to stdout and, under Actions, to the step summary.
set -euo pipefail

tn="$1"
shell="$2"
port="${TN_SMOKE_PORT:-7391}"
base="http://127.0.0.1:$port"

"$tn" --version
"$shell" --version

if [ "$(uname -s)" = Linux ]; then
    for b in "$tn" "$shell"; do
        info="$(file -b "$b")"
        echo "$(basename "$b"): $info"
        case "$info" in
            *"statically linked"* | *"static-pie linked"*) ;;
            *) echo "::error::$b is not a static executable: $info"; exit 1 ;;
        esac
    done
else
    otool -L "$tn" "$shell"
fi

data="$(mktemp -d)"
log="$data.log"
"$tn" serve --port "$port" --data-dir "$data" >"$log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; rm -rf "$data" "$log"' EXIT
ok=""
for _ in $(seq 100); do
    if health="$(curl -sf "$base/api/health")"; then ok=1; break; fi
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
done
if [ -z "$ok" ]; then
    echo "::error::telemetry-nerd serve never became healthy"
    cat "$log"
    exit 1
fi
echo "health: $health"
case "$health" in *'"ok":true'*) ;; *) echo "::error::health not ok"; exit 1 ;; esac
# `telemetry-nerd health` (the container HEALTHCHECK): 0 against the daemon, 1 against nothing
TN_PORT="$port" "$tn" health || { echo "::error::telemetry-nerd health failed"; exit 1; }
if "$tn" health --url http://127.0.0.1:9 2>/dev/null; then
    echo "::error::telemetry-nerd health passed against a closed port"; exit 1
fi
for f in workspace.db series.duckdb; do
    [ -f "$data/$f" ] || { echo "::error::serve did not create $f"; ls -la "$data"; exit 1; }
done

# MCP over streamable HTTP: initialize, then plot_data (an inline dataset in series.duckdb)
hdr=(-H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream')
sid="$(curl -sf -D - -o /dev/null "${hdr[@]}" -X POST "$base/mcp" -d \
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"smoke","version":"0"}}}' |
    tr -d '\r' | awk -F': ' 'tolower($1) == "mcp-session-id" { print $2 }')"
[ -n "$sid" ] || { echo "::error::MCP initialize returned no session id"; cat "$log"; exit 1; }
curl -sf "${hdr[@]}" -H "Mcp-Session-Id: $sid" -X POST "$base/mcp" \
    -d '{"jsonrpc":"2.0","method":"notifications/initialized"}' >/dev/null
answer="$(curl -sf "${hdr[@]}" -H "Mcp-Session-Id: $sid" -X POST "$base/mcp" -d \
    '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"plot_data","arguments":{"question":"release smoke","series":[{"label":"a","ts":[1700000000000,1700000060000,1700000120000],"values":[1,2,3]}]}}}')"
echo "plot_data: $answer"
case "$answer" in
    *'"isError":false'*'panel'* | *'panel'*'"isError":false'*) ;;
    *) echo "::error::plot_data through DuckDB failed"; cat "$log"; exit 1 ;;
esac

if [ "${TN_SMOKE_UI:-0}" = 1 ]; then
    index="$(curl -sf "$base/" || true)"
    grep -qi '<html' <<<"$index" || { echo "::error::no embedded UI at /"; exit 1; }
    echo "embedded UI served at /"
fi

sizes="$(for b in "$tn" "$shell"; do
    printf '| %s | %s | %s |\n' "$(basename "$b")" "$(wc -c <"$b" | tr -d ' ')" "$(gzip -9c "$b" | wc -c | tr -d ' ')"
done)"
printf '| binary | bytes | gzip -9 bytes |\n|---|---|---|\n%s\n' "$sizes" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
