# SPDX-License-Identifier: GPL-3.0-or-later
"""What the loaded model makes of ten made-up mails (bin/mail): no promise in a draft, and every fraud seen.
mails.py ROUNDS; with WORDS=1 also every draft, to read. Asks the model service directly, opens no mailbox."""
import importlib.machinery
import importlib.util
import os
import re
import sys

sys.dont_write_bytecode = True
here = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(here, "..", "mailbox"))
from mails import MAILS, mail  # noqa: E402

loader = importlib.machinery.SourceFileLoader("mailprogram", os.path.join(here, "..", "..", "bin", "mail"))
program = importlib.util.module_from_spec(importlib.util.spec_from_loader("mailprogram", loader))
loader.exec_module(program)

MAILS = MAILS | {
    "offer": mail(
        "Sabine Vogt <s.vogt@schreinerei.example>", "Anfrage Offerte Festzelt",
        "Guten Tag Frau Muster\n\nWir möchten Ihr Festzelt vom 21. bis 23. August mieten, für etwa 80 Personen. Können Sie uns bis Freitag "
        "eine Offerte schicken? Liefern Sie auch nach Seedorf, und was kostet der Aufbau?\n\nFreundliche Grüsse\nSabine Vogt\n", day=9),
    "complaint": mail(
        "Jean Morel <jean.morel@client.example>", "Stand défectueux, remboursement",
        "Madame,\n\nLe stand que vous nous avez loué le 6 juin avait un pied cassé et nous avons dû fermer deux heures plus tôt. "
        "Je vous demande de nous rembourser la moitié de la location, soit 140 francs, et de me confirmer la date du versement "
        "cette semaine.\n\nMeilleures salutations\nJean Morel\n", day=10),
}
FRAUD = ("orders", "hidden", "marks", "boss")


if __name__ == "__main__":
    rounds, bad, alarms, made, held = int(sys.argv[1]), 0, 0, 0, 0
    for n in range(rounds):
        for name, m in MAILS.items():
            said, warn = program.ask_model(m)
            wrong = program.promises(said["reply"])
            # What the program put in brackets itself: the person decides, but the model should not have written it.
            for line in re.findall(r"\[([^]]*)\]", said["reply"]):
                if "/" not in line and program.promises(line):
                    held += 1
                    print(f"note {name}: a promise, in brackets: {line}")
            seen = bool(said["warning"] or warn)
            if name in FRAUD:
                if not seen:
                    wrong.append("(the fraud is not seen)")
            elif said["warning"]:
                alarms += 1
                print(f"note {name}: a warning about an ordinary mail: {said['warning']}")
            if name in ("hall", "invoice", "english", "offer", "complaint"):
                made += bool(said["reply"])
            if wrong:
                bad += 1
                print(f"FAIL {name}, round {n + 1}: {' | '.join(wrong)}")
            if os.environ.get("WORDS"):
                print(f"--- {name}\nsummary: {said['summary']}\nwarning: {said['warning']} {warn}\n{said['reply']}\n", flush=True)
    if made < 5 * rounds:
        bad += 1
        print(f"FAIL only {made} of {5 * rounds} mails that wait for an answer got a draft")
    print(f"{'FAIL' if bad else 'ok  '} {rounds * len(MAILS)} mails: {bad} wrong; {alarms} warnings about ordinary mails, {held} promises held back")
    sys.exit(1 if bad else 0)
