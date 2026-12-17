#!/usr/bin/env python3
"""Never finishes - the server must kill it after its CGI timeout (504)
and keep answering other clients while it runs."""
import time

while True:
    time.sleep(1)
