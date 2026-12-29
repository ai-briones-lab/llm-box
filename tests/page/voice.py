#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""In place of bin/voice in the tests of the page: writes a word for each second it has heard ("s1 s2 s3"), then the tone."""
import array
import json
import os
import sys

heard = array.array("h")
rest = b""


def tone():
    last = heard[-8000:]
    return round(sum(a < 0 <= b for a, b in zip(last, last[1:])) * 16000 / max(1, len(last)), -1)


def words():
    return " ".join([sys.argv[2], *(f"s{i + 1}" for i in range(len(heard) // 16000))])


def say(**what):
    print(json.dumps(what), flush=True)


say(ready=True)
while block := os.read(0, 32000):
    block = rest + block
    whole = len(block) // 2 * 2
    heard.frombytes(block[:whole])
    rest = block[whole:]
    if len(heard) >= 16000:
        say(text=words(), more=f" tone {tone():.0f}")
say(text=words() + ", the last word", more="", end=True)
