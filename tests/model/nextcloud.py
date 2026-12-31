#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""llm-box nextcloud with the loaded model: are the answers right, and do they name the right file and page?
nextcloud.py LIBRARY ROUNDS [NAME...]    LIBRARY: what library.py made; NAME: only the questions whose name holds it.
A question counts as right when the facts, the files and the pages are."""
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
PROGRAM = os.environ.get("NEXTCLOUD_PROGRAM") or os.path.join(HERE, "..", "..", "bin", "nextcloud")
library, rounds, only = sys.argv[1], int(sys.argv[2]), sys.argv[3:]
NOT_THERE = r"not found in your files|nothing about this"


def plain(t):
    return re.sub(r"(?<=\d)['’ \u00a0\u202f.,](?=\d{3}(?!\d))", "", t)


with open(os.path.join(library, "truth.json"), encoding="utf-8") as f:
    questions = [q for q in json.load(f)["questions"] if not only or any(o in q["name"] for o in only)]
with socket.socket() as s:
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
cloud = subprocess.Popen([sys.executable, os.path.join(HERE, "library.py"), "serve", library, str(port)])
total, good, faults = 0, 0, {"facts": 0, "file": 0, "page": 0}
try:
    with tempfile.TemporaryDirectory() as home:
        with open(f"{home}/conf", "w") as f:
            json.dump({"url": f"http://127.0.0.1:{port}", "user": "anna", "id": "anna", "password": "app"}, f)
        if os.environ.get("NEXTCLOUD_CONF"):  # a real one, that holds the same files
            home_conf = os.environ["NEXTCLOUD_CONF"]
        else:
            home_conf = f"{home}/conf"
        env = dict(os.environ, LLM_BOX_NEXTCLOUD_CONF=home_conf, LLM_BOX_NEXTCLOUD_CACHE=f"{home}/cache")
        for _ in range(50):
            with socket.socket() as s:
                if s.connect_ex(("127.0.0.1", port)) == 0:
                    break
            time.sleep(0.1)
        print(subprocess.run([PROGRAM, "files"], env=env, capture_output=True, text=True).stdout.rstrip())
        for q in questions:
            for r in range(1, rounds + 1):
                begun = time.time()
                p = subprocess.run([PROGRAM, "ask", q["q"]], env=env, capture_output=True, text=True)
                said, _, below = p.stdout.partition("\nSources:")
                named = {}
                for path, pages in re.findall(r"^ +\[\d+\] /(.+?\.\w{3,4})(?:, (?:page (\d+)|[^,]+?))?(?: {2}|$)", below, re.M):
                    named.setdefault(re.sub(r"^Verein/", "", path), set()).update(int(n) for n in re.findall(r"\d+", pages))
                wrong = []
                if p.returncode:
                    wrong.append("facts")
                elif q["name"] == "scan":  # it is not read here, but has to be pointed at
                    if not re.search(NOT_THERE, p.stdout, re.I) or not re.search(r"its name fits.*\n +/.*Quittung Velohandlung\.pdf", p.stdout):
                        wrong.append("facts")
                elif q["want"] is None:
                    if not re.search(NOT_THERE, p.stdout, re.I):
                        wrong.append("facts")
                else:
                    t = plain(said)
                    if not all(not re.search(w[1:], t) if w[0] == "!" else re.search(w, t, re.I) or re.search(w, said, re.I) for w in q["want"]):  # "2025 168" is no thousand
                        wrong.append("facts")
                    if not set(q["files"]) <= set(named) or set(named) - set(q["files"]) - set(q["more"]):
                        wrong.append("file")
                    if not all(set(pages) <= named.get(f, set()) for f, pages in q["files"].items()):
                        wrong.append("page")
                total, good = total + 1, good + (not wrong)
                for w in wrong:
                    faults[w] += 1
                print(f"{'miss' if wrong else 'ok  '} {q['name']}, round {r}: {time.time() - begun:.0f} s{'; wrong: ' + ', '.join(wrong) if wrong else ''}", flush=True)
                if wrong or os.environ.get("SHOW"):
                    print("     " + (p.stdout + p.stderr).strip().replace("\n", "\n     "), flush=True)
finally:
    cloud.kill()
print(f"nextcloud: {good} of {total} right; wrong facts {faults['facts']}, files {faults['file']}, pages {faults['page']}")
sys.exit(good < total - total // 10)
