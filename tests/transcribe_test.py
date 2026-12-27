# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests of bin/transcribe, with stand-ins for ffmpeg and the model's server (no model, no sound file)."""
import array
import importlib.machinery
import importlib.util
import math
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
TOOL = os.path.join(HERE, "..", "bin", "transcribe")
sys.dont_write_bytecode = True
loader = importlib.machinery.SourceFileLoader("transcribe", TOOL)
spec = importlib.util.spec_from_loader("transcribe", loader)
t = importlib.util.module_from_spec(spec)
loader.exec_module(t)

SERVER = '''#!/usr/bin/env python3
import json, sys, http.server
port = int(sys.argv[sys.argv.index("--port") + 1])
open(sys.argv[0] + ".args", "w").write(" ".join(sys.argv[1:]))
n = 0
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def reply(self, code, o):
        b = json.dumps(o).encode()
        self.send_response(code); self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
    def do_GET(self): self.reply(200, {"status": "ok"})
    def do_POST(self):
        global n
        n += 1
        asked = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        begun = asked["messages"][-1]["content"].replace("<asr_text>", " begun") if asked["messages"][-1]["role"] == "assistant" else "recognised"
        if FAIL_AT == n: return self.reply(400, {"error": "no more"})
        self.reply(200, {"choices": [{"message": {"content": f"language German<asr_text>Piece {n}, {begun}."}}]})
http.server.HTTPServer(("127.0.0.1", port), H).serve_forever()
'''


def tone(seconds, loud=8000):
    return array.array("h", (int(loud * math.sin(i / 5)) for i in range(int(seconds * t.RATE))))


def silence(seconds):
    return array.array("h", bytes(2 * int(seconds * t.RATE)))


class Pieces(unittest.TestCase):
    def test_a_short_one_is_whole(self):
        s = tone(12)
        self.assertEqual(t.pieces(s), [(0, len(s))])

    def test_cut_in_the_pause(self):
        s = tone(20) + silence(1) + tone(20)
        parts = t.pieces(s)
        self.assertEqual(len(parts), 2)
        self.assertTrue(20 * t.RATE <= parts[0][1] <= 21 * t.RATE, parts)
        self.assertEqual((parts[0][0], parts[1][0], parts[1][1]), (0, parts[0][1], len(s)))

    def test_without_a_pause_nothing_is_lost_and_no_piece_too_long(self):
        s = tone(95)
        parts = t.pieces(s)
        self.assertEqual([parts[0][0], parts[-1][1]], [0, len(s)])
        self.assertTrue(all(a[1] == b[0] for a, b in zip(parts, parts[1:])))
        self.assertTrue(all(b - a <= t.LONGEST * t.RATE for a, b in parts))

    def test_silence_is_not_asked_about(self):
        self.assertEqual(t.pieces(silence(40)), [])


class Words(unittest.TestCase):
    def test_the_frame_goes(self):
        self.assertEqual(t.clean("language German<asr_text>Guten  Tag.<|im_end|>"), "Guten Tag.")

    def test_an_endless_repetition_is_kept_once(self):
        self.assertEqual(t.clean("Also " + "das ist gut, " * 30 + "danke."), "Also das ist gut, danke.")
        self.assertEqual(t.clean("nein, nein, nein, das nicht"), "nein, nein, nein, das nicht")

    def test_the_time(self):
        self.assertEqual(t.clock(3725 * t.RATE), "1:02:05")


class Whole(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.d = d.name
        os.makedirs(self.d + "/bin")
        os.makedirs(self.d + "/llama/current")
        with open(self.d + "/sound", "wb") as f:
            (tone(20) + silence(1) + tone(20)).tofile(f)
        self.program("bin/ffmpeg", f'#!/bin/sh\necho "$*" > {self.d}/ffmpeg.args\ncat {self.d}/sound\n')
        self.server(0)
        open(self.d + "/talk.m4a", "w").close()

    def program(self, name, text):
        with open(f"{self.d}/{name}", "w") as f:
            f.write(text)
        os.chmod(f"{self.d}/{name}", 0o755)

    def server(self, fail_at):
        self.program("llama/current/llama-server", SERVER.replace("import json", f"FAIL_AT = {fail_at}\nimport json", 1))

    def run_it(self, *args):
        env = dict(os.environ, PATH=f"{self.d}/bin:{os.environ['PATH']}", LLAMA_ROOT=self.d + "/llama", TMPDIR=self.d)
        r = subprocess.run([sys.executable, TOOL, *args], env=env, capture_output=True, text=True, timeout=60)
        return r.returncode, r.stderr

    def text(self, name="talk.txt"):
        with open(f"{self.d}/{name}") as f:
            return f.read()

    def test_a_recording_becomes_a_text_with_times(self):
        code, said = self.run_it(self.d + "/talk.m4a")
        self.assertEqual(code, 0, said)
        self.assertRegex(self.text(), r"^\[0:00:00\] Piece 1, recognised\.\n\n\[0:00:2\d\] Piece 2, recognised\.\n\n$")
        args = self.text("llama/current/llama-server.args")
        self.assertIn("1.7B", args)
        self.assertIn("-ngl 0", args)
        self.assertIn("--host 127.0.0.1", args)
        self.assertIn("-format_whitelist", self.text("ffmpeg.args"))

    def test_language_small_and_the_name(self):
        code, said = self.run_it(self.d + "/talk.m4a", "--language", "fr", "--small", "--out", self.d + "/x.txt")
        self.assertEqual(code, 0, said)
        self.assertIn("Piece 1, language French begun.", self.text("x.txt"))
        self.assertIn("0.6B", self.text("llama/current/llama-server.args"))

    def test_nothing_is_overwritten(self):
        with open(self.d + "/talk.txt", "w") as f:
            f.write("mine")
        code, said = self.run_it(self.d + "/talk.m4a")
        self.assertEqual((code, self.text()), (1, "mine"))
        self.assertIn("is there already", said)

    def test_when_the_model_fails_what_was_written_stays(self):
        self.server(2)
        code, said = self.run_it(self.d + "/talk.m4a")
        self.assertEqual(code, 1)
        self.assertIn("the model refused", said)
        self.assertIn("Piece 1", self.text())
        os.unlink(self.d + "/talk.txt")
        self.server(1)
        self.assertEqual(self.run_it(self.d + "/talk.m4a")[0], 1)
        self.assertFalse(os.path.exists(self.d + "/talk.txt"))

    def test_problems_in_one_line(self):
        self.assertIn("there is no file", self.run_it(self.d + "/none.m4a")[1])
        self.program("bin/ffmpeg", "#!/bin/sh\necho 'Invalid data found' >&2\nexit 1\n")
        code, said = self.run_it(self.d + "/talk.m4a")
        self.assertEqual((code, said.count("\n")), (1, 1), said)
        self.assertIn("Invalid data found", said)


if __name__ == "__main__":
    unittest.main()
