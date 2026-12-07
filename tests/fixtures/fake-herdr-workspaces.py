#!/usr/bin/env python3
"""Synthetic workspace state for fake-herdr.sh, kept in the file $FAKE_HERDR_WORKSPACES.

  create <label>   add a workspace under an exclusive lock and print its Herdr-shaped reply
  inject           read a snapshot on stdin and add the stored workspaces to it

A test edits the JSON file to delete a workspace or change a label.
"""
import fcntl
import json
import os
import sys
import time

path = os.environ["FAKE_HERDR_WORKSPACES"]


def locked(update):
    with open(path + ".lock", "a") as lock:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
        try:
            with open(path) as f:
                state = json.load(f)
        except FileNotFoundError:
            state = []
        return update(state)


def save(state):
    tmp = path + ".tmp"
    with open(tmp, "w") as f:
        json.dump(state, f)
    os.replace(tmp, path)


if sys.argv[1] == "create":
    label = sys.argv[2]

    def add(state):
        # The delay holds the lock, so concurrent creates in a test overlap in Herdr.
        time.sleep(float(os.environ.get("FAKE_HERDR_WS_CREATE_DELAY", "0")))
        used = {w["workspace_id"] for w in state}
        number = next(n for n in range(2, 1000) if f"w{n}" not in used)
        workspace = {"workspace_id": f"w{number}", "label": label}
        state.append(workspace)
        save(state)
        return workspace

    workspace = locked(add)
    print(json.dumps({"id": "cli:workspace:create", "result": {
        "type": "workspace_created", "workspace": workspace,
        "root_pane": {"pane_id": workspace["workspace_id"] + ":p1",
                      "workspace_id": workspace["workspace_id"]}}}))
else:
    snapshot = json.load(sys.stdin)
    root = snapshot.get("result", snapshot)
    root = root.get("snapshot", root)
    root.setdefault("workspaces", locked(lambda state: state))
    print(json.dumps(snapshot))
