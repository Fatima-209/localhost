#!/usr/bin/env python3
"""Minimal CGI script used to prove the server's CGI wiring works.

It reads CONTENT_LENGTH bytes from stdin (the request body, if any),
reads a couple of CGI environment variables the server sets, and prints a
CGI response: a few "Header: value" lines, a blank line, then the body -
exactly what any CGI program (PHP, Perl, a shell script...) is expected to
produce.
"""
import os
import sys

length = int(os.environ.get("CONTENT_LENGTH", "0") or "0")
body = sys.stdin.read(length) if length > 0 else ""

method = os.environ.get("REQUEST_METHOD", "GET")
path_info = os.environ.get("PATH_INFO", "")
query = os.environ.get("QUERY_STRING", "")

print("Content-Type: text/plain; charset=utf-8")
print("Status: 200 OK")
print()
print(f"Hello from CGI ({method} {path_info})")
if query:
    print(f"Query string: {query}")
if body:
    print(f"Body received ({len(body)} bytes): {body}")
