#!/usr/bin/env python3
"""Optional synthetic SSH fault: lose only a committed claim reply, or fail its hub save."""
import json, os, pathlib, subprocess, sys
child = subprocess.Popen(['sh', '-c', 'exec ' + sys.argv[1]], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
try:
    for line in sys.stdin.buffer:
        child.stdin.write(line)
        child.stdin.flush()
        reply = child.stdout.readline()
        if not reply:
            break
        req = json.loads(line)
        trigger = pathlib.Path(os.environ['FAKE_SSH_CLAIM_FAULT'])
        if req.get('op') == 'source' and req.get('operation', {}).get('action') == 'claim' and trigger.exists():
            mode = trigger.read_text().strip()
            trigger.unlink()
            pathlib.Path(str(trigger) + '.observed').write_text('committed claim reply received')
            if mode == 'drop':
                pathlib.Path(os.environ['FAKE_SSH_DOWN']).touch()
                break
            pathlib.Path(mode).mkdir()  # block exactly the hub's next atomic state save
        sys.stdout.buffer.write(reply)
        sys.stdout.buffer.flush()
finally:
    child.terminate()
    child.wait()
