#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Made-up papers and figures for tests/model/uses.mjs, and the answers they hold. Runs in the agent's container.
papers.py make DIR | papers.py look FILE (what stands in a document or, calculated, in a workbook, as JSON)"""
import csv, datetime, json, os, random, subprocess, sys, tempfile

import docx
import openpyxl

ARTICLES = """Nom et siège|L'association « Les Tilleuls » est une association au sens des articles 60 et suivants du Code civil suisse. Son siège est à Lutry. Sa durée est illimitée.
But|L'association soutient les familles du quartier. Elle organise des repas, des cours et des sorties. Elle ne poursuit aucun but lucratif et reste neutre sur les plans politique et religieux.
Membres|Toute personne âgée de 16 ans révolus peut devenir membre. La demande se fait par écrit auprès du comité, qui répond dans les 45 jours. Un refus n'a pas à être motivé.
Membres d'honneur|L'assemblée générale peut nommer 5 membres d'honneur au plus. Ils ne paient pas de cotisation, mais gardent le droit de vote.
Démission|Un membre peut démissionner pour la fin d'une année civile, moyennant un préavis de 3 mois. La cotisation de l'année en cours reste due.
Exclusion|Le comité peut exclure un membre qui nuit à l'association ou qui n'a pas payé sa cotisation malgré 2 rappels. Le membre exclu peut recourir devant l'assemblée générale dans les 30 jours.
Cotisations|La cotisation annuelle est de 80 francs pour une personne seule et de 120 francs pour une famille. Les moins de 25 ans paient la moitié. Elle est payable jusqu'au 31 mars.
Ressources|Les ressources proviennent des cotisations, des dons, des legs, des subventions et du produit des manifestations. Un don de plus de 5'000 francs doit être accepté par le comité.
Responsabilité|Seule la fortune sociale répond des dettes de l'association. La responsabilité personnelle des membres est exclue, sauf en cas de faute grave.
Organes|Les organes sont l'assemblée générale, le comité et l'organe de contrôle. Nul ne peut siéger à la fois au comité et à l'organe de contrôle.
Assemblée générale|L'assemblée générale ordinaire se réunit une fois par an, au plus tard le 30 avril. Le comité envoie la convocation et l'ordre du jour au moins 20 jours à l'avance.
Assemblée extraordinaire|Une assemblée extraordinaire a lieu si le comité le décide ou si un cinquième des membres le demande. Elle doit alors se tenir dans les 60 jours.
Compétences|L'assemblée générale approuve les comptes et le budget, donne décharge au comité, élit la présidence et fixe les cotisations. Elle est seule à pouvoir modifier les statuts.
Votes|Chaque membre dispose d'une voix. Le vote par procuration n'est pas admis. En cas d'égalité, la voix de la présidente ou du président est prépondérante.
Majorités|Les décisions se prennent à la majorité simple des voix exprimées. Une modification des statuts exige les deux tiers des membres présents. Les abstentions ne comptent pas.
Comité|Le comité se compose de 5 à 9 membres, élus pour 2 ans et rééligibles 3 fois de suite. Il se constitue lui-même, à l'exception de la présidence.
Séances du comité|Le comité siège au moins 6 fois par an. Il ne peut décider valablement que si la moitié de ses membres sont présents.
Travail bénévole|Les membres du comité travaillent bénévolement. Seuls leurs frais effectifs sont remboursés, sur présentation des pièces, jusqu'à 400 francs par an et par personne.
Dépenses|Le comité peut engager une dépense hors budget de 3'000 francs au plus. Au-delà, l'accord de l'assemblée générale est nécessaire.
Signature|L'association est engagée par la signature collective à deux, dont celle de la présidence ou de la trésorerie. Pour la banque en ligne, une limite de 1'500 francs par jour s'applique.
Contrôle des comptes|L'assemblée élit 2 vérificateurs et 1 suppléant pour une durée de 3 ans. Ils remettent leur rapport écrit au moins 10 jours avant l'assemblée.
Protection des données|Les adresses des membres ne sont jamais transmises à des tiers. Les données d'une personne qui a quitté l'association sont effacées après 12 mois, à moins que la loi n'exige de les garder.
Dissolution|La dissolution demande la majorité des trois quarts des membres présents. L'actif restant va à une institution suisse exonérée d'impôt et poursuivant un but semblable ; il n'est en aucun cas réparti entre les membres.
Entrée en vigueur|Les présents statuts ont été adoptés le 18 avril 2026. Ils remplacent ceux du 9 mai 2011 et entrent en vigueur immédiatement.""".split("\n")

# Two decisions a month, each with an amount or a number that stands nowhere else.
DECISIONS = """achat de 40 chaises pliantes pour 2'360 francs|location de la salle du Cèdre pour 185 francs par soirée
subvention de 7'450 francs demandée à la commune|budget de la fête d'été fixé à 14'200 francs
cours de français confié à Mme Rochat pour 3'915 francs|abonnement de parking résilié, soit 640 francs d'économie
remplacement du four pour 1'875 francs|prêt sans intérêt de 2'900 francs au club de lecture
sortie au Jura, participation de 35 francs par adulte|assurance responsabilité civile changée, prime de 512 francs
engagement d'un comptable pour 1'340 francs par an|collecte de Noël, objectif de 9'600 francs
réparation du toit du cabanon pour 4'780 francs|achat d'un projecteur pour 729 francs
stage d'été limité à 28 enfants|indemnité de 1'150 francs à l'animatrice du stage
bibliothèque ouverte, fonds de départ de 830 francs|don de 2'075 francs à la cuisine solidaire
nouveau site internet pour 5'260 francs|affiches imprimées à 450 exemplaires
jardin partagé, 17 parcelles attribuées|clôture du jardin pour 3'385 francs
défibrillateur acheté pour 1'990 francs|marché de Noël, 22 stands acceptés""".split("\n")
MONTHS = "janvier février mars avril mai juin juillet août septembre octobre novembre décembre".split()
TALK = """La présidente rappelle que {a} avait été évoqué lors d'une séance précédente et que plusieurs familles attendent une réponse claire.
{n} estime que le calendrier est serré, surtout à cause des vacances scolaires, et propose de répartir les tâches entre davantage de bénévoles.
{n} demande si d'autres offres ont été comparées. Le trésorier confirme que trois fournisseurs ont été approchés et que les écarts étaient faibles.
Une discussion s'engage sur {a}. Les avis divergent : certains craignent une charge de travail trop lourde, d'autres y voient une occasion de faire connaître l'association.
{n} signale que les voisins se sont plaints du bruit après une soirée. Il est convenu de fermer les fenêtres et de prévenir les immeubles d'en face.
Le secrétaire a relu la correspondance reçue. Deux lettres de remerciement concernent {a} ; elles seront affichées au local.
{n} raconte la visite d'une association voisine, qui connaît les mêmes difficultés pour trouver des jeunes prêts à s'engager dans la durée.
Le comité regrette que peu de membres aient répondu au questionnaire sur {a}. Un rappel sera glissé dans la prochaine lettre d'information.
{n} remercie les bénévoles qui ont rangé le local et propose de fixer une journée de nettoyage au printemps et une autre en automne.
La question des clés est reprise. Plusieurs doubles manquent ; {n} tiendra désormais une liste et fera signer chaque remise.""".split("\n")
ABOUT = "l'accueil des nouveaux arrivants|le transport des personnes âgées|la garde des enfants pendant les cours|l'éclairage de l'entrée|le tri des déchets|la collaboration avec l'école|l'inventaire du matériel|la soirée jeux|les repas du mercredi|la formation des bénévoles".split("|")
NAMES = "Mme Aubert|M. Bolomey|Mme Chollet|M. Dufey|Mme Emery|M. Favre|Mme Genton|M. Huguenin".split("|")


def office(to, path, folder):
    with tempfile.TemporaryDirectory() as home:
        subprocess.run(["soffice", f"-env:UserInstallation=file://{home}", "--headless", "--convert-to", to, "--outdir", folder, path],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def statutes():
    d = docx.Document()
    d.add_heading("Statuts de l'association « Les Tilleuls »", 0)
    for n, a in enumerate(ARTICLES, 1):
        title, text = a.split("|")
        d.add_heading(f"Article {n} – {title}", 2)
        d.add_paragraph(text)
    d.save("statuts.docx")


def minutes(rnd):
    d = docx.Document()
    d.add_heading("Procès-verbaux du comité, année 2025", 0)
    d.add_paragraph("Association Les Tilleuls, Lutry. Les séances ont lieu au local, chemin des Vignes 12.")
    for m, both in enumerate(DECISIONS):
        d.add_heading(f"Séance du {3 + m} {MONTHS[m]} 2025", 1)
        d.add_paragraph("Présents : " + ", ".join(rnd.sample(NAMES, 6)) + ".")
        n = 0
        for decision in both.split("|"):
            for _ in range(7):
                n += 1
                d.add_heading(f"Point {n}", 3)
                for t in rnd.sample(TALK, 2):
                    d.add_paragraph(t.format(a=rnd.choice(ABOUT), n=rnd.choice(NAMES)))
            d.add_paragraph(f"Décision : {decision}. Acceptée par {rnd.choice(['5 voix contre 1', '6 voix', '4 voix et 2 abstentions'])}.")
        if m == 8:  # what was decided in February is changed in September, once
            d.add_paragraph("Le comité revient sur la fête d'été, dont le budget de février n'a pas suffi : il est porté après coup à 16'850 francs.")
        if m == 10:
            d.add_paragraph("M. Huguenin quitte le comité pour raison de santé. Mme Emery reprend la trésorerie dès le 1er décembre.")
    d.save("proces-verbaux.docx")
    office("pdf", "proces-verbaux.docx", ".")


def contract():
    d = docx.Document()
    d.add_heading("Contrat de location", 0)
    for t in ["Entre la Fondation du Moulin, à Vevey (la bailleresse), et l'association Les Tilleuls, à Lutry (la locataire).",
              "1. Objet. La bailleresse loue un local de 84 m² au rez-de-chaussée, rue du Lac 27, à Vevey, pour des cours et des réunions. Toute vente d'alcool y est interdite.",
              "2. Durée. Le bail commence le 1er février 2026 et dure trois ans. Il se renouvelle ensuite d'année en année, sauf résiliation donnée par lettre recommandée six mois avant l'échéance.",
              "3. Loyer. Le loyer est de 1'480 francs par mois, plus 165 francs de charges, payable d'avance le premier jour du mois. Un retard de plus de 10 jours donne lieu à des frais de 40 francs.",
              "4. Garantie. La locataire verse une garantie de trois loyers sans les charges, soit 4'440 francs, avant la remise des clés.",
              "5. Entretien. Les petites réparations jusqu'à 150 francs par cas sont à la charge de la locataire ; les autres incombent à la bailleresse.",
              "6. Sous-location. Elle n'est permise qu'avec l'accord écrit de la bailleresse.",
              "7. Assurances. La locataire conclut une assurance responsabilité civile d'au moins 5 millions de francs et en remet la preuve jusqu'au 15 janvier 2026.",
              "8. For. Les tribunaux du canton de Vaud sont compétents. Fait à Vevey, le 12 décembre 2025."]:
        d.add_paragraph(t)
    d.save("contrat.docx")
    office("pdf", "contrat.docx", ".")


CANTONS, KINDS = ["VD", "GE", "FR", "NE", "VS", "BE"], ["Repas", "Cours", "Transport", "Logement", "Culture"]


def swiss(cents):
    return f"{cents // 100:,}".replace(",", "'") + f".{cents % 100:02d}"


def donations(rnd, truth):
    """Clean: 60000 gifts. Big: about 24 MB. Dirty: a workbook as people keep them, with lines twice, amounts as text and a canton spelled three ways."""
    def rows(n, extra=()):
        for i in range(1, n + 1):
            day = datetime.date(2024, 1, 1) + datetime.timedelta(rnd.randrange(731))
            cents = int(rnd.lognormvariate(8.6, 0.8)) + 500
            if day.month == 11 and day.year == 2025:
                cents *= 3  # the month that stands out
            yield [i, day, f"M{rnd.randrange(1, 4001):04d}", rnd.choices(CANTONS, [30, 24, 14, 10, 12, 10])[0], rnd.choices(KINDS, [28, 22, 12, 26, 12])[0], cents, *[rnd.choice(e) for e in extra]]

    def file(name, n, extra=(), head=()):
        t = {"rows": 0, "total": 0, "year": {}, "kind": {}, "canton": {}, "month": {}}
        with open(name, "w", newline="") as f:
            w = csv.writer(f, delimiter=";")
            w.writerow(["numero", "date", "membre", "canton", "categorie", "montant_chf", *head])
            for i, day, who, canton, what, cents, *more in rows(n, extra):
                w.writerow([i, day.isoformat(), who, canton, what, f"{cents / 100:.2f}", *more])
                t["rows"] += 1; t["total"] += cents
                for k, v in (("year", str(day.year)), ("kind", what), ("canton", canton), ("month", day.isoformat()[:7])):
                    t[k][v] = t[k].get(v, 0) + cents
        return t
    truth["clean"] = file("dons.csv", 60000)
    truth["big"] = file("dons-complets.csv", 270000, [["virement bancaire", "bulletin de versement", "paiement par telephone"], ["Merci pour votre travail", "Don mensuel regulier", "En souvenir d'une amie"]], ["moyen", "remarque"])

    book = openpyxl.Workbook(); sheet = book.active; sheet.title = "Dons"
    sheet.append(["Reçu", "Date", "Canton", "Catégorie", "Montant CHF"])
    lines, t = [], {"canton": {}, "total": 0, "twice": 0}
    for i, day, _, canton, what, cents in rows(12000):
        t["canton"][canton] = t["canton"].get(canton, 0) + cents; t["total"] += cents
        name = rnd.choices(["VD", "Vaud", "vd "], [80, 15, 5])[0] if canton == "VD" else canton
        lines.append([f"R{i:05d}", day.strftime("%d.%m.%Y") if rnd.random() < 0.1 else day, name, what, swiss(cents) if rnd.random() < 0.1 else cents / 100])
        if rnd.random() < 0.02:
            lines.append(list(lines[-1])); t["twice"] += 1
    rnd.shuffle(lines)
    for line in lines:
        sheet.append(line)
    book.save("dons-comite.xlsx")
    truth["dirty"] = t


def small():
    d = docx.Document()
    d.add_heading("Invitation", 1)
    p = d.add_paragraph("Le repas de quartier a lieu le "); p.add_run("samedi 13 juin 2026").bold = True; p.add_run(" à la salle du Cèdre, dès 18h30.")
    d.add_paragraph("Le prix est de 25 francs par adulte. Les enfants mangent gratuitement.")
    d.add_paragraph("Inscription jusqu'au 5 juin auprès de Mme Rochat.")
    t = d.add_table(rows=1, cols=2); t.rows[0].cells[0].text = "Plat"; t.rows[0].cells[1].text = "Responsable"
    for a, b in (("Salades", "Mme Aubert"), ("Grillades", "M. Favre"), ("Desserts", "Mme Genton")):
        c = t.add_row().cells; c[0].text = a; c[1].text = b
    d.save("invitation.docx"); office("odt", "invitation.docx", ".")
    b = openpyxl.Workbook(); s = b.active; s.title = "Achats"
    s.append(["Article", "Quantité", "Prix unitaire"])
    for row in (("Assiettes", 120, 1.35), ("Verres", 150, 0.9), ("Nappes", 14, 8.5), ("Couverts", 240, 0.45), ("Bougies", 60, 1.2)):
        s.append(row)
    b.save("achats.xlsx"); office("ods", "achats.xlsx", ".")


def make(folder):
    os.chdir(folder)
    rnd, truth = random.Random(7), {"articles": len(ARTICLES), "decisions": [x for d in DECISIONS for x in d.split("|")]}
    statutes(); minutes(rnd); contract(); donations(rnd, truth); small()
    with open("truth.json", "w") as f:
        json.dump(truth, f)


def look(path):
    with tempfile.TemporaryDirectory() as tmp:
        book = path.lower().endswith((".xlsx", ".ods"))
        office("xlsx" if book else "docx", path, tmp)  # calculated by LibreOffice, whoever wrote it
        made = os.path.join(tmp, os.path.splitext(os.path.basename(path))[0] + (".xlsx" if book else ".docx"))
        if book:
            v, f = openpyxl.load_workbook(made, data_only=True), openpyxl.load_workbook(made)
            return {"sheets": {s.title: [[c if isinstance(c, (int, float, str)) or c is None else str(c) for c in r] for r in s.iter_rows(values_only=True)] for s in v},
                    "formulas": sum(isinstance(c, str) and c.startswith("=") for s in f for r in s.iter_rows(values_only=True) for c in r)}
        d = docx.Document(made)
        return {"text": "\n".join(p.text for p in d.paragraphs), "headings": sum(p.style.name.startswith("Heading") for p in d.paragraphs),
                "bold": [r.text for p in d.paragraphs for r in p.runs if r.bold], "tables": [[[c.text for c in r.cells] for r in t.rows] for t in d.tables]}


if sys.argv[1] == "make":
    make(sys.argv[2])
else:
    print(json.dumps(look(sys.argv[2]), ensure_ascii=False))
