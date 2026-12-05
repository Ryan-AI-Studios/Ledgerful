#!/usr/bin/env bash
set -e

if ! command -v ledgerful >/dev/null 2>&1; then
    echo "ledgerful not found on PATH. Please run 'cargo install --path . --features mcp' first."
    exit 1
fi

# check_replies cl|nl < output: decode the replies (Content-Length frames by byte
# count, or one JSON message per line) with a real JSON parser and require exactly
# three JSON-RPC results: jsonrpc "2.0", ids 1..3 in order, and a result object.
# Uses node (required by the mcp-server package), else python3.
check_replies() {
    if command -v node >/dev/null 2>&1; then
        node -e '
const mode = process.argv[1];
const fail = (m) => { console.log("Smoke test failed (" + mode + "): " + m); process.exit(1); };
const chunks = [];
process.stdin.on("data", (c) => chunks.push(c)).on("end", () => {
  let buf = Buffer.concat(chunks);
  const bodies = [];
  if (mode === "nl") {
    for (const l of buf.toString("utf8").split("\n")) if (l.trim()) bodies.push(l);
  } else {
    while (buf.length) {
      const i = buf.indexOf("\r\n\r\n");
      if (i < 0) fail("bytes outside a Content-Length frame");
      const m = /^Content-Length: (\d+)$/.exec(buf.subarray(0, i).toString("latin1"));
      if (!m) fail("bad frame header");
      const n = Number(m[1]), s = i + 4;
      if (buf.length < s + n) fail("short frame body");
      bodies.push(buf.subarray(s, s + n).toString("utf8"));
      buf = buf.subarray(s + n);
    }
  }
  if (bodies.length !== 3) fail("expected 3 replies, found " + bodies.length);
  bodies.forEach((b, k) => {
    let r;
    try { r = JSON.parse(b); } catch (e) { fail("reply " + (k + 1) + " is not JSON: " + b); }
    if (r.jsonrpc !== "2.0" || r.id !== k + 1 || r.result === null || typeof r.result !== "object" || Array.isArray(r.result)) {
      fail("reply " + (k + 1) + " is not a JSON-RPC result with id " + (k + 1) + ": " + b);
    }
  });
});
' "$1"
    elif command -v python3 >/dev/null 2>&1; then
        python3 -c '
import json, re, sys
mode = sys.argv[1]
def fail(m):
    print("Smoke test failed (" + mode + "): " + m)
    sys.exit(1)
buf = sys.stdin.buffer.read()
bodies = []
if mode == "nl":
    bodies = [l for l in buf.split(b"\n") if l.strip()]
else:
    while buf:
        i = buf.find(b"\r\n\r\n")
        if i < 0:
            fail("bytes outside a Content-Length frame")
        m = re.fullmatch(rb"Content-Length: (\d+)", buf[:i])
        if not m:
            fail("bad frame header")
        n, s = int(m.group(1)), i + 4
        if len(buf) < s + n:
            fail("short frame body")
        bodies.append(buf[s:s + n])
        buf = buf[s + n:]
if len(bodies) != 3:
    fail("expected 3 replies, found %d" % len(bodies))
for k, b in enumerate(bodies, 1):
    try:
        r = json.loads(b)
    except ValueError:
        fail("reply %d is not JSON" % k)
    if not isinstance(r, dict) or r.get("jsonrpc") != "2.0" or r.get("id") != k or not isinstance(r.get("result"), dict):
        fail("reply %d is not a JSON-RPC result with id %d" % (k, k))
' "$1"
    else
        echo "Smoke test failed: node or python3 is required to parse replies"
        return 1
    fi
}

PAYLOAD1='{"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1.0.0"}},"id":1}'
LEN1=${#PAYLOAD1}

PAYLOAD2='{"jsonrpc":"2.0","method":"tools/list","params":{},"id":2}'
LEN2=${#PAYLOAD2}

PAYLOAD3='{"jsonrpc":"2.0","method":"tools/call","params":{"name":"ledger_status","arguments":{}},"id":3}'
LEN3=${#PAYLOAD3}

OUTPUT=$(
{
  printf "Content-Length: %d\r\n\r\n%s" "$LEN1" "$PAYLOAD1"
  printf "Content-Length: %d\r\n\r\n%s" "$LEN2" "$PAYLOAD2"
  printf "Content-Length: %d\r\n\r\n%s" "$LEN3" "$PAYLOAD3"
} | ledgerful mcp
)

if ! echo "$OUTPUT" | grep -q "protocolVersion"; then
    echo "Smoke test failed: missing initialize response."
    echo "Output: $OUTPUT"
    exit 1
fi

if ! echo "$OUTPUT" | grep -q "\"method\":\"tools/list\"" && ! echo "$OUTPUT" | grep -q "\"tools\""; then
    echo "Smoke test failed: missing tools/list response."
    echo "Output: $OUTPUT"
    exit 1
fi

if ! echo "$OUTPUT" | grep -q "\"id\":3"; then
    echo "Smoke test failed: missing ledger_status response."
    echo "Output: $OUTPUT"
    exit 1
fi

FRAME_COUNT=$(echo "$OUTPUT" | grep -c "Content-Length:")
if [ "$FRAME_COUNT" -lt 3 ]; then
    echo "Smoke test failed: expected at least 3 Content-Length frames, found $FRAME_COUNT"
    exit 1
fi

printf '%s' "$OUTPUT" | check_replies cl

# Newline-delimited pass (MCP 2025-06-18 stdio framing): the same three requests,
# one JSON-RPC message per line. Under set -e a non-zero server exit fails here.
NL_OUTPUT=$(printf '%s\n%s\n%s\n' "$PAYLOAD1" "$PAYLOAD2" "$PAYLOAD3" | ledgerful mcp)

if echo "$NL_OUTPUT" | grep -q "Content-Length"; then
    echo "Smoke test failed: newline requests got Content-Length replies."
    echo "Output: $NL_OUTPUT"
    exit 1
fi

printf '%s\n' "$NL_OUTPUT" | check_replies nl

echo -e "\nMCP Smoke Test Passed"
