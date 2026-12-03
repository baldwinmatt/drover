#!/bin/sh
# Synthetic stand-in for ssh: "connects" to a spoke on this machine by running
# the remote command locally. Usage mirrors ssh: [-T] [-o K=V]... target command.
#   $FAKE_SSH_DOWN     while this file exists, the connection is refused
#   $FAKE_SSH_PIDFILE  each connection appends its pid, so a test can cut it
#   $FAKE_SSH_LOG      each invocation's arguments are appended
[ -n "$FAKE_SSH_LOG" ] && echo "$*" >> "$FAKE_SSH_LOG"
if [ -n "$FAKE_SSH_DOWN" ] && [ -f "$FAKE_SSH_DOWN" ]; then
  echo "ssh: connect to host fake port 22: Connection refused" >&2; exit 255
fi
while [ "$1" = "-T" ] || [ "$1" = "-o" ]; do [ "$1" = "-o" ] && shift; shift; done
shift  # the target
[ -n "$FAKE_SSH_PIDFILE" ] && echo $$ >> "$FAKE_SSH_PIDFILE"
if [ -n "$FAKE_SSH_CLAIM_FAULT" ] || [ -n "$FAKE_SSH_PROMPT_HOLD" ] || [ -n "$FAKE_SSH_CLAIM_HOLD" ] || [ -n "$FAKE_SSH_SOURCE_LOG" ]; then
  exec python3 "$(dirname "$0")/source-relay.py" "$*"
fi
exec sh -c "exec $*"
