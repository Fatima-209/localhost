#!/usr/bin/env python3
"""Deliberately hangs, to prove the server's CGI timeout actually fires.

Used to test: 'A slow or failing CGI times out or errors cleanly, and the
server keeps running.' Left running, the server should kill this process
after CGI_TIMEOUT (5 seconds, see src/server.rs) and answer the request
with a clean 504, instead of freezing.
"""
import time

while True:
    time.sleep(1)
