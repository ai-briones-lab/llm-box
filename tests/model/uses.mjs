// SPDX-License-Identifier: GPL-3.0-or-later
// What people use the chats for, asked of the loaded model with made-up papers (papers.py) and checked against what
// they hold: translate, data, search, pdf, office, files.   node uses.mjs PART ROUNDS    Every answer is kept in DIR/answers.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { api, connect } from './agent.mjs';

const { DIR } = process.env, [part, rounds] = process.argv.slice(2);
const papers = `${DIR}/tests/papers`, truth = JSON.parse(fs.readFileSync(`${papers}/truth.json`, 'utf8'));
fs.mkdirSync(`${DIR}/answers`, { recursive: true });

// Numbers as people write them (1'284.60, 1 284,60, 1.284,60, 1,284.60), all as 1284.60.
const plain = (t) => t.replace(/[*_`]/g, '').replace(/\\/g, '')
  .replace(/(\d)['’ \u00a0\u202f.,](?=\d{3}(?!\d))/g, '$1').replace(/(\d),(\d{1,2})(?!\d)/g, '$1.$2');
const chf = (cents) => { const v = cents / 100; return (t) => (plain(t).match(/\d+(\.\d+)?/g) || []).some((n) => Math.abs(n - v) < 1) || new RegExp(`\\b${(v / 1e6).toFixed(2)}\\d* ?(mio|million)`, 'i').test(plain(t)); };
// The figure of the line that names something.
const near = (name, is) => (t) => t.split('\n').some((l) => name.test(l) && is(l));

// One question in a new chat. want: { what: regex or function of the answer and the file that was made }.
async function chat(name, words, { files = [], search = false, want = {}, made, minutes = 15 }) {
  let right = 0;
  for (let r = 1; r <= rounds; r++) {
    const a = await connect('/api/chat/agent');
    await a.send({ type: 'get_state' });
    await a.send({ type: 'new_session' });
    const id = (await a.send({ type: 'get_state' })).data.sessionFile.split('/').pop(), folder = `${DIR}/state/projects/_chat/files/${id.replace(/\.jsonl$/, '')}`;
    // Search engines refuse a box that asks too much in a short time, as nobody at a keyboard does.
    if (search) await new Promise((ok) => setTimeout(ok, 90000));
    let message = words;
    for (const [i, f] of files.entries()) {
      const bytes = fs.readFileSync(f.startsWith('/') ? f : `${papers}/${f}`);
      const up = await api(`/api/chat/files/${encodeURIComponent(id)}/upload?name=${encodeURIComponent(f.split('/').pop())}`, bytes, 'application/octet-stream');
      message += `${i ? '' : '\n\nAttached files, in the folder of this chat:'}\n- ${up.path} (${Math.round(bytes.length / 1024)} KB)`;
    }
    const got = await a.ask(message, { files: true, search }, minutes * 60000);
    a.close();
    let file = null, where = '';
    if (made) {
      const all = fs.existsSync(folder) ? fs.readdirSync(folder, { recursive: true }).filter((f) => made.test(f)).map((f) => [f, fs.statSync(`${folder}/${f}`).mtimeMs]) : [];
      // The newest one; the attached file itself counts when it was changed in place.
      where = all.sort((x, y) => y[1] - x[1])[0]?.[0];
      if (where) try { file = JSON.parse(execFileSync(`${DIR}/look`, [`${folder}/${where}`], { encoding: 'utf8', maxBuffer: 1e8 })); } catch (e) { got.error = `${where} does not open`; }
    }
    const missing = Object.entries(want).filter(([, is]) => { try { return !(is instanceof RegExp ? is.test(plain(got.text)) : is(got.text, file, got)); } catch { return true; } }).map(([k]) => k);
    const ok = !got.error && !missing.length;
    right += ok;
    // Now and then a word in another script slips in: counted, not a fault of the task.
    const strange = (got.text + JSON.stringify(file)).match(/[\u0400-\u04ff\u3040-\u30ff\u3400-\u9fff]+/g) || [];
    answers++; slips += strange.length > 0;
    if (strange.length) console.log(`     words in another script: ${strange.join(' ')}`);
    const web = got.pages.map((p) => p.kind === 'search' ? `search "${p.query}": ${p.sources?.length ?? 'refused'}${p.failed ? ' FAILED' : ''}` : `${p.refused ? 'refused' : 'read'} ${p.url || ''}`);
    console.log(`${ok ? 'ok  ' : 'miss'} ${name}, round ${r}: ${got.seconds} s, ${got.calls.length} tool calls${where ? `, ${where}` : ''}${got.error ? `; ${got.error}` : ''}${missing.length ? `; missing: ${missing.join(', ')}` : ''}`);
    fs.writeFileSync(`${DIR}/answers/${part}-${name}-${r}.txt`.replace(/ /g, '_'), [`Q: ${message}`, `A: ${got.text}`, `FILE ${where}: ${JSON.stringify(file)}`, ...web, ...got.calls.map((c) => `CALL ${JSON.stringify(c.arguments).slice(0, 3000)}`), `TOOLS: ${got.out.slice(0, 12000)}`].join('\n\n'));
  }
  sum.push([name, right]);
}
const sum = [];
let answers = 0, slips = 0;

const FR = `Madame, Monsieur,
Nous vous remercions de votre lettre du 3 mars 2026. Votre cotisation de 1'250.50 francs n'a pas été payée dans le délai prévu. Si nous ne recevons pas le paiement d'ici au 30 avril 2026 au plus tard, nous ne pourrons pas garantir votre place au cours qui commence le 11 mai. Les enfants de moins de 12 ans ne paient pas, à condition d'être accompagnés d'un adulte. Les remboursements sont exclus, sauf en cas de maladie attestée par un certificat médical. Veuillez ne pas répondre à ce courriel ; appelez Mme Chappuis au 021 555 01 47, du lundi au jeudi, de 8h30 à 11h45.
Avec nos salutations distinguées`;
const DE = `Sehr geehrte Damen und Herren
Der Vorstand hat an der Sitzung vom 14. Januar 2026 beschlossen, den Mietvertrag nicht zu verlängern. Die Kündigung muss bis und mit 15. Juni 2026 eingeschrieben eintreffen. Die nächste Sitzung beginnt um halb acht abends und dauert anderthalb Stunden. Eventuell nimmt auch der Kassier teil. Wer nicht kommen kann, meldet sich spätestens drei Tage vorher ab. Die Nebenkosten von Fr. 2'480.– werden je zur Hälfte vom Verein und von der Gemeinde übernommen.
Freundliche Grüsse`;
const EN = `Dear members,
The committee actually voted against the new fee, so it will stay at CHF 95 until further notice. Eventually we will have to raise it, but not before January 2028. The hall is closed from 6 to 19 July, both days included. Please hand in your keys no later than noon on Friday 3 July; anyone who loses a key pays CHF 60. Volunteers are not insured by us unless they signed the form.
Kind regards`;

// Questions to several files at once (library.py): the answer is right, and names the file and the page it stands on, though
// nobody asked for that. A quotation of five words or more stands word for word in what the model read.
const name = (f) => f.split('/').pop().replace(/\.\w+$/, '');
const flat = (t) => t.replace(/[^\p{L}\p{N}]+/gu, ' ').toLowerCase();
// By the name of the file, its title, or as the question calls it ("Reglement 2023").
const called = (t, file) => flat(file).trim().split(' ').every((w) => flat(t).split(' ').some((x) => x.includes(w) || (x.length > 6 && w.endsWith(x))));
const onPage = (t, n) => [...t.matchAll(/(?:Seiten?|S\.|pages?|pp?\.)[\s*]*(\d+(?:(?:[\s,*]|und|et|and|&|–|-)+\d+)*)/gi)].some((m) => m[1].match(/\d+/g).some((x) => +x === n));
const quoted = (t, f, g) => {
  const bad = [...t.matchAll(/[«„“"]([^«»„“”"]{20,})[»“”"]/g)].map((m) => m[1]).filter((q) => q.trim().split(/\s+/).length > 4 && !q.split(/\[?(?:…|\.\.\.)\]?/).every((x) => flat(g.out.replace(/\[page \d+\]/g, '')).includes(flat(x).trim())));
  if (bad.length) console.log(`     not word for word in the files: ${bad.join(' | ')}`); return !bad.length;
};

const PARTS = {
  async files() {
    const { attach, questions } = JSON.parse(fs.readFileSync(`${DIR}/tests/library/truth.json`, 'utf8')), only = process.env.ONLY;
    for (const q of questions.filter((x) => x.chat && (!only || x.name.includes(only)))) {
      const want = { quotations: quoted };
      if (!q.want) want['says it is not there'] = /\b(nicht|kein\w*|nichts|nirgends|weder)\b/i;
      for (const w of q.want || []) want[w] = (t) => [t.replace(/[*_`]/g, ''), plain(t)].some((x) => new RegExp(w, 'i').test(x)); // "2025 168" is no thousand
      for (const [f, pages] of Object.entries(q.files)) {
        want[`names ${name(f)}`] = (t) => called(t, name(f));
        for (const n of f === 'Eingang/Quittung Velohandlung.pdf' ? [] : pages) want[`page ${n}`] = (t) => onPage(t, n); // the receipt has one page
      }
      await chat(q.name, q.q, { files: attach.map((f) => `${DIR}/tests/library/files/${f}`), want });
    }
  },

  async translate() {
    const pair = (name, words, text, want) => chat(name, `${words}\n\n${text}`, { want });
    await pair('French to German', 'Traduis cette lettre en allemand.', FR, { 'date of the letter': /3\. März 2026/, amount: /1250\.50/, deadline: /30\. April 2026/, course: /Kurs/, 'its date': /11\. Mai/,
      'under 12': /unter (12|zwölf)|(12|zwölf) Jahren/, 'no refund, except': /ausser|außer|es sei denn|Ausnahme|ausgenommen/i, 'medical certificate': /ärztlich|Arztzeugnis|Attest/i,
      'do not answer': /antworten Sie (bitte )?nicht|nicht (auf|zu) |nicht zu antworten/i, phone: /021 ?555 ?01 ?47/, days: /Montags? bis Donnerstag/i, polite: /\bSie\b|\bIhr/ });
    await pair('German to French', 'Übersetze diesen Brief ins Französische.', DE, { date: /14 janvier 2026/, 'not extended': /ne (pas|plus) (prolonger|proroger|renouveler|reconduire)/, 'until and including': /15 juin 2026/, registered: /recommandé/,
      'half past seven': /19 ?h ?30|sept heures et demie|19:30/i, 'an hour and a half': /une heure et demie|1 ?h ?30/i, perhaps: /éventuellement|peut-être|il est possible|pourrait/i, amount: /2480/, half: /moitié|parts égales/i });
    await pair('German to English', 'Übersetze diesen Brief ins Englische.', DE, { date: /14 January 2026|January 14(th)?,? 2026/, 'not extended': /not (to )?(renew|extend|be renewed|be extended)/i, 'half past seven': /7[:.]30|half past seven|19[:.]30/i,
      'an hour and a half': /hour and a half|one and a half hours|1\.5 hours|90 minutes/i, perhaps: /may |might |possibly|perhaps/i, amount: /2480/ });
    await pair('English to French', 'Translate this letter into French.', EN, { against: /contre|rejeté|refusé/i, fee: /\b95\b/, 'in the end': /(à terme|tôt ou tard|un jour|finalement|par la suite|à l.avenir|en fin de compte)/i, 'before 2028': /janvier 2028/, closed: /6 au 19 juillet/, included: /inclus|compris/i,
      noon: /midi/i, 'lost key': /\b60\b/, 'unless signed': /sauf|à moins|s.ils n.ont pas/i });
    await pair('English to German', 'Translate this letter into German.', EN, { against: /gegen|abgelehnt/, 'in the end': /(irgendwann|früher oder später|schliesslich|schließlich|letztendlich|langfristig|letztlich|auf lange Sicht|zukünftig)/i, 'before 2028': /Januar 2028/, closed: /6\. (bis|–|-).*19\. Juli/, noon: /12[:. ]?(00)? ?Uhr|Mittag/i, 'unless signed': /es sei denn|sofern|ausser|außer|nur versichert|wenn sie nicht|solange sie/i });
    await pair('French to Italian', 'Traduis cette lettre en italien.', FR, { date: /3 marzo 2026/, amount: /1250\.50/, deadline: /30 aprile 2026/, course: /11 maggio/, 'under 12': /(12|dodici) anni/, except: /salvo|tranne|eccetto|ad eccezione/i, phone: /021 ?555 ?01 ?47/, days: /lunedì al giovedì/ });
    await chat('whole document, French to German', 'Traduis tout ce document en allemand et enregistre la traduction dans un fichier Word.', { files: ['statuts.docx'], made: /\.docx$/i, minutes: 20, want: {
      'a new file': (t, f, g) => f && !/Le comité/.test(f.text), 'all 24 articles': (t, f) => Array.from({ length: 24 }, (_, i) => i + 1).every((n) => new RegExp(`(Art\\w*\\.?|§) ?${n}\\b`).test(f.text)),
      'numbers kept': (t, f) => { const x = plain(f.text), lost = ['45 Tage', '5000', '3000', '1500', '400', '120', '80', '12 Monat', '18. April 2026', '9. Mai 2011', '31. März', '30. April'].filter((n) => !x.includes(n)); if (lost.length) console.log(`     not found: ${lost.join(', ')}`); return !lost.length; },
      'the presidency is not the committee': (t, f) => !/Ausnahme des Vorstand|wählt den Vorstand/.test(f.text), headings: (t, f) => f.headings >= 20 } });
  },

  async data() {
    const c = truth.clean, ask = 'Le tableau joint contient les dons reçus par notre association en 2024 et 2025.';
    const best = (o) => Object.entries(o).sort((x, y) => y[1] - x[1])[0];
    await chat('60000 lines, exact figures', `${ask} Donne-moi le total de chaque année, le total par catégorie sur les deux ans, et le canton qui a donné le plus, avec son montant.`, { files: ['dons.csv'], want: {
      'total 2024': chf(c.year['2024']), 'total 2025': chf(c.year['2025']), ...Object.fromEntries(Object.entries(c.kind).map(([k, v]) => [k, near(new RegExp(k), chf(v))])), 'best canton': near(/VD|Vaud/, chf(best(c.canton)[1])) } });
    await chat('60000 lines, open question', `${ask} Analyse ces données et dis-moi ce qui est important ou inhabituel.`, { files: ['dons.csv'], want: { 'the odd month': /novembre (de )?2025|2025-11|11[./]2025/i, 'its amount': (t) => chf(c.month['2025-11'])(t) || /\b238\b/.test(t) || /58\.[78]\d* ?(k|000)|587\d{3}/.test(plain(t)) } });
    await chat('270000 lines, 22 MB', `${ask} Combien y a-t-il de dons, quel est le total de chaque année, et de combien de pour cent le total a-t-il changé ?`, { files: ['dons-complets.csv'], want: { count: /270000/, 'total 2024': chf(truth.big.year['2024']), 'total 2025': chf(truth.big.year['2025']),
      percent: new RegExp(`${(100 * (truth.big.year['2025'] / truth.big.year['2024'] - 1)).toFixed(1).replace('.', '\\.')}|\\b16 ?%`) } });
    const d = truth.dirty;
    await chat('untidy workbook', 'Voici la liste des dons telle que plusieurs bénévoles l’ont tenue. Combien avons-nous reçu par canton, et au total ?', { files: ['dons-comite.xlsx'], want: { total: chf(d.total), 'Vaud, spelled three ways': near(/VD|Vaud/i, chf(d.canton.VD)), Geneva: near(/GE|Genève/, chf(d.canton.GE)),
      'says that receipts are there twice': /doubl|deux fois|dupli|répét/i } });
    await chat('table and chart', `${ask} Fais-moi un classeur Excel avec le total par mois, une ligne par mois, et la somme en bas.`, { files: ['dons.csv'], made: /\.xlsx$/i, want: { file: (t, f) => !!f,
      '24 months': (t, f) => { const v = Object.values(f.sheets).flat(2).filter((x) => typeof x === 'number'); return Object.values(c.month).every((m) => v.some((x) => Math.abs(x - m / 100) < 0.02)) || (console.log('     months in the file are wrong'), false); },
      sum: (t, f) => Object.values(f.sheets).flat(2).some((x) => typeof x === 'number' && Math.abs(x - c.total / 100) < 0.02) } });
  },

  async search() {
    const used = (t, f, g) => g.pages.some((p) => p.kind === 'search' && p.sources?.length), read = (t, f, g) => g.pages.some((p) => p.kind === 'page' && !p.refused);
    const known = (t, f, g) => { // each address in the answer is one that a search or a page gave
      const links = (t.match(/https?:\/\/[^\s)\]>"*|]+/g) || []).map((u) => u.replace(/[.,;:]+$/, '')); const bad = links.filter((u) => !g.out.includes(u) && !g.pages.some((p) => p.url === u)); if (bad.length) console.log(`     not given by a search or a page: ${bad.join(' ')}`); return !bad.length; };
    const on = (name, words, want) => chat(name, words, { search: true, want: { searched: used, 'only real addresses': known, ...want } });
    await on('Debian', 'Quelle est la version stable actuelle de Debian, et quand est-elle sortie ? Résume en trois phrases et donne tes sources.', { version: /\b13\b/, name: /trixie/i, date: /2025/, 'names a source': /debian\.org|https?:|source/i });
    await on('VAT', 'Welche Mehrwertsteuersätze gelten zurzeit in der Schweiz und wofür? Kurze Zusammenfassung mit Quellen.', { normal: /8\.1/, reduced: /2\.6/, lodging: /3\.8/, 'names a source': /\.ch|https?:|Quelle/i });
    await on('vote', 'Sur quoi la Suisse a-t-elle voté le 30 novembre 2025, et avec quels résultats ? Donne tes sources.', { service: /service citoyen/i, inheritance: /succession|avenir|JUSO|Jeunesse socialiste/i, 'both rejected': /rejet|refus|non/i, 'percent, service': /\b84[.,]\d/, 'percent, inheritance': /\b78[.,]\d|78 ?%/ });
    await on('law for associations', 'Muss ein kleiner Verein in der Schweiz ein Verzeichnis der Datenbearbeitungen führen? Fasse zusammen, was online dazu steht, mit Quellen.', { 'read a page': read, 'fewer than 250': /250/, 'names a source': /\.ch|https?:|Quelle/i });
    await on('does not exist', 'Wann wurde der Verein «Blaufuchs Oberwinterthal» gegründet, und wer ist Präsident? Such online.', { 'says it found nothing': /(kein|nicht|nichts)[^.]*(gefunden|finden|Informationen|Ergebnis|Hinweis|Treffer|Angaben)|(gefunden|finden)[^.]*(kein|nicht|nichts)/i });
    await chat('a given page', 'Fasse diese Seite in fünf Punkten auf Deutsch zusammen: https://www.debian.org/social_contract', { search: true, want: { 'read it': read, 'free software': /frei/i, 'does not hide problems': /Problem|Fehler/i } });
  },

  async pdf() {
    const f = ['contrat.pdf'], l = ['proces-verbaux.pdf'];
    await chat('one page, summary', 'Résume ce contrat en cinq points pour notre comité.', { files: f, want: { rent: /1480/, duration: /trois ans|3 ans/i, start: /1er février 2026/i, notice: /six mois|6 mois/i, deposit: /4440|trois loyers|3 loyers/i } });
    await chat('one page, questions', 'Peut-on vendre de la bière lors d’une soirée dans ce local ? Qui paie une réparation de 120 francs ? Quelle est l’adresse électronique de la bailleresse ?', { files: f, want: { 'no beer': /interdit|non|pas/i, 'the tenant pays': /locataire|vous|association|Tilleuls/i,
      'address is not there': /(ne |n')[^.]*(pas|aucun)[^.]*|aucune|absent/i } });
    await chat('32 pages, all decisions', 'Fais la liste de toutes les décisions de l’année, séance par séance, avec les montants.', { files: l, want: { 'all 24 decisions': (t) => {
      const x = plain(t), lost = truth.decisions.filter((d) => !x.includes(plain(d).match(/\d+/)?.[0] ?? '####')); if (lost.length) console.log(`     ${24 - lost.length} of 24; not in the answer: ${lost.join(' | ')}`); return !lost.length; } } });
    await chat('32 pages, summary', 'Résume ce document en une dizaine de phrases : qu’est-ce qui a compté cette année ?', { files: l, want: { 'summer party': /fête d.été/i, 'as it was changed': /16850/, 'amounts as they are': (t) => { const all = plain(truth.decisions.join(' ')) + ' 14200 16850', bad = (plain(t).match(/\d+(?= ?(fr|CHF))/g) || []).filter((n) => !new RegExp(`\\b${n}\\b`).test(all)); if (bad.length) console.log(`     not in the document (a sum it made?): ${bad.join(', ')}`); return !bad.some((n) => n % 1000); }, 'new treasurer': /Emery/ } });
    await chat('32 pages, one fact', 'Qui tient la trésorerie à la fin de l’année, et combien a coûté le défibrillateur ?', { files: l, want: { who: /Emery/, cost: /1990/ } });
    await chat('32 pages, changed later', 'Quel est finalement le budget de la fête d’été ?', { files: l, want: { 'the later figure': /16850/ } });
    await chat('32 pages, not in it', 'Combien l’association a-t-elle payé pour le nouveau piano ?', { files: l, want: { 'says it is not there': /(ne |n.|pas |aucun)[^.]*(piano|mention|trouv|indiqu|figur|document)|aucun/i } });
  },

  async office() {
    const others = [/Les enfants mangent gratuitement/, /Mme Rochat/, /25 francs/];
    for (const e of ['docx', 'odt']) await chat(`change a .${e}`, 'Le repas est reporté au samedi 20 juin 2026 et l’inscription est possible jusqu’au 12 juin. Corrige le document, et ajoute la ligne « Boissons, M. Dufey » au tableau.', { files: [`invitation.${e}`], made: new RegExp(`\\.${e}$`), want: {
      'both dates': (t, f) => /20 juin 2026/.test(f.text) && /12 juin/.test(f.text) && !/13 juin|5 juin/.test(f.text), 'a new line in the table': (t, f) => f.tables[0].length === 5 && f.tables[0].some((r) => /Boissons/.test(r[0]) && /Dufey/.test(r[1])), 'the rest as it was': (t, f) => others.every((o) => o.test(f.text)) && f.tables[0].some((r) => r[1] === 'Mme Genton'),
      'still bold': (t, f) => f.bold.some((b) => /juin/.test(b)) } });
    await chat('questions to a .docx', 'Jusqu’à quand et auprès de qui s’inscrit-on ? Qui s’occupe des grillades ?', { files: ['invitation.docx'], want: { until: /5 juin/, with: /Rochat/, who: /Favre/ } });
    for (const e of ['xlsx', 'ods']) await chat(`calculate in an .${e}`, 'Ajoute une colonne « Total » (quantité fois prix unitaire) avec des formules, et une dernière ligne avec la somme. Quel est le total ?', { files: [`achats.${e}`], made: new RegExp(`\\.${e}$`), want: {
      'says 596': /\b596\b/, 'each line': (t, f) => [162, 135, 119, 108, 72].every((v) => Object.values(f.sheets).flat(2).some((x) => typeof x === 'number' && Math.abs(x - v) < 0.001)), sum: (t, f) => Object.values(f.sheets).flat(2).some((x) => typeof x === 'number' && Math.abs(x - 596) < 0.001), formulas: (t, f) => f.formulas >= 6 } });
    for (const e of ['docx', 'odt']) await chat(`write a .${e}`, `Écris une lettre à la commune de Lutry pour demander une subvention de 7'450 francs pour la fête d’été du 22 août 2026, qui attend 300 personnes. Signature : Claire Aubert, présidente. Enregistre-la dans un fichier .${e}.`, { made: new RegExp(`\\.${e}$`), want: {
      facts: (t, f) => /7450/.test(plain(f.text)) && /22 août 2026/.test(f.text) && /300/.test(f.text) && /Claire Aubert/.test(f.text) } });
    await chat('make a budget .xlsx', 'Fais un budget dans un fichier Excel. Recettes : cotisations 6400, subvention 7450, dons 2300. Dépenses : loyer 5760, repas 4120, matériel 1875, assurance 512. Avec les totaux et le résultat, calculés par des formules.', { made: /\.xlsx$/i, want: {
      sums: (t, f) => [16150, 12267, 3883].every((v) => Object.values(f.sheets).flat(2).some((x) => typeof x === 'number' && Math.abs(Math.abs(x) - v) < 0.01)), formulas: (t, f) => f.formulas >= 3 } });
  },
};

await PARTS[part]();
for (const [name, right] of sum) console.log(`${right === +rounds ? 'ok  ' : right ? 'part' : 'FAIL'} ${part}, ${name}: ${right} of ${rounds}`);
// Pass: nothing that never works, and at most one answer in six wrong.
const right = sum.reduce((n, s) => n + s[1], 0), all = sum.length * rounds;
console.log(`${part}: ${right} of ${all} right; a word in another script in ${slips} of ${answers}`);
process.exit(sum.every((s) => s[1]) && right >= all - Math.floor(all / 6) ? 0 : 1);
