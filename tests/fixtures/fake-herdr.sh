#!/bin/sh
# Synthetic stand-in for the Herdr CLI. Only session "demo" exists; any other
# session fails like a missing server. Launch behaviour is driven by --cwd:
#   */no-tab      `tab create` fails      (confirmed non-launch)
# and by FAKE_HERDR_NOT_READY=1, which makes `agent start` fail (outcome unknown).
# FAKE_HERDR_LINE_LIMIT=1 makes `agent start` refuse like a canonical-mode terminal
# (before anything is queued); FAKE_HERDR_LINE_LIMIT=enforce refuses only when the
# submitted line (kind plus shell-quoted agent args) exceeds 1024 bytes.
# While the file $FAKE_HERDR_TRUST exists, `agent start` is blocked on Claude Code's
# trust dialog, which `agent read` shows.
# Every call is appended to $FAKE_HERDR_LOG when set.
# `tab rename <tab id> <label>` succeeds; FAKE_HERDR_TAB_RENAME=fail refuses it. While the file
# $FAKE_HERDR_TAB_COUNTER exists, the nth `tab create` (n from 0) answers pane w1:p9<n> (w1:p9 for 0),
# tab w1:t9<n> and terminal term_new<n>, so a test can hold several runs in one workspace.
# Workspaces live in the JSON file $FAKE_HERDR_WORKSPACES (snapshots list them, `workspace
# create` adds one; a test edits the file to close one or change a label). Unset, a default
# file is used (see below); set empty, the snapshot omits the required `workspaces` list, as a malformed Herdr would. FAKE_HERDR_NO_WORKSPACE_API=1
# removes `workspace create` from the CLI; FAKE_HERDR_WS_CREATE=fail refuses it, =lost creates the workspace but
# answers with garbage, =signal creates it and dies, =error_after creates it then exits 1 with an
# unrecognised error, =error_nothing does that without creating, =fail_blocksave refuses and then
# makes the hub's state file unsaveable; FAKE_HERDR_WS_CREATE_DELAY=<s> slows it.
# Global diagnostics use no session selector.
if [ "$1" = "--version" ]; then echo 'herdr 0.9.5'; exit 0; fi
if [ "$1 $2" = "integration status" ]; then
  printf 'claude: current (synthetic fixture)\ncodex: current (synthetic fixture)\nopencode: current (synthetic fixture)\n'
  exit 0
fi
[ "$1" = "--session" ] || { echo '{"error":{"code":"invalid_params","message":"unexpected args"}}' >&2; exit 2; }
if [ "${HERDR_SESSION+x}" = x ] || [ "${HERDR_SOCKET_PATH+x}" = x ]; then
  echo '{"error":{"code":"inherited_target","message":"the fixture inherited a Herdr target"}}' >&2
  exit 2
fi
session=$2; shift 2
if [ -n "$FAKE_HERDR_LOG" ]; then
  # Kernel-owned advisory locks survive cancellation without leaving a stale
  # directory that poisons every later snapshot in this fixture.
  python3 "$(dirname "$0")/append-herdr-log.py" "$FAKE_HERDR_LOG" "$session $*" || exit 1
fi
# A consumer that never sets FAKE_HERDR_WORKSPACES still gets a working workspace API. The
# state file sits beside a file it does set (panes, log or outage), else it is a temp file
# keyed by the calling process, so each hub keeps its own workspaces. An explicitly empty
# value turns workspace state off: the snapshot is passed through without a `workspaces` list (malformed).
if [ "${FAKE_HERDR_WORKSPACES+x}" != x ]; then
  for base in "$FAKE_HERDR_PANES" "$FAKE_HERDR_LOG" "$FAKE_HERDR_OUTAGE"; do [ -n "$base" ] && break; done
  FAKE_HERDR_WORKSPACES="${base:-${TMPDIR:-/tmp}/fake-herdr-$(id -u)-$session-$PPID}.workspaces.json"
  export FAKE_HERDR_WORKSPACES
fi
if [ "$session" != "demo" ] && [ "$session" != "$FAKE_HERDR_ALLOW_SESSION" ]; then
  echo "no running herdr server for session '$session'" >&2; exit 1
fi
if [ -n "$FAKE_HERDR_OUTAGE" ] && [ -f "$FAKE_HERDR_OUTAGE" ]; then
  if [ -n "$FAKE_HERDR_OUTAGE_HOLD" ] && [ -f "$FAKE_HERDR_OUTAGE_HOLD" ]; then
    touch "${FAKE_HERDR_OUTAGE_HOLD}.observed"
    python3 - "$FAKE_HERDR_OUTAGE_HOLD" <<'PYHOLD'
import pathlib,sys,time
hold=pathlib.Path(sys.argv[1]); deadline=time.monotonic()+12
while hold.exists() and time.monotonic()<deadline: time.sleep(.01)
PYHOLD
  fi
  echo '{"error":{"code":"unreachable","message":"synthetic local host outage"}}' >&2; exit 1
fi
case "$1 $2" in
"api snapshot")
# $FAKE_HERDR_PANES, when set to a file, replaces the default snapshot.
snapshot() {
  if [ -n "$FAKE_HERDR_WORKSPACES" ]; then
    WS=$(cat "$FAKE_HERDR_WORKSPACES" 2>/dev/null); [ -n "$WS" ] || WS='[]'
    WS=$WS awk '!done && (i = index($0, "\"panes\"")) { $0 = substr($0, 1, i - 1) "\"workspaces\":" ENVIRON["WS"] "," substr($0, i); done = 1 } { print } END { if (!done) { print "fake-herdr: no \"panes\" in the snapshot to add workspaces to" > "/dev/stderr"; exit 1 } }'
  else cat; fi
}
if [ -n "$FAKE_HERDR_PANES" ] && [ -f "$FAKE_HERDR_PANES" ]; then snapshot < "$FAKE_HERDR_PANES" || exit 1; exit 0; fi
snapshot <<'JSON' || exit 1
{"id":"req_1","result":{"type":"session_snapshot","snapshot":{
 "panes":[{"pane_id":"w1:p1","terminal_id":"term_a","workspace_id":"w1","tab_id":"w1:t1","focused":true,"agent_status":"working"},
          {"pane_id":"w1:p2","terminal_id":"term_b","workspace_id":"w1","tab_id":"w1:t1","focused":false,"agent_status":"idle"}],
 "agents":[{"pane_id":"w1:p1","agent":"claude","name":"run_fixture","agent_session":{"kind":"id","value":"sess-1"}}]}}}
JSON
;;
"workspace create")
  case "$*" in *" --help"*)
    if [ "$FAKE_HERDR_NO_WORKSPACE_API" = 1 ]; then echo "error: unrecognized subcommand 'workspace'" >&2; exit 2; fi
    printf 'Create a workspace\n\nOptions:\n      --cwd <PATH>\n      --label <TEXT>\n      --focus\n      --no-focus\n'
    exit 0;;
  esac
  [ -n "$FAKE_HERDR_WORKSPACES" ] || { echo '{"error":{"code":"invalid_params","message":"fixture has no workspace state"}}' >&2; exit 1; }
  find "${TMPDIR:-/tmp}" -maxdepth 1 -name 'fake-herdr-*.workspaces.json*' -mmin +240 -delete 2>/dev/null
  # Like real Herdr 0.9.5: `--label <value>` takes any value, even one starting with `-`.
  label=$(python3 - "$@" <<'PYLABEL'
import json, sys
args = sys.argv[1:]
for i, arg in enumerate(args):
    if arg.startswith("--label="):
        print("unknown option: " + arg, file=sys.stderr); sys.exit(2)
    if arg == "--label":
        print(args[i + 1]); sys.exit(0)
sys.exit(2)
PYLABEL
  ) || exit $?
  case "$FAKE_HERDR_WS_CREATE" in
    fail) echo '{"error":{"code":"invalid_params","message":"workspace refused"}}' >&2; exit 1;;
    # Refused before any effect, and the state directory can no longer be saved.
    fail_blocksave) mkdir -p "$(dirname "$FAKE_HERDR_WORKSPACES")/state/state.json.tmp"; echo '{"error":{"code":"invalid_params","message":"workspace refused"}}' >&2; exit 1;;
    # A non-zero exit that proves nothing about whether the workspace exists.
    error_nothing) echo '{"error":{"code":"internal","message":"server hiccup"}}' >&2; exit 1;;
    error_after) python3 "$(dirname "$0")/fake-herdr-workspaces.py" create "$label" >/dev/null; echo '{"error":{"code":"internal","message":"server hiccup"}}' >&2; exit 1;;
    lost) python3 "$(dirname "$0")/fake-herdr-workspaces.py" create "$label" >/dev/null; echo 'not json'; exit 0;;
    signal) python3 "$(dirname "$0")/fake-herdr-workspaces.py" create "$label" >/dev/null; kill -TERM "$$";;
  esac
  python3 "$(dirname "$0")/fake-herdr-workspaces.py" create "$label"
;;
"tab create")
  if [ -n "$FAKE_HERDR_CLAIM_CHECK" ]; then
    grep -q '^Status: claimed$' "$FAKE_HERDR_CLAIM_CHECK" || { echo 'ticket was not claimed before launch' >&2; exit 1; }
    printf '%s\n' 'claimed before launch' > "${FAKE_HERDR_CLAIM_CHECK}.observed"
  fi
  # FAKE_HERDR_TAB_DELAY=<seconds> makes the tab appear only after a delay.
  [ -n "$FAKE_HERDR_TAB_DELAY" ] && sleep "$FAKE_HERDR_TAB_DELAY"
  case "$*" in *"/no-tab"*) echo '{"error":{"code":"workspace_not_found","message":"no such workspace"}}' >&2; exit 1;; esac
  if [ -n "$FAKE_HERDR_TAB_RESULT" ]; then
    python3 - "$FAKE_HERDR_PANES" "$@" <<'PYTAB'
import json, os, sys, tempfile
from pathlib import Path
args=sys.argv[2:]
label=args[args.index('--label')+1]
path=Path(sys.argv[1])
with tempfile.NamedTemporaryFile(mode='w', dir=path.parent, delete=False) as staged:
    json.dump({'panes':[{'pane_id':'w1:p9','terminal_id':'term_new','workspace_id':'w1','tab_id':'w1:t9'}],'tabs':[{'tab_id':'w1:t9','label':label}]}, staged)
os.replace(staged.name, path)
PYTAB
    if [ "$FAKE_HERDR_TAB_RESULT" = signal ]; then kill -TERM "$$"; fi
    echo '{}'; exit 0
  fi
  if [ -n "$FAKE_HERDR_TAB_CWD" ]; then
    python3 - "$FAKE_HERDR_TAB_CWD" <<'PYDIR'
import json, sys
print(json.dumps({"result":{"root_pane":{"pane_id":"w1:p9","tab_id":"w1:t9","terminal_id":"term_new","workspace_id":"w1","cwd":sys.argv[1]}}}))
PYDIR
    exit $?
  fi
  if [ -n "$FAKE_HERDR_TAB_COUNTER" ] && [ -f "$FAKE_HERDR_TAB_COUNTER" ]; then
    python3 - "$FAKE_HERDR_TAB_COUNTER" <<'PYCOUNT'
import json, sys
path = sys.argv[1]
n = int(open(path).read().strip() or "0")
open(path, "w").write(str(n + 1))
s = "" if n == 0 else str(n)
print(json.dumps({"id": "cli:tab:create", "result": {"root_pane": {"pane_id": "w1:p9" + s, "tab_id": "w1:t9" + s, "terminal_id": "term_new" + s, "workspace_id": "w1"}, "type": "tab_created"}}))
PYCOUNT
    exit $?
  fi
  echo '{"id":"cli:tab:create","result":{"root_pane":{"pane_id":"w1:p9","tab_id":"w1:t9","terminal_id":"term_new","workspace_id":"w1"},"type":"tab_created"}}'
;;
"tab rename")
  # While the file $FAKE_HERDR_RENAME_HOLD exists, a rename whose arguments contain the file's
  # text waits (at most 8 s), so a test can overlap two renames.
  if [ -n "$FAKE_HERDR_RENAME_HOLD" ] && [ -f "$FAKE_HERDR_RENAME_HOLD" ]; then
    hold_for=$(cat "$FAKE_HERDR_RENAME_HOLD"); waited=0
    case "$*" in *"$hold_for"*)
      while [ -f "$FAKE_HERDR_RENAME_HOLD" ] && [ "$waited" -lt 80 ]; do sleep 0.1; waited=$((waited + 1)); done;;
    esac
  fi
  if [ "$FAKE_HERDR_TAB_RENAME" = fail ]; then echo '{"error":{"code":"tab_not_found","message":"no such tab"}}' >&2; exit 1; fi
  # Like the label parser the hub must not trust: a label starting with `-` is read as an
  # option unless it follows `--`. Whatever the real Herdr does is unproven (see docs).
  python3 - "$@" <<'PYRENAME' || exit $?
import json, sys
args = sys.argv[3:]
tab, rest = args[0], args[1:]
if rest[:1] == ["--"]:
    rest = rest[1:]
elif rest and rest[0].startswith("-"):
    print(json.dumps({"error": {"code": "invalid_params", "message": "unknown option: " + rest[0]}}), file=sys.stderr)
    sys.exit(2)
if tab.startswith("-") or not rest:
    print(json.dumps({"error": {"code": "invalid_params", "message": "bad tab rename arguments"}}), file=sys.stderr)
    sys.exit(2)
PYRENAME
  echo '{"result":{"type":"tab_renamed"}}' ;;
"tab close") echo '{"result":{"type":"tab_closed"}}' ;;
"pane close")
  # Removes the pane from the file named by $FAKE_HERDR_PANES, when there is one.
  if [ -n "$FAKE_HERDR_PANES" ] && [ -f "$FAKE_HERDR_PANES" ]; then
    python3 - "$FAKE_HERDR_PANES" "$3" <<'PYCLOSE'
import json,sys
path,pane=sys.argv[1:3]
data=json.load(open(path))
data["panes"]=[p for p in data["panes"] if p["pane_id"]!=pane]
json.dump(data,open(path,"w"))
PYCLOSE
  fi
  echo '{"result":{"type":"pane_closed"}}' ;;
"agent read")
  # The trust dialog shows while the file named by $FAKE_HERDR_TRUST exists.
  if [ -n "$FAKE_HERDR_TRUST" ] && [ -f "$FAKE_HERDR_TRUST" ]; then
    cat "$FAKE_HERDR_TRUST"
    printf 'Quick safety check: Is this a project you created?\n\n ❯ No, exit\n   Yes, I trust this folder\n'
  else
    # Claude Code's and Codex's input lines, so a launch of either finds its own.
    printf '  ┃\n  ┃\n  ╹▀\n› Ask Codex to do anything\n───\n❯\302\240\n───\n'
  fi
;;
"agent start")
  python3 - "$@" <<'PYSTART' || exit $?
import json, re, sys

def reject(code):
    print(json.dumps({"error": {"code": code, "message": code.replace("_", " ")}}), file=sys.stderr)
    sys.exit(1)

args = sys.argv[1:]
if len(args) < 9 or args[3:9:2] != ["--kind", "--pane", "--timeout"]:
    reject("invalid_agent_args")
if not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", args[2]):
    reject("invalid_agent_name")
if args[4] not in {"claude", "codex", "opencode"}:
    reject("invalid_agent_kind")
# This fixture creates its launch shell as w1:p9 (w1:p9<n> under FAKE_HERDR_TAB_COUNTER).
import os
if args[6] != "w1:p9" and not (os.environ.get("FAKE_HERDR_TAB_COUNTER") and re.fullmatch(r"w1:p9[1-9][0-9]*", args[6])):
    reject("pane_not_found")
if not re.fullmatch(r"[0-9]{1,6}", args[8]) or not 3000 <= int(args[8]) <= 300000:
    reject("invalid_agent_timeout")
if args[9:10] not in ([], ["--"]) or any(
    ord(c) < 32 or ord(c) == 127 for arg in args[10:] for c in arg
):
    reject("invalid_agent_args")
PYSTART
  [ -n "$FAKE_HERDR_START_DELAY" ] && sleep "$FAKE_HERDR_START_DELAY"
  if [ -n "$FAKE_HERDR_LINE_LIMIT" ]; then
    python3 - "$FAKE_HERDR_LINE_LIMIT" "$@" <<'PYLIMIT' || exit $?
import json, shlex, sys
mode, args = sys.argv[1], sys.argv[2:]
rest = args[args.index("--") + 1:] if "--" in args else []
line = len(" ".join(shlex.quote(a) for a in [args[4]] + rest).encode()) + 1
if mode == "1" or line > 1024:
    message = (f"input contains a {line}-byte line but the terminal is in canonical mode "
               "with a 1024-byte limit; wait for the shell prompt and retry")
    print(json.dumps({"error": {"code": "invalid_params", "message": message}}), file=sys.stderr)
    sys.exit(1)
PYLIMIT
  fi
  if [ "$FAKE_HERDR_PANE_BUSY" = 1 ]; then
    echo '{"error":{"code":"agent_pane_busy","message":"agent target pane is not an available shell"}}' >&2
    exit 1
  fi
  if [ -n "$FAKE_HERDR_TRUST" ] && [ -f "$FAKE_HERDR_TRUST" ]; then echo '{"error":{"code":"agent_not_ready","message":"agent is blocked during startup"}}' >&2; exit 1; fi
  if [ "$FAKE_HERDR_NOT_READY" = 1 ]; then echo '{"error":{"code":"agent_not_ready","message":"agent is blocked"}}' >&2; exit 1; fi
  echo '{"id":"cli:agent:start","result":{"type":"agent_started"}}'
;;
"agent send-keys")
  [ -n "$FAKE_HERDR_TRUST" ] && rm -f "$FAKE_HERDR_TRUST"
  echo '{"result":{"type":"keys_sent"}}'
;;
"agent prompt")
  if [ -n "$FAKE_HERDR_PROMPT_CAPTURE" ]; then
    # Preserve the actual argument bytes once, including an unknown-delivery attempt.
    (set -C; printf '%s' "$4" > "$FAKE_HERDR_PROMPT_CAPTURE") || exit 1
  fi
  if [ "$FAKE_HERDR_PROMPT_FAIL" = 1 ]; then echo 'lost acknowledgment' >&2; exit 1; fi
  echo '{"result":{"type":"prompt_submitted"}}'
;;
"pane send-text") echo '{"result":{"type":"ok"}}' ;;
"pane process-info")
  # The foreground CLI is $FAKE_HERDR_CLI (claude). While $FAKE_HERDR_SUSPENDED exists, a shell
  # holds the pane's foreground.
  cli=${FAKE_HERDR_CLI:-claude}
  if [ -n "$FAKE_HERDR_SUSPENDED" ] && [ -f "$FAKE_HERDR_SUSPENDED" ]; then cli=zsh; fi
  printf '{"result":{"process_info":{"foreground_processes":[{"argv0":"%s","name":"%s"}]}}}\n' "$cli" "$cli"
;;
"pane read")
  # Without a screen of its own, a pane shows Claude Code's empty input box.
  if [ -n "$FAKE_HERDR_SCREEN" ]; then cat "$FAKE_HERDR_SCREEN"
  else printf '%s\n' '────────────────────' '❯' '────────────────────'
  fi
;;
"agent focus") echo '{"id":"cli:agent:focus","result":{"type":"agent_info"}}' ;;
*) echo '{"error":{"code":"invalid_params","message":"unexpected args"}}' >&2; exit 2;;
esac
