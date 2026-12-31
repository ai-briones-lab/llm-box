# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests of bin/nextcloud, with a stand-in Nextcloud and a stand-in model on this machine."""
import base64
import contextlib
import http.server
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import stat
import sys
import tempfile
import threading
import unittest
import urllib.parse
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True
sys.path.insert(0, os.path.join(HERE, "cloud"))
from files import FILES, SECRET, docx, zipped  # noqa: E402

loader = importlib.machinery.SourceFileLoader("nextcloud", os.path.join(HERE, "..", "bin", "nextcloud"))
spec = importlib.util.spec_from_loader("nextcloud", loader)
n = importlib.util.module_from_spec(spec)
loader.exec_module(n)


def words_of(name, data):
    return "\n".join(text for _, text in n.parts_of(name, data))


class Server(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def reply(self, code, body=b"", **headers):
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
        self.send_response(code)
        for k, v in headers.items():
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def handle_any(self):
        s, body = self.server, self.rfile.read(int(self.headers.get("Content-Length") or 0))
        path = urllib.parse.unquote(urllib.parse.urlsplit(self.path).path)
        s.calls.append((self.command, path, self.headers.get("Authorization")))
        if path == "/index.php/login/v2":
            at = s.elsewhere or s.url
            return self.reply(200, {"login": at + "/login/v2/flow/x", "poll": {"endpoint": s.url + "/login/v2/poll", "token": "t"}})
        if path == "/login/v2/poll":
            s.polls += 1
            return self.reply(200, {"server": s.url, "loginName": "anna@example.org", "appPassword": "app"}) if s.polls > 1 else self.reply(404)
        if path == "/moved":
            return self.reply(302, Location=s.url + "/caught")
        who = base64.b64decode((self.headers.get("Authorization") or "x eDp4")[6:]).decode().split(":")
        if who[1] != "app":
            return self.reply(401)
        user = who[0].split("@")[0]
        if path == "/ocs/v2.php/cloud/user":
            return self.reply(200, {"ocs": {"data": {"id": user}}})
        if path == "/ocs/v2.php/core/apppassword":
            return self.reply(200, {})
        root = f"/remote.php/dav/files/{user}"
        if not path.startswith(root):
            return self.reply(403)
        here, mine = path[len(root):].strip("/"), s.files[user]
        if self.command == "GET":
            return self.reply(200, mine[here]) if here in mine else self.reply(404)
        folders = {"/".join(f.split("/")[:i]) for f in mine for i in range(len(f.split("/")))}
        if here not in folders:
            return self.reply(404)
        inside = [f for f in mine if f.rpartition("/")[0] == here] + [f for f in folders if f and f.rpartition("/")[0] == here]
        out = "".join(self.entry(root, f, mine.get(f)) for f in [here] + inside)
        self.reply(207, f'<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns">{out}</d:multistatus>'.encode())

    do_GET = do_POST = do_PROPFIND = do_DELETE = handle_any

    def entry(self, root, f, data):
        kind = "<d:collection/>" if data is None else ""
        number = sum(map(ord, f)) + 1
        return (f"<d:response><d:href>{urllib.parse.quote(root + '/' + f)}{'/' if data is None else ''}</d:href><d:propstat><d:prop><d:resourcetype>{kind}</d:resourcetype>"
                f"<d:getcontentlength>{len(data or b'')}</d:getcontentlength><d:getetag>\"{hash(data)}\"</d:getetag><oc:fileid>{number}</oc:fileid></d:prop></d:propstat></d:response>")


class Tests(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.d = d.name
        s = self.s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Server)
        s.url, s.calls, s.polls, s.elsewhere = f"http://127.0.0.1:{s.server_port}", [], 0, ""
        s.files = {"anna": dict(FILES), "beat": {k: v for k, v in FILES.items() if k.startswith("Haus/")} | SECRET}
        threading.Thread(target=s.serve_forever, daemon=True).start()
        self.addCleanup(s.server_close)
        self.addCleanup(s.shutdown)
        self.asked = []
        self.said = {"found": True, "answer": "480 Franken [1]"}
        self.be("anna")

        def model(rules, question, schema, tokens):
            self.asked.append(question)
            return {"german": ["Miete"], "french": ["loyer"], "english": [], "italian": []} if "german" in schema["properties"] else self.said
        old = n.ask_model
        n.ask_model = model
        self.addCleanup(setattr, n, "ask_model", old)

    def be(self, user, password="app"):
        n.CONF, n.CACHE = f"{self.d}/{user}.json", f"{self.d}/{user}.cache"
        with open(n.CONF, "w") as f:
            json.dump({"url": self.s.url, "user": user, "id": user, "password": password}, f)

    def run_it(self, *args):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(out):
            n.main(list(args))
        return out.getvalue()

    def kept(self):
        return [f for d, _, fs in os.walk(n.CACHE) for f in fs]

    def test_an_answer_with_its_source(self):
        out = self.run_it("ask", "Was kostet die Miete des Saals?")
        self.assertIn("480 Franken [1]", out)
        self.assertRegex(out, r"\[1\] /Haus/Mietvertrag Saal\.docx  http://127\.0\.0\.1:\d+/f/\d+")
        self.assertIn("Der Mietzins beträgt 480 Franken", self.asked[-1])
        self.assertNotIn("Take care", out)

    def test_each_person_gets_only_what_they_may_read(self):
        self.run_it("ask", "Lohnliste Rosa Franken?")
        self.assertNotIn("5200", "".join(self.asked))
        self.be("beat")
        self.run_it("ask", "Lohnliste Rosa Franken?")
        self.assertIn("5200", self.asked[-1])

    def test_a_share_taken_back_is_out_of_the_next_answer_and_of_this_machine(self):
        self.run_it("ask", "Mietvertrag Saal?")
        self.assertTrue(self.kept())
        self.s.files["anna"] = {"Neu/a.txt": b"something else"}
        self.assertIn("Nothing about this", self.run_it("ask", "Mietvertrag Saal?"))
        self.assertEqual(len(self.kept()), 1)

    def test_a_file_is_read_again_only_when_it_changed(self):
        self.run_it("files")
        before = len([c for c in self.s.calls if c[0] == "GET"])
        self.run_it("files")
        self.assertEqual(len([c for c in self.s.calls if c[0] == "GET"]), before)
        self.s.files["anna"]["Haus/Putzplan.md"] = b"Montag: Karim"
        self.run_it("ask", "Putzplan Montag?")
        self.assertIn("Karim", self.asked[-1])
        self.assertNotIn("Rosa", self.asked[-1].split("Putzplan.md")[1][:60])

    def test_what_is_kept_is_for_the_person_alone(self):
        self.run_it("files")
        for d, _, fs in os.walk(n.CACHE):
            for f in fs:
                self.assertEqual(stat.S_IMODE(os.stat(f"{d}/{f}").st_mode), 0o600)
                self.assertEqual(stat.S_IMODE(os.stat(d).st_mode), 0o700)

    def test_only_reading(self):
        self.run_it("ask", "Miete?")
        self.assertEqual({c[0] for c in self.s.calls}, {"GET", "PROPFIND"})

    def test_a_folder(self):
        self.run_it("ask", "Franken?", "--folder", "Eingang")
        self.assertIn("Offerte", self.asked[-1])
        self.assertNotIn("Mietzins", self.asked[-1])
        for bad in ("None", "../beat"):
            with self.assertRaises(n.Problem):
                self.run_it("files", "--folder", bad)

    def test_not_found_and_doubtful_answers_say_so(self):
        self.said = {"found": False, "answer": "Das steht nicht darin."}
        self.assertIn("Not found in your files", self.run_it("ask", "Miete?"))
        self.said = {"found": True, "answer": "Es sind 5900000 CHF [1] und 480 [42]"}
        out = self.run_it("ask", "Miete?")
        self.assertIn("5900000 stands in none", out)
        self.assertIn("do not exist (42)", out)
        self.said = {"found": True, "answer": "Ja."}
        self.assertIn("names no source", self.run_it("ask", "Miete?"))

    def test_a_scan_whose_name_fits_is_named(self):
        self.said = {"found": False, "answer": "Das steht nicht darin."}
        self.assertRegex(self.run_it("ask", "Was steht auf dem Fotos vom Saal?"), r"its name fits.*\n  /Eingang/Foto\.jpg  http")
        self.assertNotIn("its name fits", self.run_it("ask", "Was kostet die Miete?"))
        self.s.files["anna"] = {"Neu/a.txt": b"something else", "Neu/Quittung.jpg": b"x"}
        out = self.run_it("ask", "Welche Quittung?")
        self.assertIn("Nothing about this in the 1 files", out)
        self.assertIn("/Neu/Quittung.jpg  http", out)

    def test_numbers(self):
        self.assertEqual(n.unknown_numbers("12'400 CHF am 1. Februar [7]", "12400; 01.02.2027"), [])
        self.assertEqual(n.unknown_numbers("12’400 und 3,5 und 99", "12 400 3.5"), ["99"])

    def test_files_that_cannot_be_read_are_named(self):
        self.s.files["anna"] |= {"x/broken.docx": b"PK nothing", "x/doctype.docx": zipped(word__document_xml="<!DOCTYPE a><a/>"), "x/empty.txt": b" "}
        out = self.run_it("files")
        for f in ("Foto.jpg", "Scan.pdf", "broken.docx", "doctype.docx", "empty.txt"):
            self.assertIn(f, out)

    def test_the_kinds_of_files(self):
        self.assertIn("Druckkosten Zeitung | 12400", words_of("a.xlsx", FILES["Finanzen/Budget 2027.xlsx"]))
        self.assertIn("Verantwortlich ist Lea.", words_of("a.odt", FILES["Protokolle/Sitzung 2026-11-12.odt"]))
        self.assertEqual(words_of("a.docx", docx("a\u200bb", "c")), "ab\nc")
        self.assertEqual(words_of("a.html", b"<style>x</style><p>Gr&uuml;ezi</p><script>y</script>"), "Grüezi")
        self.assertEqual(words_of("a.txt", "Zürich".encode("cp1252")), "Zürich")

    def test_a_source_names_the_page_the_slide_or_the_sheet(self):
        slide = '<p:sld xmlns:p="p" xmlns:a="a"><a:p><a:t>{}</a:t></a:p></p:sld>'
        self.assertEqual(n.parts_of("a.pptx", zipped(ppt__slides__slide1_xml=slide.format("Eins"), ppt__slides__slide2_xml=slide.format("Zwei"))), [("slide 1", "Eins"), ("slide 2", "Zwei")])
        sheet = '<worksheet><sheetData><row><c><v>{}</v></c></row></sheetData></worksheet>'

        def packed(files):
            b = io.BytesIO()
            with zipfile.ZipFile(b, "w") as z:
                for name, text in files.items():
                    z.writestr(name, text)
            return b.getvalue()
        # Moved on the screen: the numbers of the files inside stay as they were.
        self.assertEqual(n.parts_of("a.pptx", packed({
            "ppt/presentation.xml": '<p xmlns:r="r"><sldIdLst><sldId id="1" r:id="b"/><sldId id="2" r:id="a"/></sldIdLst></p>',
            "ppt/_rels/presentation.xml.rels": '<R><Relationship Id="a" Target="slides/slide1.xml"/><Relationship Id="b" Target="slides/slide2.xml"/></R>',
            "ppt/slides/slide1.xml": slide.format("Eins"), "ppt/slides/slide2.xml": slide.format("Zwei"), "ppt/notesSlides/notesSlide1.xml": slide.format("Notiz zu zwei"),
            "ppt/notesSlides/_rels/notesSlide1.xml.rels": '<R><Relationship Id="a" Target="../slides/slide2.xml"/></R>'})),
            [("slide 1", "Zwei"), ("slide 1", "Notiz zu zwei"), ("slide 2", "Eins")])
        self.assertEqual(n.parts_of("a.xlsx", packed({
            "xl/workbook.xml": '<workbook xmlns:r="r"><sheets><sheet name="Ertrag" r:id="b"/><sheet name="Aufwand" r:id="a"/></sheets></workbook>',
            "xl/_rels/workbook.xml.rels": '<R><Relationship Id="a" Target="worksheets/sheet1.xml"/><Relationship Id="b" Target="/xl/worksheets/sheet2.xml"/></R>',
            "xl/worksheets/sheet1.xml": sheet.format(11), "xl/worksheets/sheet2.xml": sheet.format(22)})), [("sheet Aufwand", "11"), ("sheet Ertrag", "22")])

        with open(f"{self.d}/pdftotext", "w") as f:  # a stand-in: three pages, the second blank
            f.write("#!/bin/sh\nprintf 'Einleitung\\f\\fDie Kaution betraegt 300 Franken\\f'\n")
        os.chmod(f"{self.d}/pdftotext", 0o755)
        old = os.environ["PATH"]
        os.environ["PATH"] = f"{self.d}:{old}"
        self.addCleanup(os.environ.__setitem__, "PATH", old)
        self.s.files["anna"] = {"Haus/Reglement.pdf": b"%PDF"}
        self.said = {"found": True, "answer": "300 Franken [1]"}
        out = self.run_it("ask", "Kaution?")
        self.assertRegex(out, r"\[1\] /Haus/Reglement\.pdf, page 3  http")
        self.assertIn("File: /Haus/Reglement.pdf, page 3\n", self.asked[-1])

    def test_an_ended_access(self):
        self.be("anna", "old")
        with self.assertRaisesRegex(n.Problem, "does not accept this access"):
            self.run_it("files")

    def test_setup_in_the_browser_and_forget(self):
        os.unlink(n.CONF)
        old = n.time.sleep
        n.time.sleep = lambda s: None
        self.addCleanup(setattr, n.time, "sleep", old)
        out = self.run_it("setup", self.s.url + "/index.php/apps/files")
        self.assertIn("/login/v2/flow/x", out)
        self.assertIn("Connected as anna.", out)
        self.assertNotIn("appPassword", out)
        self.assertEqual(stat.S_IMODE(os.stat(n.CONF).st_mode), 0o600)
        self.run_it("files")
        self.run_it("forget")
        self.assertIn(("DELETE", "/ocs/v2.php/core/apppassword"), [c[:2] for c in self.s.calls])
        self.assertFalse(os.path.exists(n.CONF) or self.kept())

    def test_the_password_goes_nowhere_else(self):
        self.s.elsewhere = "https://other.example"
        with self.assertRaisesRegex(n.Problem, "another address"):
            n.setup(self.s.url)
        with self.assertRaises(n.Problem):
            n.address("http://cloud.example.org")
        self.assertEqual(n.address("cloud.example.org/nc/index.php/login"), "https://cloud.example.org/nc")
        with self.assertRaises(n.urllib.error.HTTPError):
            n.Cloud(n.conf()).call("GET", "/moved")
        self.assertNotIn("/caught", [c[1] for c in self.s.calls])


if __name__ == "__main__":
    unittest.main()
