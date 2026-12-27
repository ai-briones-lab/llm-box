# SPDX-License-Identifier: GPL-3.0-or-later
# llm-box: Word, Excel and LibreOffice files for the model of a chat. The page's server hands
# this to python3 in the chat's own container (chatfiles.rs), where a stranger's file is taken
# apart beside nothing but that chat's folder, without a network.
#   read FILE PART SIZE     its text, a part of about SIZE letters at a time
#   write FILE CONTENT      a new file: a document from Markdown, a spreadsheet from a table
#   edit FILE OLD NEW       one piece of text, or cells, changed; all the rest stays as it is
# What the model should know is written out; exit code 3 says that it is a refusal.
import copy, csv, datetime, io, os, re, subprocess, sys, tempfile, time, zipfile

W = "{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"
S = "{http://schemas.openxmlformats.org/spreadsheetml/2006/main}"
R = "{http://schemas.openxmlformats.org/officeDocument/2006/relationships}"
PR = "{http://schemas.openxmlformats.org/package/2006/relationships}"
MC = "{http://schemas.openxmlformats.org/markup-compatibility/2006}"
SPACE = "{http://www.w3.org/XML/1998/namespace}space"
MOST_CELLS = 300_000
MOST_XML = 200 * 1024 * 1024
DOCUMENTS = (".docx", ".odt", ".pdf")


def no(why):
    print(why)
    sys.exit(3)


def kind(path):
    return os.path.splitext(path)[1].lower()


def xml(data):
    from lxml import etree

    return etree.fromstring(data, etree.XMLParser(resolve_entities=False, no_network=True))


def raw(tree):
    from lxml import etree

    return etree.tostring(tree, xml_declaration=True, encoding="UTF-8", standalone=True)


# ---------- LibreOffice ----------

def soffice(*args):
    profile = os.environ.get("LLM_BOX_OFFICE_PROFILE", "/tmp/llm-box-office")
    return ["soffice", "-env:UserInstallation=file://" + profile, "--headless", "--norestore", "--nologo", *args]


def convert(path, to, tmp):
    """The file in another format, in the folder `tmp`. None: LibreOffice cannot."""
    out = os.path.join(tmp, "out-" + to.split(":")[0])
    try:
        subprocess.run(soffice("--convert-to", to, "--outdir", out, os.path.abspath(path)),
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=50)
    except subprocess.TimeoutExpired:
        return None
    made = os.listdir(out) if os.path.isdir(out) else []
    return os.path.join(out, made[0]) if made else None


# ---------- The parts of a Word or Excel file ----------

class Parts:
    """A .docx or .xlsx: a zip of XML files. Those that are not touched are kept byte for byte."""

    def __init__(self, path):
        self.zip = zipfile.ZipFile(path)
        if sum(i.file_size for i in self.zip.infolist()) > MOST_XML:
            no(f"{path} is too large to be opened here. Tell the user so.")
        self.names = self.zip.namelist()
        self.new, self.gone = {}, set()

    def tree(self, name):
        return xml(self.new.get(name) or self.zip.read(name))

    def rels(self, name):
        folder, base = os.path.split(name)
        rels = f"{folder}/_rels/{base}.rels"
        out = {}
        if rels in self.names:
            for r in self.tree(rels):
                target = r.get("Target", "")
                target = target.lstrip("/") if target.startswith("/") else os.path.normpath(f"{folder}/{target}")
                out[r.get("Id")] = (r.get("Type", "").rsplit("/", 1)[-1], target)
        return out

    def save(self, path):
        tmp = path + ".llm-box-new"
        with zipfile.ZipFile(tmp, "w", zipfile.ZIP_DEFLATED) as z:
            for i in self.zip.infolist():
                if i.filename not in self.gone:
                    z.writestr(copy.copy(i), self.new[i.filename] if i.filename in self.new else self.zip.read(i))
        os.replace(tmp, path)


# ---------- Reading a document ----------

def inside(el, tag, stop):
    """Whether `el` stands in an element `tag` below `stop`."""
    el = el.getparent()
    while el is not None and el is not stop:
        if el.tag == tag:
            return True
        el = el.getparent()
    return False


def pieces(p):
    """The text of a paragraph, piece by piece: (element, text). Not what stands in a text box
    in it, nor what a tracked change took out."""
    out = []
    for el in p.iter(W + "t", W + "tab", W + "br", W + "cr", W + "noBreakHyphen"):
        if el.getparent().tag != W + "r" or inside(el, W + "p", p) or inside(el, W + "del", p) or inside(el, W + "moveFrom", p):
            continue
        out.append((el, el.text or "" if el.tag == W + "t" else "-" if el.tag == W + "noBreakHyphen" else " " if el.tag == W + "tab" else "\n"))
    return out


def text_of(p):
    return "".join(t for _, t in pieces(p)).strip()


class Styles:
    def __init__(self, parts):
        self.level, self.list = {}, set()
        if "word/styles.xml" not in parts.names:
            return
        for s in parts.tree("word/styles.xml").iter(W + "style"):
            i, name = s.get(W + "styleId"), s.find(W + "name")
            name = (name.get(W + "val") or "").lower() if name is not None else ""
            m = re.fullmatch(r"heading (\d)", name)
            if m:
                self.level[i] = int(m[1])
            elif name == "title":
                self.level[i] = 1
            if name.startswith("list") or s.find(f"{W}pPr/{W}numPr") is not None and not m:
                self.list.add(i)

    def of(self, p):
        """What Markdown puts before the paragraph."""
        style = p.find(f"{W}pPr/{W}pStyle")
        style = style.get(W + "val") if style is not None else None
        if style in self.level:
            return "#" * self.level[style] + " "
        if style in self.list or p.find(f"{W}pPr/{W}numPr") is not None:
            level = p.find(f"{W}pPr/{W}numPr/{W}ilvl")
            return "  " * int(level.get(W + "val") or 0 if level is not None else 0) + "- "
        return ""


def blocks(body, styles):
    for el in body:
        if el.tag == W + "p":
            text = text_of(el)
            if text:
                yield styles.of(el) + text
            # Text boxes stand in a paragraph, once for new programs and once for old ones.
            for box in el.iter(W + "txbxContent"):
                if not inside(box, MC + "Fallback", el) and not inside(box, W + "txbxContent", el):
                    yield from blocks(box, styles)
        elif el.tag == W + "tbl":
            rows = []
            for row in el.iterfind(W + "tr"):
                cells = [" / ".join(t for t in (text_of(p) for p in c.iter(W + "p")) if t).replace("\n", " / ").replace("|", "\\|")
                         for c in row.iter(W + "tc") if not inside(c, W + "tc", row)]
                rows.append("| " + " | ".join(cells) + " |")
                if len(rows) == 1:
                    rows.append("|" + " --- |" * len(cells))
            yield "\n".join(rows)
        elif el.tag in (W + "sdt", W + "sdtContent", W + "ins", W + "customXml"):
            yield from blocks(el, styles)


def document_text(path):
    parts = Parts(path)
    styles = Styles(parts)
    tree = parts.tree("word/document.xml")
    out, seen = [], set()
    for name in sorted(parts.names):
        m = re.fullmatch(r"word/(header|footer)\d*\.xml", name)
        text = " / ".join(blocks(parts.tree(name), styles)) if m else ""
        if text and text not in seen:
            seen.add(text)
            out.append(f"[At the {'top' if m[1] == 'header' else 'foot'} of the pages: {text}]")
    out += blocks(tree.find(W + "body"), styles)
    for name, what in (("word/footnotes.xml", "Footnote"), ("word/endnotes.xml", "Endnote"), ("word/comments.xml", "Comment")):
        if name in parts.names:
            for note in parts.tree(name):
                text = " ".join(blocks(note, styles))
                if text:
                    out.append(f"[{what}: {text}]")
    if any(True for _ in tree.iter(W + "del", W + "ins")):
        out.append("[This document has tracked changes: the text is shown as if they were accepted.]")
    pictures = sum(n.startswith("word/media/") for n in parts.names)
    if pictures:
        out.append(f"[Pictures in it, which are not shown: {pictures}. Nothing here reads them.]")
    return out


# ---------- Reading a spreadsheet ----------

def shown(value, fmt=""):
    if value is None:
        return ""
    if isinstance(value, bool):
        return "TRUE" if value else "FALSE"
    if isinstance(value, float):
        if "%" in fmt:
            return f"{value * 100:.10g}%"
        return f"{value:.12g}"
    if isinstance(value, datetime.datetime):
        return value.strftime("%Y-%m-%d" if value.time() == datetime.time() else "%Y-%m-%d %H:%M")
    return re.sub(r"\s*\n\s*", " / ", str(value)).replace("|", "\\|")


def load(path, values):
    import openpyxl

    return openpyxl.load_workbook(path, read_only=True, data_only=values)


def sheet_blocks(path, tmp):
    """For each sheet its title and its rows."""
    from openpyxl.utils import get_column_letter

    def rows_of(values):
        cells, out = 0, []
        for ws in load(path, values).worksheets:
            ws.reset_dimensions()
            rows = {}
            for row in ws.iter_rows():
                for c in row:
                    if c.value is not None:
                        cells += 1
                        rows.setdefault(c.row, {})[c.column] = (c.value, c.number_format or "")
                if cells > MOST_CELLS:
                    break
            out.append((ws.title, ws.sheet_state != "visible", rows))
        return out, cells > MOST_CELLS

    formulas, cut = rows_of(False)
    has = any(isinstance(v, str) and v.startswith("=") for _, _, rows in formulas for r in rows.values() for v, _ in r.values())
    if has:
        results, _ = rows_of(True)
        missing = all(
            c not in results[i][2].get(r, {})
            for i, (_, _, rows) in enumerate(formulas) for r, row in rows.items()
            for c, (v, _) in row.items() if isinstance(v, str) and v.startswith("="))
        if missing:  # Written by a program that does not calculate.
            made = convert(path, "xlsx", tmp)
            if made:
                path = made
                results, _ = rows_of(True)
    out = []
    for i, (title, hidden, rows) in enumerate(formulas):
        last = max((max(r) for r in rows.values()), default=0)
        if not rows:
            out.append((f"[Sheet \"{title}\": empty]", []))
            continue
        lines = []
        for n in sorted(rows):
            cells = []
            for c in sorted(rows[n]):
                v, fmt = rows[n][c]
                if not isinstance(v, (str, int, float, bool, datetime.datetime, datetime.date, datetime.time, type(None))):
                    v = "=" + str(getattr(v, "text", "") or "").lstrip("=")
                if isinstance(v, str) and v.startswith("=") and has:
                    got = results[i][2].get(n, {}).get(c, (None, ""))[0]
                    said = f"{shown(got, fmt)} ({v.replace('_xlfn.', '')})".replace("|", "\\|")
                else:
                    said = shown(v, fmt)
                # Each with its address: small models lose count of the columns otherwise.
                cells.append(f"{get_column_letter(c)}{n}: {said}")
            lines.append(" | ".join(cells))
        out.append((f"[Sheet \"{title}\"{', hidden' if hidden else ''}: the cells A1 to {get_column_letter(last)}{max(rows)}]", lines))
    return out, cut


def read(path, part, size):
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        k, source = kind(path), path
        if k in (".odt", ".doc", ".rtf", ".ott", ".dotx", ".docm"):
            source = path if zipfile.is_zipfile(path) and k in (".dotx", ".docm") else convert(path, "docx", tmp)
        elif k in (".ods", ".xls", ".ots"):
            source = convert(path, "xlsx", tmp)
        if not source:
            no(f"{path} cannot be opened: it may be damaged, or be protected with a password. Tell the user so.")
        chunks = []  # Parts of about `size` letters, cut between two blocks.
        now = ""
        def add(block, again=""):
            nonlocal now
            while block:
                room = size - len(now)
                if len(block) <= room:
                    now += block + "\n"
                    return
                if now.strip() and now != again:
                    chunks.append(now)
                    now = again
                    continue
                room = max(room, 200)
                now += block[:room]
                block = block[room:]
        if k in (".xlsx", ".xlsm", ".xltx", ".ods", ".xls", ".ots"):
            sheets, cut = sheet_blocks(source, tmp)
            for title, lines in sheets:
                add(title)
                again = "\n".join([title + " (goes on)", *lines[:1]]) + "\n"
                for line in lines:
                    add(line, again if len(again) < size / 2 else "")
                now += "\n"
            if cut:
                add("[The rest of this file is too long to be shown.]")
            hint = "To change cells: edit_file with the cell as oldText (B3, or Sheet!B3) and its new value as newText."
        else:
            last = ""
            for block in document_text(source):
                item = block.lstrip().startswith("- ")
                if last and not (item and last == "item"):
                    now += "\n"
                add(block)
                last = "item" if item else "text"
            hint = "To change it: edit_file, with the text of one paragraph or a whole row of a table as oldText."
        if now.strip():
            chunks.append(now)
        if not chunks:
            no(f"{path} holds no text.")
        if part > len(chunks):
            no(f"{path} has {len(chunks)} parts here: there is no part {part}.")
        print(chunks[part - 1].rstrip())
        if part < len(chunks):
            print(f"[Part {part} of {len(chunks)} is shown. To read on: read_file with page {part + 1}.]")
        if part == 1 and k not in (".doc", ".xls", ".rtf"):
            print(f"[{hint}]")


# ---------- Making a document ----------

INLINE = re.compile(r"(\*\*\*.+?\*\*\*|\*\*.+?\*\*|__.+?__|`[^`]+`|(?<![\w*])\*[^*\s][^*]*\*(?![\w*])|(?<!\w)_[^_\s][^_]*_(?!\w)|\[[^\]]+\]\([^)\s]+\))")


def runs(p, text, bold=False):
    text = re.sub(r"<br\s*/?>", "\n", text)
    for bit in INLINE.split(text):
        if not bit:
            continue
        r = None
        m = re.fullmatch(r"\[([^\]]+)\]\(([^)\s]+)\)", bit)
        if m:
            r = p.add_run(m[1] if m[1] == m[2] else f"{m[1]} ({m[2].removeprefix('mailto:')})")
        elif INLINE.fullmatch(bit):
            mark = re.match(r"\*{1,3}|_{1,2}|`", bit)[0]
            r = p.add_run(bit[len(mark):-len(mark)])
            if mark == "`":
                r.font.name = "Liberation Mono"
            r.bold = len(mark) >= 2 or None
            r.italic = mark in ("*", "_", "***") or None
        else:
            r = p.add_run(re.sub(r"\\([\\`*_|#\-\[\]().!>])", r"\1", bit))
        if bold:
            r.bold = True


def row_of(line):
    line = line.strip().removeprefix("|")
    if line.endswith("|") and not line.endswith("\\|"):
        line = line[:-1]
    return [c.strip().replace("\\|", "|") for c in re.split(r"(?<!\\)\|", line)]


RULE = re.compile(r"\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*")


def make_document(path, content):
    import docx
    from docx.enum.text import WD_ALIGN_PARAGRAPH as ALIGN
    from docx.oxml import OxmlElement
    from docx.oxml.ns import qn
    from docx.shared import Cm, Pt, RGBColor

    d = docx.Document()
    d.core_properties.author = d.core_properties.comments = ""
    s = d.sections[0]
    s.page_width, s.page_height = Cm(21), Cm(29.7)
    s.left_margin = s.right_margin = Cm(2.5)
    s.top_margin = s.bottom_margin = Cm(2.2)
    for name, size in (("Normal", 11), ("Title", 20), ("Heading 1", 16), ("Heading 2", 13), ("Heading 3", 11.5), ("Heading 4", 11)):
        st = d.styles[name]
        st.font.name, st.font.size = "Calibri", Pt(size)
        fonts = st.element.get_or_add_rPr().get_or_add_rFonts()
        for a in list(fonts.attrib):
            if a.endswith("Theme"):
                del fonts.attrib[a]
        for a in ("w:ascii", "w:hAnsi", "w:cs", "w:eastAsia"):
            fonts.set(qn(a), "Calibri")
        if name != "Normal":
            st.font.color.rgb = RGBColor(0x1F, 0x2A, 0x37)
    d.styles["Normal"].paragraph_format.space_after = Pt(8)

    def numbered_anew():
        """A list whose numbers start at 1 again."""
        numbering = d.part.numbering_part.element
        abstract = d.styles["List Number"].element.pPr.numPr.numId.val
        abstract = next(n for n in numbering.num_lst if n.numId == abstract).abstractNumId.val
        num = numbering.add_num(abstract)
        num.add_lvlOverride(ilvl=0).add_startOverride(1)
        return num.numId

    lines = content.replace("\r\n", "\n").split("\n")
    # The whole answer in a fence, as models like to write it.
    if lines and re.fullmatch(r"```(markdown|md)?\s*", lines[0]) and "```" in (x.strip() for x in lines[1:]):
        end = max(i for i, x in enumerate(lines) if x.strip() == "```")
        lines = lines[1:end] + lines[end + 1:]
    i, number = 0, None
    while i < len(lines):
        line = lines[i]
        i += 1
        if not line.strip():
            continue
        m = re.match(r"(#{1,6})\s+(.*?)\s*#*$", line)
        item = re.match(r"(\s*)([-*+•]|\d{1,3}[.)])\s+(.*)", line)
        if m:
            runs(d.add_heading("", min(len(m[1]), 4)), m[2].replace("**", ""))
        elif re.fullmatch(r"\s*([-*_])(\s*\1){2,}\s*", line):
            p = d.add_paragraph()
            border, bottom = OxmlElement("w:pBdr"), OxmlElement("w:bottom")
            for k, v in (("val", "single"), ("sz", "6"), ("space", "1"), ("color", "A0A0A0")):
                bottom.set(qn("w:" + k), v)
            border.append(bottom)
            p._p.get_or_add_pPr().append(border)
            continue
        elif line.lstrip().startswith("```"):
            code = []
            while i < len(lines) and not lines[i].lstrip().startswith("```"):
                code.append(lines[i])
                i += 1
            i += 1
            r = d.add_paragraph().add_run("\n".join(code))
            r.font.name, r.font.size = "Liberation Mono", Pt(9.5)
        elif item:
            deep = min(len(item[1].expandtabs(4)) // 2, 2)
            ordered = item[2][0].isdigit()
            style = ("List Number" if ordered else "List Bullet") + (f" {deep + 1}" if deep else "")
            p = d.add_paragraph(style=style)
            p.paragraph_format.space_after = Pt(3)
            if ordered and not deep:
                before = next((x for x in reversed(lines[:i - 1]) if x.strip()), "")
                if number is None or not re.match(r"\s*([-*+•]|\d{1,3}[.)])\s|\s{2,}\S", before):
                    number = numbered_anew()
                pr = p._p.get_or_add_pPr().get_or_add_numPr()
                pr.get_or_add_ilvl().val, pr.get_or_add_numId().val = 0, number
            runs(p, item[3])
            continue
        elif "|" in line and i < len(lines) and RULE.fullmatch(lines[i]) and "|" in lines[i]:
            head, marks = row_of(line), row_of(lines[i])
            i += 1
            rows = [head]
            while i < len(lines) and "|" in lines[i] and lines[i].strip():
                rows.append((row_of(lines[i]) + [""] * len(head))[:len(head)])
                i += 1
            t = d.add_table(len(rows), len(head), style="Table Grid")
            for r, row in enumerate(rows):
                for c, text in enumerate(row):
                    p = t.cell(r, c).paragraphs[0]
                    p.paragraph_format.space_after = Pt(2)
                    runs(p, text, bold=r == 0)
                    mark = marks[c] if c < len(marks) else ""
                    body = [x[c] for x in rows[1:] if x[c]]
                    if mark.endswith(":") and not mark.startswith(":") or mark.strip("-") == "" and body and all(NUMBER.fullmatch(re.sub(r"\s*(CHF|EUR|USD|€|\$|Fr\.)\s*", "", x.replace("*", ""))) for x in body):
                        p.alignment = ALIGN.RIGHT
                    elif mark.startswith(":") and mark.endswith(":"):
                        p.alignment = ALIGN.CENTER
            top = t.rows[0]._tr.get_or_add_trPr()
            top.append(OxmlElement("w:tblHeader"))
            d.add_paragraph().paragraph_format.space_after = Pt(4)
        else:
            # Lines that follow each other stay lines: an address, the end of a letter.
            block = [line.strip()]
            while i < len(lines) and lines[i].strip() and not re.match(r"\s*(#{1,6}\s|([-*+•]|\d{1,3}[.)])\s|```|\|)", lines[i]):
                block.append(lines[i].strip())
                i += 1
            p = d.add_paragraph()
            quote = all(x.startswith(">") for x in block)
            if quote:
                p.paragraph_format.left_indent = Cm(1)
            runs(p, "\n".join(x.lstrip("> ") if quote else x for x in block))
        number = None
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        made = os.path.join(tmp, "new.docx")
        d.save(made)
        if kind(path) != ".docx":
            made = convert(made, kind(path)[1:], tmp)
            if not made:
                no(f"{path} was not made: LibreOffice did not answer. A .docx file can be made without it.")
        put(made, path)


def put(made, path):
    with open(made, "rb") as f, open(path, "xb") as out:
        out.write(f.read())


# ---------- Values of cells ----------

NUMBER = re.compile(r"[-+]?(\d{1,3}(['’ \u00a0\u202f,]\d{3})+|\d+)(\.\d+)?%?|[-+]?\d+,\d{1,2}%?")
DATE = re.compile(r"(\d{4})-(\d\d)-(\d\d)|(\d{1,2})\.(\d{1,2})\.(\d{4})")


def outside_quotes(text, change):
    return "".join(b if i % 2 else change(b) for i, b in enumerate(re.split(r'("(?:[^"]|"")*")', text)))


def formula_of(text):
    """A formula as an Excel file keeps it: commas between two values, and the functions that
    came after the format with their mark, without which Excel does not know them."""
    late = r"(?<![\w.])(XLOOKUP|XMATCH|TEXTJOIN|CONCAT|IFS|SWITCH|MAXIFS|MINIFS|DAYS|IFNA)(?=\()"
    return outside_quotes(text, lambda b: re.sub(late, lambda m: "_xlfn." + m[1].upper(), b.replace(";", ","), flags=re.I))


def value_of(text):
    """What a person means who types this in a cell: (value, format). A number that is a name
    (a phone, an article number with zeros before it) stays text."""
    text = text.strip()
    if text.startswith("=") and len(text) > 1:
        return formula_of(text), None
    if text.upper() in ("TRUE", "FALSE"):
        return text.upper() == "TRUE", None
    m = DATE.fullmatch(text)
    if m:
        try:
            y, mo, da = (m[1], m[2], m[3]) if m[1] else (m[6], m[5], m[4])
            return datetime.datetime(int(y), int(mo), int(da)), "date"
        except ValueError:
            return text, None
    if NUMBER.fullmatch(text) and not re.match(r"[-+]?0\d", text) and not (text.startswith("+") and len(text) > 7):
        bare = text.rstrip("%")
        if re.fullmatch(r"[-+]?\d+,\d{1,2}", bare):
            bare = bare.replace(",", ".")
        bare = re.sub(r"['’ \u00a0\u202f,]", "", bare)
        if len(bare.lstrip("+-").replace(".", "")) <= 15:
            v = float(bare) if "." in bare else int(bare)
            if text.endswith("%"):
                return v / 100, "0.00%" if "." in bare else "0%"
            return v, "#,##0.00" if re.search(r"\.\d\d$", bare) else None
    return text, None


# ---------- Making a spreadsheet ----------

def make_sheet(path, content):
    import openpyxl
    from openpyxl.styles import Font, PatternFill
    from openpyxl.utils import get_column_letter

    lines = [x for x in content.replace("\r\n", "\n").split("\n") if not re.fullmatch(r"\s*```\w*\s*", x)]
    sheets, name = [], None
    now = []
    for line in lines + ["# "]:
        m = re.match(r"#{1,6}(\s+(.*?))?\s*#*$", line)
        if m:
            if any(x.strip() for x in now):
                sheets.append((name, now))
            name, now = (m[2] or "").strip(), []
        else:
            now.append(line)
    if not sheets:
        no("There is nothing to write: give the rows as a table (CSV, or Markdown with |).")
    wb = openpyxl.Workbook()
    wb.remove(wb.active)
    for n, (name, body) in enumerate(sheets, 1):
        body = [x for x in body if x.strip()]
        if any(RULE.fullmatch(x) and "|" in x for x in body) or all(x.lstrip().startswith("|") for x in body):
            rows = [row_of(x) for x in body if "|" in x and not (RULE.fullmatch(x) and "|" in x)]
        else:
            first = body[0]
            mark = max("\t;,|", key=lambda c: first.count(c))
            rows = [[c.strip() for c in r] for r in csv.reader(io.StringIO("\n".join(body)), delimiter=mark, skipinitialspace=True)]
        rows = [[re.sub(r"^\*\*(.*)\*\*$", r"\1", c) for c in r] for r in rows]
        title = re.sub(r"[\[\]:*?/\\']", " ", name or f"Sheet{n}").strip()[:31] or f"Sheet{n}"
        while title.lower() in (t.lower() for t in wb.sheetnames):
            title = title[:28] + f" {n}"
        ws = wb.create_sheet(title)
        width = {}
        for r, row in enumerate(rows, 1):
            for c, text in enumerate(row, 1):
                if text == "":
                    continue
                v, fmt = value_of(text)
                cell = ws.cell(r, c)
                cell.value = v
                if isinstance(v, str) and not v.startswith("="):
                    cell.data_type = "s"
                if fmt:
                    cell.number_format = "DD.MM.YYYY" if fmt == "date" else fmt
                width[c] = max(width.get(c, 0), 12 if str(text).startswith("=") else len(text))
        # A formula looks like the numbers above it.
        for r, row in enumerate(rows, 1):
            for c, text in enumerate(row, 1):
                if text.startswith("="):
                    near = [ws.cell(x, c).number_format for x in range(r - 1, 0, -1) if isinstance(ws.cell(x, c).value, (int, float))]
                    near += [ws.cell(r, x).number_format for x in range(c - 1, 0, -1) if isinstance(ws.cell(r, x).value, float)]
                    if near:
                        ws.cell(r, c).number_format = near[0]
        if len(rows) > 1 and all(isinstance(value_of(c)[0], str) and not c.startswith("=") for c in rows[0]):
            for c in range(1, len(rows[0]) + 1):
                ws.cell(1, c).font = Font(bold=True)
                ws.cell(1, c).fill = PatternFill("solid", fgColor="E8ECF1")
            ws.freeze_panes = "A2"
        for c, w in width.items():
            ws.column_dimensions[get_column_letter(c)].width = min(max(w + 2, 9), 60)
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        made = os.path.join(tmp, "new.xlsx")
        wb.save(made)
        book = Book(made)
        said = book.calculate(tmp)
        book.parts.save(made)
        if kind(path) == ".ods":
            made = convert(made, "ods", tmp)
            if not made:
                no(f"{path} was not made: LibreOffice did not answer. An .xlsx file can be made without it.")
        put(made, path)
        for line in said:
            print(line)


# ---------- Changing a document ----------

ALIKE = str.maketrans({"\u00a0": " ", "\u202f": " ", "\u2019": "'", "\u2018": "'", "\u201c": '"', "\u201d": '"', "\u2011": "-", "\n": " ", "\t": " "})


def plain(text):
    """What the model quotes, without the Markdown that reading put around it."""
    text = text.strip()
    text = re.sub(r"^(#{1,6}\s+|[-*•]\s+)", "", text)
    if text.startswith("|") and text.endswith("|") and text.count("|") == 2:
        text = text.strip("| ")
    return text.replace("**", "").replace("\\|", "|")


def set_text(el, text):
    el.text = text
    el.set(SPACE, "preserve")


def steps(old, new):
    """Word by word what makes `new` of `old`, the last first: (from, to, text). What stays
    the same keeps its own look, a bold word in the middle for one."""
    import difflib

    a, b = re.findall(r"\s+|[^\s]+", old), re.findall(r"\s+|[^\s]+", new)
    at = [0]
    for x in a:
        at.append(at[-1] + len(x))
    out = []
    for op, i, j, k, l in difflib.SequenceMatcher(None, [x.translate(ALIKE) for x in a], [x.translate(ALIKE) for x in b], False).get_opcodes():
        if op == "equal":
            continue
        start, end, text = at[i], at[j], "".join(b[k:l])
        if start == end:  # Only more words: they look like what stands before them.
            start, end, text = (at[i - 1], end, a[i - 1] + text) if i else (start, at[1], text + a[0])
        out.append((start, end, text))
    return out[::-1]


def swap(p, a, b, new):
    """The letters `a` to `b` of a paragraph become `new`; the element that holds it."""
    pos, first = 0, None
    for el, text in pieces(p):
        i, j = max(a - pos, 0), min(b - pos, len(text))
        pos += len(text)
        if i >= j:
            continue
        if el.tag == W + "t" and first is None:
            first = el
            set_text(el, text[:i] + new + text[j:])
        elif el.tag == W + "t":
            set_text(el, text[:i] + text[j:])
        else:
            if first is None and j == len(text):  # A tab or a line break, replaced by words.
                first = el.makeelement(W + "t")
                set_text(first, new)
                el.addnext(first)
            el.getparent().remove(el)
    return first


def replace_in(p, old, new, styles):
    whole = "".join(t for _, t in pieces(p))
    at = whole.translate(ALIKE).find(old)
    if at < 0:
        return
    end = at + len(old)
    lines = new.split("\n")
    # At the end of a paragraph more lines are more paragraphs, in the middle line breaks.
    ends_here = not whole[end:].strip()
    last_run = next((el for el, _ in reversed(pieces(p)) if el.tag == W + "t"), None)
    for a, b, text in steps(whole[at:end], lines[0] if ends_here else new):
        el = swap(p, at + a, at + b, text)
        while el is not None and "\n" in (el.text or ""):
            head, tail = el.text.split("\n", 1)
            set_text(el, head)
            br, t = p.makeelement(W + "br"), p.makeelement(W + "t")
            set_text(t, tail)
            el.addnext(br)
            br.addnext(t)
            el = t
    run = last_run.getparent() if last_run is not None else p.makeelement(W + "r")
    if ends_here and len(lines) > 1:
        # More paragraphs, looking like this one; after a heading, like the text that follows it.
        like, look = p, run.find(W + "rPr")
        if styles.of(p).startswith("#"):
            after = p.getnext()
            while after is not None and (after.tag != W + "p" or not text_of(after)):
                after = after.getnext()
            if after is not None:
                like = after
                look = next((r.find(W + "rPr") for r in after.iter(W + "r")), None)
            else:
                like, look = None, None
        last = p
        for line in lines[1:]:
            if not line.strip():
                continue
            fresh = p.makeelement(W + "p")
            if like is not None and like.find(W + "pPr") is not None:
                props = copy.deepcopy(like.find(W + "pPr"))
                for s in props.findall(W + "sectPr"):
                    props.remove(s)
                fresh.append(props)
            r = p.makeelement(W + "r")
            if look is not None:
                r.append(copy.deepcopy(look))
            t = p.makeelement(W + "t")
            set_text(t, plain(line))
            r.append(t)
            fresh.append(r)
            last.addnext(fresh)
            last = fresh
    parent = p.getparent()
    if not text_of(p) and not new.strip() and parent.tag != W + "tc" and not any(True for _ in p.iter(W + "drawing", W + "pict", W + "sectPr")):
        parent.remove(p)


def rows_asked(old, new):
    """Whole rows of a table, as read_file shows them: (cells of the old one, the new ones).
    None when a piece of text is meant."""
    if not old.strip().startswith("|") or old.count("|") < 2:
        return None
    if "\n" in old.strip():
        no("Give one row of a table at a time as oldText.")
    new = [x for x in new.strip().split("\n") if x.strip() and not (RULE.fullmatch(x) and "|" in x)]
    if new and any("|" not in x for x in new):
        no("oldText is a row of a table: newText must be the row too, with | between its cells.")
    clean = lambda line: [c.replace("**", "") for c in row_of(line)]
    return clean(old), [clean(x) for x in new]


def one_row(path, old, new, rows):
    """Which of `rows` (the texts of their cells) is meant, with every new one as long as it."""
    same = lambda a: re.sub(r"\s+", " ", a.translate(ALIKE)).strip()
    want = [same(c) for c in old]
    while len(want) > 1 and not want[-1]:
        want.pop()
    hits = [i for i, r in enumerate(rows) if [same(c) for c in r[:len(want)]] == want]
    if len(hits) != 1:
        exact = [i for i in hits if len(rows[i]) == len(old) and [same(c) for c in rows[i]] == [same(c) for c in old]]
        if len(exact) != 1:
            found(path, "|".join(["", *old, ""]), len(hits))
        hits = exact
    long = len(rows[hits[0]])
    if any(len(r) > long for r in new):
        no(f"This row has {long} cells, and newText has more. Nothing was changed.")
    return hits[0], [r + rows[hits[0]][len(r):] for r in new[:1]] + [r + [""] * (long - len(r)) for r in new[1:]]


def edit_row(path, old, new):
    parts = Parts(path)
    styles, tree = Styles(parts), parts.tree("word/document.xml")
    cells_of = lambda tr: [c for c in tr.iter(W + "tc") if not inside(c, W + "tc", tr)]
    text = lambda c: " / ".join(t for t in (text_of(p) for p in c.iter(W + "p")) if t).replace("\n", " / ")
    rows = [tr for tr in tree.iter(W + "tr") if not any(a.tag == MC + "Fallback" for a in tr.iterancestors())]
    at, new = one_row(path, old, new, [[text(c) for c in cells_of(tr)] for tr in rows])
    row = last = rows[at]
    if not new:
        if len(row.getparent().findall(W + "tr")) == 1:
            no("This is the only row of its table: it cannot be taken out.")
        row.getparent().remove(row)
    for n, texts in enumerate(new):
        if n:
            last.addnext(fresh := copy.deepcopy(row))
            last = fresh
        for i, (cell, words) in enumerate(zip(cells_of(last), texts)):
            if words == text(cell):
                continue
            p, *rest = cell.iter(W + "p")
            if rest and any(text_of(x) for x in rest):
                if n == 0:
                    no(f"The cell \"{text(cell)[:80]}\" has several paragraphs: change it by itself, with its text as oldText. Nothing was changed.")
                for x in rest:
                    x.getparent().remove(x)
            whole = "".join(t for _, t in pieces(p))
            if whole:
                replace_in(p, whole.translate(ALIKE), words, styles)
            elif words:
                # An empty cell is written like the cell above it, or as its paragraph says.
                above = last.getprevious()
                above = cells_of(above) if above is not None and above.tag == W + "tr" else []
                look = next((r.find(W + "rPr") for r in above[i].iter(W + "r")), None) if i < len(above) and rows[at - 1] is not rows[0] else None
                own = p.find(f"{W}pPr/{W}rPr")
                r, t = p.makeelement(W + "r"), p.makeelement(W + "t")
                if own is not None:
                    r.append(copy.deepcopy(own))
                    r[0].tag = W + "rPr"
                elif look is not None:
                    r.append(copy.deepcopy(look))
                set_text(t, words)
                r.append(t)
                p.append(r)
    parts.new["word/document.xml"] = raw(tree)
    parts.save(path)
    say_rows(new)


def say_rows(new):
    print("The row is taken out." if not new else "Now it reads:\n" + "\n".join("| " + " | ".join(r) + " |" for r in new[:10]))


def not_a_cell(old, new):
    if new.count("|") > 1 and "|" not in old:
        no("newText looks like a row of a table, and oldText is only the text of one cell. For a row, give the whole row as oldText, as read_file shows it: | one | two |. Nothing was changed.")


def edit_docx(path, old, new):
    asked = rows_asked(old, new)
    if asked:
        return edit_row(path, *asked)
    not_a_cell(old, new)
    parts = Parts(path)
    styles = Styles(parts)
    want = plain(old).translate(ALIKE)
    hits, trees = [], {}
    for name in parts.names:
        if re.fullmatch(r"word/(document|header\d*|footer\d*|footnotes|endnotes)\.xml", name):
            tree = trees[name] = parts.tree(name)
            for p in tree.iter(W + "p"):
                n = "".join(t for _, t in pieces(p)).translate(ALIKE).count(want)
                if n:
                    twin = any(a.tag == MC + "Fallback" for a in p.iterancestors())
                    hits.append((name, p, n, twin))
    found(path, old, sum(n for _, _, n, twin in hits if not twin))
    for name, p, _, _ in hits:
        replace_in(p, want, new.replace("**", "").strip("\n"), styles)
        parts.new[name] = raw(trees[name])
    parts.save(path)
    now = next((text_of(p) for _, p, _, twin in hits if not twin), "")
    if now:
        print("Now it reads: " + now[:400])


def found(path, old, n):
    if n == 0 and "\n" in old.strip():
        no(f"oldText was not found in {path}: give the text of one paragraph at a time, without line breaks.")
    if n == 0 and old.count("|") > 1:
        no(f"oldText was not found in {path}: give a whole row of the table as read_file shows it, or the text of one cell.")
    if n == 0:
        no(f"oldText was not found in {path}: it must be written as read_file shows it. Read the file again.")
    if n > 1:
        no(f"oldText is in {path} {n} times: take more of the text around it, so that it is there once.")


# ---------- Changing a spreadsheet ----------

CELL = re.compile(r"(?:(?:'((?:[^']|'')+)'|([^!:]+?))!)?\$?([A-Za-z]{1,3})\$?([1-9]\d{0,6})(?::\$?([A-Za-z]{1,3})\$?([1-9]\d{0,6}))?")


def column(letters):
    n = 0
    for c in letters.upper():
        n = n * 26 + ord(c) - 64
    return n


def letters(n):
    out = ""
    while n:
        n, r = divmod(n - 1, 26)
        out = chr(65 + r) + out
    return out


def addressed(text):
    """Cells as read_file shows them, "B3: 12 | C3: 24 (=B3*2)": (sheet or None, {address: value})."""
    sheet, out = None, {}
    for bit in re.split(r"(?<!\\)\||\n", text.strip().strip("|")):
        m = re.fullmatch(r"\s*(?:'((?:[^']|'')+)'!|([^!:|]+)!)?\$?([A-Za-z]{1,3})\$?([1-9]\d{0,6})\s*[:=]\s*(.*?)\s*", bit)
        if not m:
            return None, {}
        value = m[5].replace("\\|", "|")
        formula = re.fullmatch(r"[^(]*?\((=.*)\)", value)
        out[f"{m[3]}{m[4]}".upper()] = formula[1] if formula else value
        sheet = sheet or (m[1] or m[2] or "").replace("''", "'").strip() or None
    return sheet, out


def meant(path, names, seen, value):
    """The sheet of several that is meant when none is named: the one that holds these values."""
    points = {n: sum(value(n, ref) == text for ref, text in seen.items()) for n in names}
    best = max(points.values())
    hits = [n for n in names if points[n] == best]
    if best and len(hits) == 1:
        return hits[0]
    no(f"{path} has several sheets: say which one, like {names[0]}!B3. They are: {', '.join(names)}.")


def wanted(old, new):
    """The cells that are meant, with what goes in each: (sheet or None, [((row, column), text)],
    {address: what the model took for its value}). None: no cell is named."""
    was, now = addressed(old), addressed(new)
    one = CELL.fullmatch(old.strip())
    if one:  # A3:C5 is a range, not "C5" in A3.
        was = (None, {})
    if one and not one[5] and not now[1]:
        now = addressed(old.strip().rpartition("!")[2] + ": " + new.strip()) if "\n" not in new.strip() else now
    if one and not one[5] and list(now[1]) != [f"{one[3]}{one[4]}".upper()]:
        now = (None, {})
    if now[1] and (was[1] or one):
        cells = []
        for ref, text in now[1].items():
            if was[1].get(ref) != text:
                m = CELL.fullmatch(ref)
                cells.append(((int(m[4]), column(m[3])), text))
        for ref in was[1]:
            if ref not in now[1]:  # Left out of the row: emptied.
                m = CELL.fullmatch(ref)
                cells.append(((int(m[4]), column(m[3])), ""))
        if not cells:
            no("oldText and newText say the same: nothing was changed.")
        return was[0] or now[0] or (one and ((one[1] or one[2] or "").replace("''", "'") or None)), cells, was[1]
    if len(was[1]) == 1 and not now[1]:
        m = CELL.fullmatch(next(iter(was[1])))
        return was[0], [((int(m[4]), column(m[3])), new)], was[1]
    m = CELL.fullmatch(old.strip())
    if not m:
        return None
    top, left = int(m[4]), column(m[3])
    if m[5]:
        grid = [row_of(x) if "|" in x else x.split("\t") for x in new.strip("\n").split("\n")]
        grid = [r for r, x in zip(grid, new.strip("\n").split("\n")) if not (RULE.fullmatch(x) and "|" in x)]
        rows, cols = int(m[6]) - top + 1, column(m[5]) - left + 1
        if rows * cols > 2000 or rows < 1 or cols < 1:
            no(f"{old} is not a range that can be written at once.")
        if len(grid) == 1 and len(grid[0]) == rows and cols == 1:
            grid = [[x] for x in grid[0]]
        if new.strip() == "":
            grid = [[""] * cols for _ in range(rows)]
        if len(grid) != rows or any(len(r) != cols for r in grid):
            no(f"{old} is {rows} rows of {cols} cells: give as many values, each row on a line of its own and | between two cells.")
        cells = [((top + r, left + c), grid[r][c]) for r in range(rows) for c in range(cols)]
    else:
        cells = [((top, left), new)]
    return (m[1] or m[2] or "").replace("''", "'") or None, cells, {}


class Book:
    """An .xlsx file, changed in its XML: its charts, colours, widths and rules stay."""

    def __init__(self, path):
        self.path, self.parts = path, Parts(path)
        rels = self.parts.rels("xl/workbook.xml")
        self.book = self.parts.tree("xl/workbook.xml")
        self.sheets = [(s.get("name"), rels[s.get(R + "id")][1]) for s in self.book.iter(S + "sheet") if rels.get(s.get(R + "id"), ("",))[0] == "worksheet"]
        self.trees = {}
        self.shared = None

    def tree(self, name):
        if name not in self.trees:
            self.trees[name] = self.parts.tree(name)
        return self.trees[name]

    def cells(self, name):
        for c in self.tree(name).iter(S + "c"):
            yield c

    def text(self, c):
        """The value of a cell as it is kept."""
        v, t = c.find(S + "v"), c.get("t")
        if t == "inlineStr":
            return "".join(x.text or "" for x in c.iter(S + "t"))
        if v is None:
            return ""
        if t == "s":
            if self.shared is None:
                self.shared = ["".join(x.text or "" for x in si.iter(S + "t") if x.getparent().tag != S + "rPh") for si in self.parts.tree("xl/sharedStrings.xml").iter(S + "si")]
            return self.shared[int(v.text)]
        if t is None or t == "n":
            try:
                return f"{float(v.text):.12g}"
            except (TypeError, ValueError):
                pass
        return v.text or ""

    def sheet(self, name, seen):
        if name is None:
            full = [s for s in self.sheets if any(True for _ in self.cells(s[1]))]
            if len(full) > 1:
                def value(name, ref):
                    c = next((c for c in self.cells(dict(full)[name]) if c.get("r") == ref), None)
                    f = c.find(S + "f") if c is not None else None
                    return None if c is None else "=" + (f.text or "") if f is not None else self.text(c)

                name = meant(self.path, [n for n, _ in full], seen, value)
                return next(s for s in full if s[0] == name)
            if full:
                return full[0]
            return self.sheets[0]
        for s in self.sheets:
            if s[0].strip().lower() == name.strip().lower():
                return s
        no(f"{self.path} has no sheet {name}. Its sheets: {', '.join(n for n, _ in self.sheets)}.")

    def sort(self, style):
        """What the numbers of a look are shown as."""
        tree = self.tree("xl/styles.xml")
        n = tree.find(S + "cellXfs")[int(style or 0)].get("numFmtId", "0")
        code = next((f.get("formatCode") for f in tree.iter(S + "numFmt") if f.get("numFmtId") == n), "")
        code = re.sub(r'"[^"]*"|\\.|\[[^\]]*\]', "", code)
        if n in ("9", "10") or "%" in code:
            return "percent"
        return "date" if 14 <= int(n) <= 22 or 45 <= int(n) <= 47 or re.search("[dyDY]", code) else "number"

    def look(self, style, fmt):
        """The number of a look that is `style` with another number format."""
        tree = self.tree("xl/styles.xml")
        xfs = tree.find(S + "cellXfs")
        new = copy.deepcopy(xfs[int(style or 0)])
        if self.sort(style) == {"14": "date", "0": "number"}.get(fmt, "percent"):
            return style
        new.set("numFmtId", fmt)
        new.set("applyNumberFormat", "1")
        for i, x in enumerate(xfs):
            if raw(x) == raw(new):
                return str(i)
        xfs.append(new)
        xfs.set("count", str(len(xfs)))
        self.parts.new["xl/styles.xml"] = raw(tree)
        return str(len(xfs) - 1)

    def unshare(self, name, si):
        """Cells that share one formula get their own, before one of them changes."""
        from openpyxl.formula.translate import Translator

        same = [(c, f) for c in self.cells(name) if (f := c.find(S + "f")) is not None and f.get("t") == "shared" and f.get("si") == si]
        master = next(((c, f) for c, f in same if f.text), None)
        if not master:
            return
        text, origin = "=" + master[1].text, master[0].get("r")
        for c, f in same:
            f.text = Translator(text, origin=origin).translate_formula(c.get("r"))[1:]
            for a in ("t", "si", "ref"):
                f.attrib.pop(a, None)

    def set(self, sheet, row, col, text):
        name, part = sheet
        tree = self.tree(part)
        ref = f"{letters(col)}{row}"
        for m in tree.iter(S + "mergeCell"):
            a, _, b = m.get("ref").partition(":")
            a, b = CELL.fullmatch(a), CELL.fullmatch(b or a)
            if int(a[4]) <= row <= int(b[4]) and column(a[3]) <= col <= column(b[3]) and (row, col) != (int(a[4]), column(a[3])):
                no(f"{ref} belongs to a joined cell: change {a[0]} instead. Nothing was changed.")
        data = tree.find(S + "sheetData")
        line = above = None
        for r in data:
            n = int(r.get("r") or 0)
            if n < row:
                above = r
            elif n == row:
                line = r
        if line is None:
            line = data.makeelement(S + "row", r=str(row))
            above.addnext(line) if above is not None else data.insert(0, line)
        line.attrib.pop("spans", None)
        cell = before = None
        for c in line:
            n = column(re.match("[A-Z]+", c.get("r"))[0])
            if n < col:
                before = c
            elif n == col:
                cell = c
        fresh = cell is None
        if fresh:
            cell = data.makeelement(S + "c", r=ref)
            before.addnext(cell) if before is not None else line.insert(0, cell)
            # A new cell looks like the one above it.
            up = line.getprevious()
            up = next((c for c in up if c.get("r") == f"{letters(col)}{row - 1}"), None) if up is not None else None
            if up is not None and up.get("s") and row > 2:
                cell.set("s", up.get("s"))
        was, f = self.text(cell), cell.find(S + "f")
        said = ""
        if f is not None:
            if f.get("t") in ("array", "dataTable"):
                no(f"{ref} belongs to a formula that fills several cells: it cannot be changed here. Nothing was changed.")
            if f.get("t") == "shared":
                self.unshare(part, f.get("si"))
            said = f", which was the formula ={f.text}"
        value, fmt = value_of(text)
        number = cell.get("t") in (None, "n") and was != ""
        if number and isinstance(value, str) and not value.startswith("=") and re.match(r"[-+]?\d", value):
            no(f"{ref} holds a number ({was}), and \"{text}\" would be text, which formulas cannot count: give the number alone. Nothing was changed.")
        for child in list(cell):
            cell.remove(child)
        cell.attrib.pop("t", None)
        def put(tag, text, parent=cell):
            el = parent.makeelement(S + tag)
            el.text = text
            parent.append(el)
            return el
        if text.strip() == "":
            pass
        elif isinstance(value, bool):
            cell.set("t", "b")
            put("v", str(int(value)))
        elif isinstance(value, str) and value.startswith("="):
            put("f", value[1:])
        elif isinstance(value, str):
            cell.set("t", "inlineStr")
            set_text(put("t", text, put("is", None)), text)
        else:
            if isinstance(value, datetime.datetime):
                value, fmt = (value - datetime.datetime(1899, 12, 30)).days, "14"
                if any(p.get("date1904") in ("1", "true") for p in self.book.iter(S + "workbookPr")):
                    value -= 1462
            else:
                fmt = {"0%": "9", "0.00%": "10"}.get(fmt)
            put("v", repr(value))
            if not fmt:
                # 99.9 in a cell of percentages or dates is meant as it is written.
                sort = self.sort(cell.get("s"))
                if sort == "date" or sort == "percent" and abs(value) > 1:
                    fmt = "0"
            if fmt:
                cell.set("s", self.look(cell.get("s"), fmt))
        # The heads of a table are kept twice.
        for kind_, target in self.parts.rels(part).values():
            if kind_ == "table" and value != "" and isinstance(value, str):
                table = self.tree(target)
                a = CELL.fullmatch(table.get("ref"))
                if int(a[4]) == row and column(a[3]) <= col <= column(a[5] or a[3]) and table.get("headerRowCount") != "0":
                    list(table.find(S + "tableColumns"))[col - column(a[3])].set("name", text)
                    self.parts.new[target] = raw(table)
        d = tree.find(S + "dimension")
        if d is not None:
            tree.remove(d)
        # With the head of its column, so that a wrong column is seen.
        top = next((c for r in data if r.get("r") == "1" for c in r if c.get("r") == f"{letters(col)}1"), None)
        head = f" ({self.text(top)[:40]})" if top is not None and row > 1 and self.text(top) else ""
        return f"{name}!{ref}{head}: {was or 'empty'} -> {text.strip() or 'empty'}{said}"

    def calculate(self, tmp, before=None):
        """Has LibreOffice calculate, and keeps the results beside the formulas, as Excel does:
        who only looks at the file (a preview, this program) sees them. Returns what to say."""
        formulas = [(name, c) for name, part in self.sheets for c in self.cells(part) if c.find(S + "f") is not None]
        rels = "xl/_rels/workbook.xml.rels"
        for name in [n for n in self.parts.names if n == "xl/calcChain.xml"]:
            self.parts.gone.add(name)
            tree = self.parts.tree(rels)
            for r in [r for r in tree if r.get("Target", "").endswith("calcChain.xml")]:
                tree.remove(r)
            self.parts.new[rels] = raw(tree)
            types = self.parts.tree("[Content_Types].xml")
            for t in [t for t in types if t.get("PartName") == "/xl/calcChain.xml"]:
                types.remove(t)
            self.parts.new["[Content_Types].xml"] = raw(types)
        if formulas:
            calc = self.book.find(S + "calcPr")
            if calc is None:
                calc = self.book.makeelement(S + "calcPr")
                after = [e for e in self.book if e.tag in (S + "sheets", S + "functionGroups", S + "externalReferences", S + "definedNames")]
                after[-1].addnext(calc)
            calc.set("fullCalcOnLoad", "1")
            self.parts.new["xl/workbook.xml"] = raw(self.book)
        old = {(name, c.get("r")): self.text(c) for name, c in formulas}
        # Without the old results, which LibreOffice would believe.
        for _, c in formulas:
            for x in c.findall(S + "v"):
                c.remove(x)
            c.attrib.pop("t", None)
        self.flush()
        if not formulas:
            return []
        half = os.path.join(tmp, "half.xlsx")
        self.parts.save(half)
        made = convert(half, "xlsx", tmp)
        results = {}
        if made:
            # The names of long or odd sheets can differ after LibreOffice: by their order.
            for (name, _), ws in zip(self.sheets, load(made, True).worksheets):
                ws.reset_dimensions()
                need = {r for n, r in old if n == name}
                for row in ws.iter_rows():
                    for c in row:
                        if c.value is not None and c.coordinate in need:
                            results[name, c.coordinate] = c.value
        changed, errors, unknown = [], [], []
        for name, c in formulas:
            key = (name, c.get("r"))
            v = results.get(key)
            if v is None:
                continue
            if v == "#NAME?" and old[key] and not old[key].startswith("#"):
                unknown.append(f"{name}!{key[1]}")  # A function only Excel knows.
                continue
            if isinstance(v, datetime.datetime):
                v = (v - datetime.datetime(1899, 12, 30)).total_seconds() / 86400
            if isinstance(v, (datetime.time, datetime.timedelta)):
                continue
            if isinstance(v, bool):
                c.set("t", "b")
            elif isinstance(v, str):
                c.set("t", "e" if re.fullmatch(r"#[A-Z0-9/]+[!?]?", v) else "str")
            el = c.makeelement(S + "v")
            el.text = str(int(v)) if isinstance(v, bool) else v if isinstance(v, str) else repr(v)
            c.append(el)
            now, where = self.text(c), f"{name}!{key[1]}"
            if c.get("t") == "e":
                errors.append(f"{where} (={c.find(S + 'f').text}) gives {now}")
            elif before is None or old[key] != now:
                changed.append(f"{where} = {now}" if before is None or not old[key] else f"{where} {old[key]} -> {now}")
        self.flush()
        said = []
        if changed:
            more = f", and {len(changed) - 12} more" if len(changed) > 12 else ""
            said.append(("Calculated: " if before is None else "Changed with it: ") + "; ".join(changed[:12]) + more + ".")
        if errors:
            said.append("These formulas give an error, look at them again: " + "; ".join(errors[:8]) + ".")
        if unknown:
            said.append("Not calculated here, only by the program that opens the file: " + ", ".join(unknown[:12]) + ".")
        if not made:
            said.append("The formulas were not calculated here: the program that opens the file does it.")
        return said

    def flush(self):
        for _, part in self.sheets:
            if part in self.trees:
                self.parts.new[part] = raw(self.trees[part])


def edit_xlsx(path, old, new):
    book = Book(path)
    asked = wanted(old, new)
    if asked:
        sheet = book.sheet(asked[0], asked[2])
        cells = asked[1]
    else:
        want = old.strip().translate(ALIKE)
        hits = [(s, c) for s in book.sheets for c in book.cells(s[1]) if book.text(c).strip().translate(ALIKE) == want and c.find(S + "f") is None]
        if len(hits) != 1:
            no((f"No cell of {path} holds exactly this. " if not hits else f"{len(hits)} cells of {path} hold this. ") + "Give the cell as oldText, like B3 or Sheet!B3, and its new value as newText.")
        sheet = hits[0][0]
        m = CELL.fullmatch(hits[0][1].get("r"))
        cells = [((int(m[4]), column(m[3])), new)]
    said = [book.set(sheet, row, col, text) for (row, col), text in cells]
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        after = book.calculate(tmp, before=True)
        book.parts.save(path)
    print("; ".join(said[:12]) + (f", and {len(said) - 12} more" if len(said) > 12 else "") + ".")
    for line in after:
        print(line)


# ---------- Changing a LibreOffice file: LibreOffice does it, in its own format ----------

def with_office(path, work):
    import uno
    from com.sun.star.beans import PropertyValue

    pipe = f"llmbox{os.getpid()}"
    office = subprocess.Popen(soffice(f"--accept=pipe,name={pipe};urp;"), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        here = uno.getComponentContext()
        find = here.ServiceManager.createInstanceWithContext("com.sun.star.bridge.UnoUrlResolver", here)
        for _ in range(200):
            try:
                there = find.resolve(f"uno:pipe,name={pipe};urp;StarOffice.ComponentContext")
                break
            except Exception:
                time.sleep(0.2)
        else:
            no(f"{path} was not changed: LibreOffice did not answer.")
        desktop = there.ServiceManager.createInstanceWithContext("com.sun.star.frame.Desktop", there)
        doc = desktop.loadComponentFromURL(uno.systemPathToFileUrl(os.path.abspath(path)), "_blank", 0, (PropertyValue("Hidden", 0, True, 0),))
        if doc is None:
            no(f"{path} cannot be opened: it may be damaged, or be protected with a password. Tell the user so.")
        try:
            said = work(doc)
            doc.store()
        finally:
            doc.close(True)
        for line in said:
            print(line)
    finally:
        office.kill()


def edit_odt(path, old, new):
    import uno  # noqa: it makes the next line possible
    asked = rows_asked(old, new)
    if asked:
        return edit_odt_row(path, *asked)
    not_a_cell(old, new)
    from com.sun.star.text.ControlCharacter import PARAGRAPH_BREAK

    alike = {" ": "(?:[ \u00a0\u202f\t]|\\n)", "'": "['\u2018\u2019]", '"': '["\u201c\u201d]', "-": "[-\u2011]"}
    want = "".join(alike.get(c, re.escape(c)) for c in plain(old).translate(ALIKE))

    def work(doc):
        search = doc.createSearchDescriptor()
        search.SearchRegularExpression = True
        search.SearchCaseSensitive = True
        search.SearchString = want
        hits = doc.findAll(search)
        found(path, old, hits.Count)
        hit = hits.getByIndex(0)
        lines = [x for x in new.replace("**", "").strip("\n").split("\n")]
        text = hit.getText()
        for a, b, words in steps(hit.getString(), lines[0]):
            at = text.createTextCursorByRange(hit.getStart())
            at.goRight(a, False)
            at.goRight(b - a, True)
            at.setString(words)
        at = text.createTextCursorByRange(hit.getStart())
        at.goRight(len(lines[0]), False)
        for line in lines[1:]:
            if line.strip():
                text.insertControlCharacter(at, PARAGRAPH_BREAK, False)
                text.insertString(at, plain(line), False)
        return []

    with_office(path, work)


def edit_odt_row(path, old, new):
    def work(doc):
        rows = []
        for table in doc.TextTables:
            cells = {}
            for name in table.CellNames:
                if "." not in name:  # A cell that was split holds more, with names like B2.1.1.
                    m = CELL.fullmatch(name)
                    cells.setdefault(int(m[4]), []).append(table.getCellByName(name))
            rows += [(table, n, cells[n]) for n in sorted(cells)]
        text = lambda c: " / ".join(x.strip() for x in c.String.split("\n") if x.strip())
        at, lines = one_row(path, old, new, [[text(c) for c in cells] for _, _, cells in rows])
        table, n, cells = rows[at]
        if not lines:
            if table.Rows.Count == 1:
                no("This is the only row of its table: it cannot be taken out.")
            table.Rows.removeByIndex(n - 1, 1)
        if len(lines) > 1:
            table.Rows.insertByIndex(n, len(lines) - 1)
        for k, texts in enumerate(lines):
            for i, words in enumerate(texts):
                cell = table.getCellByPosition(i, n - 1 + k)
                if words != text(cell):
                    cell.setString(words)
        say_rows(lines)
        return []

    with_office(path, work)


def edit_ods(path, old, new):
    asked = wanted(old, new)
    if not asked:
        no("Give the cell as oldText, like B3 or Sheet!B3, and its new value as newText.")

    def formula(text):
        # As LibreOffice writes it: ; between two values, Sheet.A1.
        return outside_quotes(text.replace("_xlfn.", ""), lambda b: re.sub(r"('[^']+'|[A-Za-z_]\w*)!(?=\$?[A-Za-z]{1,3}\$?\d)", r"$\1.", b).replace(",", ";"))

    def work(doc):
        names = list(doc.Sheets.ElementNames)
        name, cells, seen = asked
        if name is None and len(names) > 1:
            def value(name, ref):
                c = doc.Sheets.getByName(name).getCellRangeByName(ref).getCellByPosition(0, 0)
                return c.Formula if c.Formula.startswith("=") else f"{c.Value:.12g}" if c.Type.value == "VALUE" else c.String

            name = meant(path, names, seen, value)
        name = next((n for n in names if n.strip().lower() == (name or names[0]).strip().lower()), None)
        if name is None:
            no(f"{path} has no sheet {asked[0]}. Its sheets: {', '.join(names)}.")
        sheet, said = doc.Sheets.getByName(name), []
        def results():
            out = {}
            for n in names:
                ranges = doc.Sheets.getByName(n).queryContentCells(16)  # Formulas.
                e = ranges.Cells.createEnumeration()
                while e.hasMoreElements():
                    c = e.nextElement()
                    a = c.CellAddress
                    out[f"{n}!{letters(a.Column + 1)}{a.Row + 1}"] = (c.String, c.getError())
            return out
        def look(c, sort):
            formats = doc.NumberFormats
            if not formats.getByKey(c.NumberFormat).Type & sort:
                c.NumberFormat = formats.getStandardFormat(sort, c.CharLocale)
        before = results()
        for (row, col), text in cells:
            c = sheet.getCellByPosition(col - 1, row - 1)
            was = c.Formula if c.Formula.startswith("=") else c.String
            value, fmt = value_of(text)
            if c.Type.value == "VALUE" and isinstance(value, str) and not value.startswith("=") and re.match(r"[-+]?\d", value):
                no(f"{letters(col)}{row} holds a number ({was}), and \"{text}\" would be text, which formulas cannot count: give the number alone. Nothing was changed.")
            if isinstance(value, bool):
                c.setFormula("=TRUE()" if value else "=FALSE()")
            elif isinstance(value, datetime.datetime):
                c.setFormula(value.strftime("%Y-%m-%d"))
                look(c, 2)  # DATE
            elif isinstance(value, str) and value.startswith("="):
                c.setFormula(formula(value))
            elif isinstance(value, str):
                c.setString(text)
            else:
                percent = fmt in ("0%", "0.00%")
                c.setValue(value)
                sort = doc.NumberFormats.getByKey(c.NumberFormat).Type
                if percent:
                    look(c, 128)  # PERCENT
                elif sort & 6 or sort & 128 and abs(value) > 1:
                    look(c, 16)  # NUMBER: 99.9 in a cell of percentages is meant as it is written.
            head = sheet.getCellByPosition(col - 1, 0).String[:40] if row > 1 else ""
            said.append(f"{name}!{letters(col)}{row}{f' ({head})' if head else ''}: {was or 'empty'} -> {text.strip() or 'empty'}")
        doc.calculateAll()
        after = results()
        moved = [f"{k} {before[k][0]} -> {v}" if k in before else f"{k} = {v}" for k, (v, e) in after.items() if not e and before.get(k, ("",))[0] != v]
        wrong = [f"{k} gives {v}" for k, (v, e) in after.items() if e]
        out = ["; ".join(said[:12]) + "."]
        if moved:
            out.append("Changed with it: " + "; ".join(moved[:12]) + ".")
        if wrong:
            out.append("These formulas give an error, look at them again: " + "; ".join(wrong[:8]) + ".")
        return out

    with_office(path, work)


# ---------- What is asked ----------

def main(what, path, *more):
    os.environ.setdefault("HOME", "/tmp")
    k = kind(path)
    try:
        import docx, lxml, openpyxl  # noqa
    except ImportError:
        print("This box has no programs yet for Word, Excel and LibreOffice files. Tell the user so: whoever looks after the box can update it (llm-box update).")
        sys.exit(3)
    if what == "read":
        try:
            read(path, int(more[0]), int(more[1]))
        except (zipfile.BadZipFile, KeyError, SyntaxError, ValueError, TypeError) as e:
            print(e, file=sys.stderr)
            no(f"{path} cannot be opened: it is damaged, protected with a password, or not the kind of file its name says. Tell the user so.")
    elif what == "write":
        if os.path.lexists(path):
            stem = os.path.splitext(path)[0]
            n = next(n for n in range(2, 1000) if not os.path.lexists(f"{stem}-{n}{k}"))
            no(f"{path} is there already, and writing it anew would lose its look. To change a part of it: edit_file. For a whole new version: write_file with another name, like {os.path.relpath(stem)}-{n}{k}.")
        os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
        (make_document if k in DOCUMENTS else make_sheet)(path, more[0])
    else:
        do = {".docx": edit_docx, ".docm": edit_docx, ".xlsx": edit_xlsx, ".xlsm": edit_xlsx, ".odt": edit_odt, ".ods": edit_ods}.get(k)
        if not do:
            to = {".doc": "docx", ".rtf": "docx", ".xls": "xlsx"}.get(k)
            no(f"A {k} file cannot be changed here." + (f" Make a copy as .{to} first, with run_command: soffice --headless --convert-to {to} FILE, and change that." if to else ""))
        try:
            do(path, *more)
        except (zipfile.BadZipFile, KeyError, SyntaxError) as e:
            print(e, file=sys.stderr)
            no(f"{path} cannot be opened: it is damaged, protected with a password, or not the kind of file its name says. Tell the user so.")


if __name__ == "__main__":
    main(*sys.argv[1:])
