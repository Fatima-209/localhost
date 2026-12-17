#!/usr/bin/env python3
"""Prints 300 000 bytes - more than an OS pipe can hold at once - to prove
large CGI output comes back whole instead of getting stuck."""
import sys

print("Content-Type: text/plain")
print()
sys.stdout.write("x" * 300000)
