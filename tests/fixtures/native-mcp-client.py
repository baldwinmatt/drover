#!/usr/bin/env python3
"""Own a PTY for a synthetic native MCP client; never run an upstream model."""
import errno
import json
import os
import pty
import select
import signal
import sys

child, terminal = pty.fork()
if child == 0:
    os.execv(sys.argv[1], sys.argv[1:])
print(json.dumps({"pid": child}), flush=True)
stopping = False


def stop(_signal, _frame):
    global stopping
    stopping = True
    try:
        os.kill(child, signal.SIGTERM)
    except ProcessLookupError:
        pass


signal.signal(signal.SIGTERM, stop)
signal.signal(signal.SIGINT, stop)
try:
    while True:
        done, _status = os.waitpid(child, os.WNOHANG)
        if done:
            break
        readable, _, _ = select.select([terminal], [], [], 0.1)
        if readable:
            try:
                if not os.read(terminal, 4096):
                    break
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
finally:
    stop(None, None)
    try:
        os.waitpid(child, 0)
    except ChildProcessError:
        pass
    os.close(terminal)
