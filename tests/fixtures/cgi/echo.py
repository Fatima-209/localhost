#!/usr/bin/env python3
"""Test-only CGI script: proves the server actually ran a script (dynamic
content) rather than serving a static file, and that the body/method/query
it received were passed through correctly.
"""
import os
import sys

length = int(os.environ.get("CONTENT_LENGTH", "0") or "0")
body = sys.stdin.read(length) if length > 0 else ""

print("Content-Type: text/plain; charset=utf-8")
print("Status: 200 OK")
print()
print(f"DYNAMIC:{os.environ.get('REQUEST_METHOD', '')}:{os.environ.get('QUERY_STRING', '')}:{body}")
