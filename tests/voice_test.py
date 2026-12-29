#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests of bin/voice: the installation from files of the test, and listening with a stand-in for the speech library."""
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

PROGRAM = Path(__file__).resolve().parent.parent / "bin" / "voice"
sys.dont_write_bytecode = True
loader = importlib.machinery.SourceFileLoader("voice", str(PROGRAM))
voice = importlib.util.module_from_spec(importlib.util.spec_from_loader("voice", loader))
loader.exec_module(voice)

# Says how many samples it heard and how loud; writes to stdout itself, as a library may.
STAND_IN = '''
import os
import re
class Text:
    def __init__(self, a, b): self.committed, self.tentative, self.full = a, b, a + b
class ParakeetStreamOptions:
    def __init__(self, att_context_right): self.right = att_context_right
class Stream:
    def __init__(self, language): self.n, self.top, self.language, self.over = 0, 0, language, False
    def __enter__(self): return self
    def __exit__(self, *a): pass
    def feed(self, pcm): self.n += len(pcm); self.top = max([self.top, *pcm])
    def finalize(self): self.over = True
    def text(self): return Text(f"{self.language} {self.n}", f" {self.top:.2f}" + (" over" if self.over else ""))
class Session:
    def __enter__(self): return self
    def __exit__(self, *a): pass
    def stream(self, language, family): return Stream(language)
class Model(Session):
    def __init__(self, path, backend): os.write(1, b"noise of the library\\n"); assert backend == "cpu" and os.path.exists(path)
    def session(self, n_threads): assert n_threads >= 1; return Session()
'''


class Listening(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.dir = Path(t.name)
        (self.dir / "python" / "transcribe_cpp").mkdir(parents=True)
        (self.dir / "python" / "transcribe_cpp" / "__init__.py").write_text(STAND_IN)
        (self.dir / "model.gguf").touch()

    def listen(self, language, sound):
        r = subprocess.run([PROGRAM, "listen", language], input=sound, capture_output=True, timeout=30, env={**os.environ, "LLM_BOX_VOICE_DIR": str(self.dir)})
        return r, [json.loads(line) for line in r.stdout.splitlines()]

    def test_every_sample_is_heard_and_only_lines_come_out(self):
        # An odd number of bytes: half a sample at the end is dropped, none before it is lost.
        r, lines = self.listen("de", b"\x00\x40" * 40000 + b"\x01")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(lines[0], {"ready": True})
        self.assertEqual(lines[-1], {"text": "de-DE 40000 0.50 over", "more": "", "end": True})
        self.assertIn(b"noise", r.stderr)

    def test_silence_from_the_start_ends_well(self):
        _, lines = self.listen("auto", b"")
        self.assertEqual(lines[-1], {"text": "auto 0 0.00 over", "more": "", "end": True})

    def test_an_unknown_language_is_refused(self):
        r, lines = self.listen("xx", b"")
        self.assertEqual((r.returncode, lines), (1, []))


class Installing(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.t = Path(t.name)
        net = self.t / "net"
        net.mkdir()
        with tarfile.open(net / "engine.tar.gz", "w:gz") as tar:
            for name in ("x/libtranscribe.so", "x/libggml-vulkan.so", "../../escaped.so", "x/licenses/LICENSE", "x/licenses/ggml/LICENSE", "x/other"):
                info = tarfile.TarInfo(name)
                info.size = 4
                tar.addfile(info, io.BytesIO(b"code"))
        with zipfile.ZipFile(net / "binding.whl", "w") as z:
            z.writestr("transcribe_cpp/__init__.py", "")
        (net / "model").write_bytes(b"weights")
        def pin(name):
            return hashlib.sha256((net / name).read_bytes()).hexdigest()
        base = net.as_uri() + "/"
        for name, value in {"DIR": str(self.t / "opt" / "voice"), "ENGINE": base, "NEEDS": 1, "BINDING": ("binding.whl", pin("binding.whl")),
                            "ENGINES": {voice.platform.machine(): ("engine.tar.gz", pin("engine.tar.gz"))}, "MODEL": (base + "model", pin("model"))}.items():
            p = mock.patch.object(voice, name, value)
            p.start()
            self.addCleanup(p.stop)
        p = mock.patch("builtins.print")
        p.start()
        self.addCleanup(p.stop)
        (self.t / "opt").mkdir()

    def test_on_and_off(self):
        voice.main(["on"])
        d = self.t / "opt" / "voice"
        self.assertEqual(sorted(str(p.relative_to(d)) for p in d.rglob("*") if p.is_file()),
                         ["engine/LICENSE-ggml", "engine/LICENSE-transcribe.cpp", "engine/escaped.so", "engine/libtranscribe.so", "model.gguf",
                          "python/transcribe_cpp/__init__.py", "ready"])
        self.assertEqual({oct(p.stat().st_mode & 0o777) for p in d.rglob("*") if p.is_file()}, {"0o644"})
        self.assertEqual([p.name for p in self.t.rglob("escaped.so")], ["escaped.so"])
        voice.main(["on"])  # again: nothing to do
        voice.main(["off"])
        self.assertEqual(list((self.t / "opt").iterdir()), [])

    def test_another_file_than_expected_installs_nothing(self):
        with mock.patch.object(voice, "MODEL", (voice.MODEL[0], "0" * 64)), self.assertRaisesRegex(voice.Problem, "not the file"):
            voice.main(["on"])
        self.assertEqual(list((self.t / "opt").iterdir()), [])

    def test_what_is_real_is_pinned(self):
        text = PROGRAM.read_text()
        self.assertEqual(len(set(re.findall(r'"([0-9a-f]{64})"', text))), 4)
        self.assertRegex(text, r"/resolve/[0-9a-f]{40}/")


if __name__ == "__main__":
    unittest.main()
