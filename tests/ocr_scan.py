# SPDX-License-Identifier: GPL-3.0-or-later
# ocr_scan.py OUT.pdf PAGE.pgm: a PDF of four pictures and no text, as a scanner writes it: the
# page on grey paper with some noise, then on its side, upside down, and an empty page.
# ocr_scan.py OUT.pdf PAGE.pgm 1: only the first of them.
import random
import sys
import zlib

_, size, _, dots = open(sys.argv[2], "rb").read().split(b"\n", 3)
w, h = map(int, size.split())
random.seed(1)
noise = [random.gauss(0, 8) for _ in range(9973)]
page = bytes(max(0, min(255, int(50 + v * 0.7 + noise[i % 9973]))) for i, v in enumerate(dots))
side = b"".join(page[x::w][::-1] for x in range(w))
pictures = [(w, h, page), (h, w, side), (w, h, page[::-1]), (w, h, b"\xf0" * (w * h))]
pictures = pictures[:int(sys.argv[3]) if len(sys.argv) > 3 else None]

objects = [b"<</Type/Catalog/Pages 2 0 R>>", b""]
kids = []


def add(body):
    objects.append(body)
    return len(objects)


for w, h, dots in pictures:
    data = zlib.compress(dots)
    picture = add(b"<</Type/XObject/Subtype/Image/Width %d/Height %d/ColorSpace/DeviceGray/BitsPerComponent 8"
                  b"/Filter/FlateDecode/Length %d>>stream\n%s\nendstream" % (w, h, len(data), data))
    draw = b"%d 0 0 %d 0 0 cm /I Do" % (w // 2, h // 2)
    content = add(b"<</Length %d>>stream\n%s\nendstream" % (len(draw), draw))
    kids.append(add(b"<</Type/Page/Parent 2 0 R/MediaBox[0 0 %d %d]/Contents %d 0 R/Resources<</XObject<</I %d 0 R>>>>>>"
                    % (w // 2, h // 2, content, picture)))
objects[1] = b"<</Type/Pages/Count %d/Kids[%s]>>" % (len(kids), b" ".join(b"%d 0 R" % k for k in kids))
out, at = b"%PDF-1.4\n", []
for i, body in enumerate(objects, 1):
    at.append(len(out))
    out += b"%d 0 obj\n%s\nendobj\n" % (i, body)
table = b"".join(b"%010d 00000 n \n" % a for a in at)
out += b"xref\n0 %d\n0000000000 65535 f \n%strailer<</Size %d/Root 1 0 R>>\nstartxref\n%d\n%%%%EOF\n" % (
    len(at) + 1, table, len(at) + 1, len(out))
open(sys.argv[1], "wb").write(out)
