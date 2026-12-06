#!/bin/sh
# Test-only ssh wrapper for tests/real_sshd.rs. The hub adds its own options
# before the target; this adds only the generated client config (key, port,
# known_hosts), so the owner's ~/.ssh is never read.
exec ssh -F "$DROVER_REAL_SSHD_CONFIG" "$@"
