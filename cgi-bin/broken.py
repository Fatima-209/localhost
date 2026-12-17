#!/usr/bin/env python3
"""Deliberately exits with an error, to prove a failing CGI script gets a
clean 500 instead of corrupting the response or taking the server down.
"""
import sys

sys.exit(1)
