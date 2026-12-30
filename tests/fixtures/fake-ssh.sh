#!/bin/sh
# Synthetic stand-in for ssh: "connects" to a spoke on this machine by running
# the remote command locally. Usage mirrors ssh: [-T] [-o K=V]... target command.
#   $FAKE_SSH_DOWN     while this file exists, connections are refused, and
#                      relayed ones already open drop at their next request
#   $FAKE_SSH_PIDFILE  each connection appends its pid, so a test can cut it
#   $FAKE_SSH_LOG      each invocation's arguments are appended
# Source relay: FAKE_SSH_CLAIM_FAULT, FAKE_SSH_PROMPT_HOLD,
# FAKE_SSH_CLAIM_HOLD, FAKE_SSH_RELEASE_HOLD, FAKE_SSH_SOURCE_LOG.
[ -n "$FAKE_SSH_LOG" ] && echo "$*" >> "$FAKE_SSH_LOG"
# Registered before the down check: a test writes $FAKE_SSH_DOWN and then cuts
# the registered pids, so every connection is either refused or cut.
[ -n "$FAKE_SSH_PIDFILE" ] && echo $$ >> "$FAKE_SSH_PIDFILE"
if [ -n "$FAKE_SSH_DOWN" ] && [ -f "$FAKE_SSH_DOWN" ]; then
  echo "ssh: connect to host fake port 22: Connection refused" >&2; exit 255
fi
known_hosts=; strict=; update=
while [ "$1" = "-T" ] || [ "$1" = "-o" ]; do
  if [ "$1" = "-o" ]; then
    case "$2" in
      UserKnownHostsFile=*) known_hosts=${2#*=} ;;
      StrictHostKeyChecking=*) strict=${2#*=} ;;
      UpdateHostKeys=*) update=${2#*=} ;;
    esac
    shift
  fi
  shift
done
# Model a trust-file update under unsafe options so the temporary trust-file
# assertion is observable, without connecting to SSH or using real keys.
if [ -n "$known_hosts" ] && { [ "$strict" != yes ] || [ "$update" != no ]; }; then
  printf '%s\n' 'synthetic enrolled or updated host key' >> "$known_hosts"
fi
shift  # the target
if [ -n "$FAKE_SSH_RETIRE_DROP" ] || [ -n "$FAKE_SSH_RELEASE_HOLD" ] || [ -n "$FAKE_SSH_CLAIM_FAULT" ] || [ -n "$FAKE_SSH_PROMPT_HOLD" ] || [ -n "$FAKE_SSH_CLAIM_HOLD" ] || [ -n "$FAKE_SSH_SOURCE_LOG" ]; then
  exec python3 "$(dirname "$0")/source-relay.py" "$*"
fi
exec sh -c "exec $*"
