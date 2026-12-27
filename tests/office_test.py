# SPDX-License-Identifier: GPL-3.0-or-later
# What web/office.py does with Word, Excel and LibreOffice files. It needs what the agent's image
# holds (python3-docx, python3-openpyxl, LibreOffice): tests/office.sh runs it there.
import os, pathlib, shutil, subprocess, sys, tempfile, unittest, zipfile

SCRIPT = pathlib.Path(sys.argv.pop(1)).read_text()


def office(*words, code=0):
    r = subprocess.run([sys.executable, "-I", "-W", "error::FutureWarning", "-c", SCRIPT, *map(str, words)], capture_output=True, text=True)
    assert r.returncode == code, (words, r.returncode, r.stdout, r.stderr[-1500:])
    return r.stdout


def read(path, part=1, size=6000):
    return office("read", path, part, size)


def differ(a, b):
    with zipfile.ZipFile(a) as a, zipfile.ZipFile(b) as b:
        assert a.namelist() == b.namelist()
        return [n for n in a.namelist() if a.read(n) != b.read(n)]


def copy_of(path):
    return shutil.copy(path, "before")


LETTER = """# Offer 14

Example Ltd
Main Street 1

Dear **Ms Example**,

| Item | Price |
|---|---:|
| Desk | 450.00 |
| A \\| B | 1'120.50 |

1. Delivery in 3 weeks
2. Payment in 30 days

Kind regards"""

TABLE = """# Prices
Item,Quantity,Price,Total,Date
Desk,2,450.00,=B2*C2,2027-01-31
Chair,4,1'120.50,=B3*C3,28.02.2027
Total,,,=SUM(D2:D3),
Phone,0791234567,12%,,
# Notes
Text
"hello, world\""""


class Office(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        os.chdir(self.dir.name)

    def tearDown(self):
        os.chdir("/")
        self.dir.cleanup()

    def test_a_document_is_made_read_and_changed(self):
        for k in ("docx", "odt"):
            f = f"out/letter.{k}"
            office("write", f, LETTER)
            text = read(f)
            for want in ("# Offer 14\n", "Example Ltd\nMain Street 1\n", "Dear Ms Example,", "| Desk | 450.00 |", "| A \\| B | 1'120.50 |", "- Delivery in 3 weeks\n- Payment"):
                self.assertIn(want, text, k)
            self.assertNotIn("**", text)
            office("edit", f, "# Offer 14", "Offer 15")
            office("edit", f, "Example Ltd Main Street 1", "Example Ltd\nSide Street 2")
            office("edit", f, "450.00", "480.00")
            office("edit", f, "Dear Ms Example,", "Dear Mr Sample,\nThank you.")
            office("edit", f, "Payment in 30 days", "Payment in 30 days\n- No discount")
            text = read(f)
            for want in ("# Offer 15\n", "Side Street 2", "| Desk | 480.00 |", "Dear Mr Sample,\n\nThank you.\n", "30 days\n- No discount\n"):
                self.assertIn(want, text, k)
            # A row of a table, as a model writes it.
            self.assertIn("| Desk | 510.00 |", office("edit", f, "| Desk | 480.00 |", "| Desk | 510.00 |\n| Lamp | 99.90 |"))
            self.assertIn("| Desk | 510.00 |\n| Lamp | 99.90 |\n| A \\| B |", read(f))
            office("edit", f, "| Lamp |", "| Lamp | 89.90 |")
            office("edit", f, "| Desk | 510.00 |", "")
            self.assertIn("| --- | --- |\n| Lamp | 89.90 |\n| A", read(f), k)
            self.assertIn("has more", office("edit", f, "| Lamp | 89.90 |", "| Lamp | 1 | 2 |", code=3))
            self.assertIn("whole row", office("edit", f, "Lamp", "| Lamp | 1 |", code=3))
            self.assertIn("not found", office("edit", f, "nothing like it", "x", code=3))
            self.assertIn("times: take more", office("edit", f, "e", "x", code=3))
            self.assertIn(f"letter-2.{k}", office("write", f, "again", code=3))
        office("write", "letter.pdf", LETTER)
        self.assertEqual(pathlib.Path("letter.pdf").read_bytes()[:5], b"%PDF-")

    def test_a_word_document_keeps_its_look(self):
        import docx
        from docx.oxml import parse_xml
        from docx.oxml.ns import nsdecls

        d = docx.Document()
        d.sections[0].header.paragraphs[0].text = "Example Ltd, Main Street 1"
        p = d.add_paragraph("Between ")
        p.add_run("Example ").bold = True
        p.add_run("Ltd").italic = True
        p.add_run(" and the client\u2019s office,\u00a0Mr Old.")
        d.add_table(1, 2).cell(0, 1).text = "\u00abNAME\u00bb"
        p = d.add_paragraph("Changed: ")
        p._p.append(parse_xml(f'<w:del {nsdecls("w")} w:id="1" w:author="a"><w:r><w:delText>gone</w:delText></w:r></w:del>'))
        d.save("a.docx")
        before = copy_of("a.docx")
        self.assertNotIn("gone", read("a.docx"))
        self.assertIn("tracked changes", read("a.docx"))
        office("edit", "a.docx", "Between Example Ltd and the client's office, Mr Old.", "Between Example AG and the big client's office, Mr New.")
        self.assertEqual(differ(before, "a.docx"), ["word/document.xml"])
        got = [(r.text, bool(r.bold), bool(r.italic)) for r in docx.Document("a.docx").paragraphs[0].runs]
        self.assertEqual(got, [("Between ", False, False), ("Example ", True, False), ("AG", False, True), (" and the big client\u2019s office,\u00a0Mr New.", False, False)])
        office("edit", "a.docx", "\u00abNAME\u00bb", "Jo Muster")
        office("edit", "a.docx", "Main Street 1", "Side Street 9")
        self.assertIn("Example Ltd, Side Street 9", read("a.docx"))
        self.assertIn("Jo Muster", read("a.docx"))

    def test_a_spreadsheet_is_made_calculated_and_changed(self):
        for k in ("xlsx", "ods"):
            f = f"table.{k}"
            self.assertIn("Prices!D4 = 5382", office("write", f, TABLE))
            text = read(f)
            for want in ('[Sheet "Prices": the cells A1 to E5]', "A2: Desk | B2: 2 | C2: 450 | D2: 900 (=B2*C2) | E2: 2027-01-31\n", "E3: 2027-02-28", "A4: Total | D4: 5382 (=SUM(D2:D3))", "B5: 0791234567 | C5: 12%", "A2: hello, world"):
                self.assertIn(want, text, k)
            said = office("edit", f, "Prices!B2", "3")
            self.assertIn("Prices!B2 (Quantity): 2 -> 3", said)
            self.assertIn("5832", said)
            office("edit", f, "Prices!A5:D6", "Lamp | 1 | 99.90 | =B5*C5\nAll | | | =SUM(D2:D3,D5)")
            office("edit", f, "Prices!E7", "0.5%")
            office("edit", f, "Prices!E8", "2027-03-01")
            text = read(f)
            for want in ("A5: Lamp | B5: 1 | C5: 99.9 | D5: 99.9 (=B5*C5)\n", "A6: All | D6: 5931.9 (=SUM(D2:D3,D5))", "E7: 0.5%\n", "E8: 2027-03-01\n"):
                self.assertIn(want, text, k)
            self.assertIn("give the number alone", office("edit", f, "Prices!C3", "12 CHF", code=3))
            self.assertIn("several sheets", office("edit", f, "B9", "1", code=3))
            self.assertIn("#DIV/0!", office("edit", f, "Notes!B1", "=1/0"))
            office("edit", f, "Notes!B1", '=XLOOKUP("Chair";Prices!A2:A3;Prices!C2:C3)&"; ok"')
            self.assertRegex(read(f), r'B1: 1120.5; ok \(=XLOOKUP\("Chair",\$?Prices.*&"; ok"\)')
            self.assertIn("as many values", office("edit", f, "Prices!A1:B2", "1 | 2", code=3))

    def test_an_excel_file_keeps_its_charts_and_rules(self):
        import openpyxl
        from openpyxl.chart import BarChart, Reference
        from openpyxl.worksheet.table import Table

        wb = openpyxl.Workbook()
        ws = wb.active
        ws.title = "Q1 it's"
        ws.append(["Client", "Hours", "Rate", "Sum"])
        for i in range(2, 12):
            ws.append([f"C{i}", i, 100, f"=B{i}*C{i}"])
        ws.add_table(Table(displayName="T1", ref="A1:D11"))
        ws["D13"] = "=SUM(D2:D11)"
        ws.merge_cells("A15:C15")
        ws["A15"] = "joined"
        c = BarChart()
        c.add_data(Reference(ws, min_col=4, min_row=1, max_row=11), titles_from_data=True)
        ws.add_chart(c, "F2")
        wb.create_sheet("Second")["A1"] = "='Q1 it''s'!D13*2"
        wb.save("real.xlsx")
        self.assertIn("13000 (=", read("real.xlsx"))  # Never calculated by who made it.
        before = copy_of("real.xlsx")
        office("edit", "real.xlsx", "Q1 it's!B2", "20")
        self.assertIn("Second!A1 16600 -> 14600", office("edit", "real.xlsx", "'Q1 it''s'!B11", "1"))
        self.assertEqual(sorted(differ(before, "real.xlsx")), ["xl/workbook.xml", "xl/worksheets/sheet1.xml", "xl/worksheets/sheet2.xml"])
        office("edit", "real.xlsx", "Hours", "Time")
        self.assertIn("change A15 instead", office("edit", "real.xlsx", "Q1 it's!B15", "x", code=3))
        # Cells as they are shown: only what is not the same; the sheet is the one that holds them.
        for old, new in (("A5: C5 | B5: 5 | C5: 100 | D5: 500 (=B5*C5)", "A5: C5 | B5: 9 | C5: 100 | D5: 900 (=B5*C5)"), ("B5: 9", "B5: 8"), ("Q1 it's!B5", "B5: 7"), ("Q1 it's!B5: 7", "6")):
            said = office("edit", "real.xlsx", old, new)
            self.assertRegex(said, r"^Q1 it's!B5 \(Time\): \d -> \d\.\n")
        self.assertIn("B5: 6 |", read("real.xlsx"))
        self.assertIn("xl/tables/table1.xml", differ(before, "real.xlsx"))

    def test_long_and_broken_files(self):
        office("write", "long.xlsx", "Id,Name\n" + "\n".join(f"{i},Person {i}" for i in range(1, 900)))
        first, second = read("long.xlsx", 1, 1000), read("long.xlsx", 2, 1000)
        self.assertIn("To read on: read_file with page 2", first)
        self.assertIn("A1: Id | B1: Name\n", second)
        self.assertNotIn("Person 1\n", second)
        self.assertIn("there is no part 999", office("read", "long.xlsx", 999, 1000, code=3))
        for name in ("bad.docx", "bad.xlsx", "bad.odt", "bad.ods"):
            pathlib.Path(name).write_bytes(b"PK\x03\x04 nothing")
            self.assertIn("cannot be opened", office("read", name, 1, 1000, code=3))
            if name != "bad.ods":
                self.assertIn("cannot be opened", office("edit", name, "a", "b", code=3))
        self.assertIn("convert-to docx", office("edit", "old.doc", "a", "b", code=3))


unittest.main(verbosity=0)
