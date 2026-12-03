#!/usr/bin/env python3
"""Append one complete synthetic Herdr record; process death releases the lock."""
import fcntl
import sys

with open(sys.argv[1], 'a', encoding='utf-8') as log:
    fcntl.flock(log.fileno(), fcntl.LOCK_EX)
    log.write(sys.argv[2] + '\n')
