#!/bin/sh
# Synthetic stand-in for `herdr --session <name> api snapshot`.
# Only session "demo" exists; any other session fails like a missing server.
if [ "$1" != "--session" ] || [ "$3" != "api" ] || [ "$4" != "snapshot" ]; then
  echo '{"error":{"code":"invalid_params","message":"unexpected args"}}' >&2; exit 2
fi
if [ "$2" != "demo" ]; then
  echo "no running herdr server for session '$2'" >&2; exit 1
fi
cat <<'JSON'
{"id":"req_1","result":{"type":"session_snapshot",
 "panes":[{"pane_id":"w1:p1","terminal_id":"term_a","workspace_id":"w1","tab_id":"w1:t1","focused":true,"agent_status":"working"},
          {"pane_id":"w1:p2","terminal_id":"term_b","workspace_id":"w1","tab_id":"w1:t1","focused":false,"agent_status":"idle"}],
 "agents":[{"pane_id":"w1:p1","name":"claude"}]}}
JSON
