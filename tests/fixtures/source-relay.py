#!/usr/bin/env python3
"""Synthetic SSH faults: committed claim loss, failed hub save, held release/prompt acknowledgments."""
import json, os, pathlib, subprocess, sys, time
child = subprocess.Popen(['sh', '-c', 'exec ' + sys.argv[1]], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
try:
    for line in sys.stdin.buffer:
        req = json.loads(line)
        # A host that is down also loses the connections opened before it was.
        down = os.environ.get('FAKE_SSH_DOWN')
        if down and os.path.exists(down):
            break
        source_log = os.environ.get('FAKE_SSH_SOURCE_LOG')
        if req.get('op') == 'source' and source_log:
            with open(source_log, 'a') as log:
                log.write(req.get('operation', {}).get('action', 'missing') + '\n')
        claim_hold_path = os.environ.get('FAKE_SSH_CLAIM_HOLD')
        if req.get('op') == 'source' and req.get('operation', {}).get('action') == 'claim' and claim_hold_path:
            hold = pathlib.Path(claim_hold_path)
            if hold.exists():
                pathlib.Path(str(hold) + '.observed').write_text('claim not yet forwarded')
                deadline = time.monotonic() + 12
                while hold.exists() and time.monotonic() < deadline:
                    time.sleep(0.01)
                if hold.exists():
                    pathlib.Path(str(hold) + '.expired').write_text('claim forwarded while still held')
        child.stdin.write(line)
        child.stdin.flush()
        reply = child.stdout.readline()
        if not reply:
            break
        req = json.loads(line)
        trigger_path = os.environ.get('FAKE_SSH_CLAIM_FAULT')
        trigger = pathlib.Path(trigger_path) if trigger_path else None
        if req.get('op') == 'source' and req.get('operation', {}).get('action') == 'claim' and trigger and trigger.exists():
            mode = trigger.read_text().strip()
            trigger.unlink()
            pathlib.Path(str(trigger) + '.observed').write_text('committed claim reply received')
            if mode == 'drop':
                pathlib.Path(os.environ['FAKE_SSH_DOWN']).touch()
                break
            pathlib.Path(mode).mkdir()  # block exactly the hub's next atomic state save
        hold_path = os.environ.get('FAKE_SSH_RELEASE_HOLD')
        if (req.get('op') == 'source' and req.get('operation', {}).get('action') == 'release'
                and json.loads(reply).get('ok') is True and hold_path):
            hold = pathlib.Path(hold_path)
            if hold.exists():
                pathlib.Path(str(hold) + '.observed').write_text('successful source release reply held')
                deadline = time.monotonic() + 12
                while hold.exists() and time.monotonic() < deadline:
                    time.sleep(0.01)
        prompt_hold_path = os.environ.get('FAKE_SSH_PROMPT_HOLD')
        if req.get('op') == 'prompt_run' and json.loads(reply).get('ok') is True and prompt_hold_path:
            hold = pathlib.Path(prompt_hold_path)
            if hold.exists():
                pathlib.Path(str(hold) + '.observed').write_text('successful prompt reply held')
                deadline = time.monotonic() + 12
                while hold.exists() and time.monotonic() < deadline:
                    time.sleep(0.01)
        retire_drop = os.environ.get('FAKE_SSH_RETIRE_DROP')
        if req.get('op') == 'retire_agents' and json.loads(reply).get('ok') is True and retire_drop:
            trigger = pathlib.Path(retire_drop)
            if trigger.exists():
                trigger.unlink()
                pathlib.Path(os.environ['FAKE_SSH_DOWN']).touch()
                # Last: the test removes FAKE_SSH_DOWN as soon as this marker exists.
                pathlib.Path(str(trigger) + '.observed').write_text('durable retirement reply lost')
                break
        sys.stdout.buffer.write(reply)
        sys.stdout.buffer.flush()
finally:
    child.terminate()
    child.wait()
