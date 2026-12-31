// The page of one question (docs/superpowers/specs/2026-12-31-answer-on-page-design.md). What a session wrote only ever
// becomes text here: nothing below makes HTML out of a string.
'use strict';
const { port, key } = JSON.parse(document.getElementById('with').textContent);
const main = document.querySelector('main');
const page = crypto.getRandomValues(new Uint32Array(4)).join('-');
const SETTLED = 1500; // a press sooner than this after the page changed or came to the front was meant for something else
const MOST = 8, LARGEST = 10 << 20;
const TYPES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'];

let ask = null; // the question as the view drew it
let given = []; // for each of its questions what is chosen, written and added
let drawn = ''; // which state is on screen
let since = performance.now();
let typed = 0;
let gone = false;
let note = '';

const el = (name, props = {}, ...inside) => {
  const { on, ...rest } = props;
  const e = Object.assign(document.createElement(name), rest);
  for (const [what, f] of Object.entries(on ?? {})) e.addEventListener(what, f);
  e.append(...inside.flat().filter(x => x != null && x !== false && x !== ''));
  return e;
};

async function call(what, body, type) {
  const r = await fetch(`http://127.0.0.1:${port}/${what}`, {
    method: 'POST', cache: 'no-store', credentials: 'omit', referrerPolicy: 'no-referrer',
    headers: { 'x-pooltime-key': key, 'x-pooltime-page': page, 'content-type': type ?? 'application/json' },
    body: type ? body : JSON.stringify(body ?? {}),
  });
  if (!r.ok) throw Object.assign(new Error((await r.text()).slice(0, 300)), { status: r.status });
  return r;
}

// ---- what a session wrote: a little Markdown, as elements ----

const INLINE = /(`+)([\s\S]+?)\1|\*\*(\S[\s\S]*?)\*\*|\[([^\]\n]+)\]\(<?([^\s)>]+)>?\)|(https?:\/\/[^\s<>"')\]]+)/;
function link(to, text) {
  if (!/^https?:\/\//i.test(to)) return el('span', {}, text);
  const a = el('a', { href: to, target: '_blank', rel: 'noopener noreferrer', referrerPolicy: 'no-referrer' }, text);
  return text === to ? a : el('span', {}, a, el('span', { className: 'dim' }, ` (${to})`)); // where it leads is always seen
}
function inline(text) {
  const out = [];
  for (let m; (m = INLINE.exec(text)); text = text.slice(m.index + m[0].length)) {
    out.push(text.slice(0, m.index));
    if (m[2]) out.push(el('code', {}, m[2].trim()));
    else if (m[3]) out.push(el('b', {}, inline(m[3])));
    else if (m[4]) out.push(link(m[5], m[4]));
    else out.push(link(m[6], m[6]));
  }
  return [...out, text];
}
function markdown(text) {
  const out = [], lines = text.split('\n');
  const cells = l => l.trim().replace(/^\||\|$/g, '').split('|').map(c => c.trim());
  for (let i = 0; i < lines.length; ) {
    const l = lines[i];
    let m;
    if ((m = /^\s*(```+|~~~+)/.exec(l))) {
      const end = lines.findIndex((x, n) => n > i && x.trim().startsWith(m[1]));
      out.push(el('pre', {}, lines.slice(i + 1, end < 0 ? undefined : end).join('\n')));
      i = end < 0 ? lines.length : end + 1;
    } else if ((m = /^#{1,6}\s+(.*)/.exec(l))) {
      out.push(el('h2', {}, inline(m[1])));
      i++;
    } else if (l.includes('|') && /^[\s|:-]*-[\s|:-]*$/.test(lines[i + 1] ?? '') && lines[i + 1].includes('|')) {
      const row = (kind, l) => el('tr', {}, cells(l).map(c => el(kind, {}, inline(c))));
      const rows = [row('th', l)];
      for (i += 2; i < lines.length && lines[i].includes('|'); i++) rows.push(row('td', lines[i]));
      out.push(el('div', { className: 'table' }, el('table', {}, rows)));
    } else if ((m = /^\s*(?:[-*+]|(\d{1,4})[.)])\s+/.exec(l))) {
      const list = m[1] ? el('ol', { start: +m[1] }) : el('ul');
      const same = m[1] ? /^\s*\d{1,4}[.)]\s+/ : /^\s*[-*+]\s+/;
      while (i < lines.length && same.test(lines[i])) {
        let item = lines[i++].replace(same, '');
        while (i < lines.length && /^\s+\S/.test(lines[i]) && !same.test(lines[i])) item += ' ' + lines[i++].trim();
        list.append(el('li', {}, inline(item)));
      }
      out.push(list);
    } else if (!l.trim()) {
      i++;
    } else {
      const from = i++;
      while (i < lines.length && lines[i].trim() && !/^\s*([-*+]|\d{1,4}[.)])\s|^#{1,6}\s|^\s*(```|~~~)/.test(lines[i])) i++;
      out.push(el('p', {}, inline(lines.slice(from, i).join('\n'))));
    }
  }
  return out;
}

// ---- drawing ----

const large = el('dialog', { on: { click: () => large.close() } });
document.body.append(large);
function picture(p, n) {
  const img = el('img', { alt: p.caption || `Picture ${n + 1}` });
  img.addEventListener('click', () => {
    large.replaceChildren(el('img', { src: img.src, alt: img.alt }));
    large.showModal();
  });
  const it = el('figure', {}, el('figcaption', {}, p.caption), img);
  call('shown', { n }).then(r => r.blob()).then(b => (img.src = URL.createObjectURL(b)))
    .catch(e => img.replaceWith(el('span', { className: 'dim' }, `Not here: ${e.message}`)));
  return it;
}

function wrote() {
  const text = el('div', { className: 'text' }, markdown(ask.wrote ?? ''));
  const all = el('button', { type: 'button', className: 'quiet', hidden: true, on: { click: () => { text.classList.remove('long'); all.remove(); } } }, 'Show all of it');
  requestAnimationFrame(() => {
    if (text.scrollHeight > 420) { text.classList.add('long'); all.hidden = false; }
  });
  const where = [ask.project, ask.machine, ask.at].filter(Boolean).join(' · ');
  return el('section', { className: 'wrote' }, el('p', { className: 'dim' }, el('b', {}, ask.who), ` wrote · ${where}`), text, all,
    ask.pictures.length ? el('div', { className: 'pics' }, ask.pictures.map(picture)) : null);
}

function one(q, i) {
  const g = given[i];
  const box = el('section', { className: 'ask' }, el('h1', {}, inline(q.text)));
  const inputs = q.options.map((o, n) => {
    const input = el('input', { type: q.several ? 'checkbox' : 'radio', name: `q${i}`, checked: g.picked.has(n + 1) });
    let was = false; // a choice is taken back by another press on it
    input.addEventListener('pointerdown', () => (was = input.checked));
    input.addEventListener('click', () => {
      if (!q.several && was) input.checked = false;
      was = false;
      g.picked = new Set(inputs.flatMap((x, n) => (x.checked ? [n + 1] : [])));
      changed();
    });
    box.append(el('label', { className: 'option', on: { pointerdown: () => (was = input.checked) } }, input,
      el('span', {}, el('b', {}, o.label), q.pick === n + 1 ? el('span', { className: 'pick' }, 'suggested') : null,
        o.text ? el('span', { className: 'dim' }, o.text) : null,
        q.pick === n + 1 && q.why ? el('span', { className: 'dim' }, q.why) : null)));
    return input;
  });
  const words = el('textarea', { value: g.words, placeholder: q.options.length ? 'Or say it in your own words' : 'Your answer', ariaLabel: 'Your own words' });
  const added = el('div', { className: 'added' });
  const file = el('input', { type: 'file', accept: TYPES.join(), multiple: true, hidden: true, on: { change: () => { add(file.files); file.value = ''; } } });
  const own = el('div', { className: 'own' }, words, added, el('div', { className: 'foot' },
    el('span', { className: 'dim' }, 'Paste or drop pictures here'), file,
    el('button', { type: 'button', className: 'quiet', on: { click: () => file.click() } }, 'Add a picture')));
  const thumbs = () => {
    added.hidden = !g.pictures.length;
    added.replaceChildren(...g.pictures.map(p => el('span', {}, el('img', { src: p.url, alt: p.file.name }),
      el('button', { type: 'button', ariaLabel: 'Remove this picture', on: { click: () => { g.pictures = g.pictures.filter(x => x !== p); thumbs(); changed(); } } }, '×'))));
  };
  function add(files) {
    for (const f of files) {
      if (!TYPES.includes(f.type)) note = `${f.name || 'That'} is no picture that can be sent: PNG, JPEG, GIF or WebP.`;
      else if (f.size > LARGEST) note = `${f.name || 'That picture'} is larger than 10 MB.`;
      else if (given.flatMap(g => g.pictures).length >= MOST) note = `At most ${MOST} pictures.`;
      else g.pictures.push({ file: f, url: URL.createObjectURL(f) });
    }
    thumbs();
    changed();
  }
  g.add = add;
  words.addEventListener('input', () => { g.words = words.value; changed(); });
  words.addEventListener('keydown', e => { if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) send(e); });
  own.addEventListener('dragover', e => own.classList.add('over'));
  own.addEventListener('dragleave', e => { if (!own.contains(e.relatedTarget)) own.classList.remove('over'); });
  own.addEventListener('drop', () => own.classList.remove('over'));
  thumbs();
  box.append(own);
  g.own = own;
  return box;
}
// Pictures count wherever they are pasted or dropped, and a file never opens in the page's place.
const target = e => given.find(g => g.own?.contains(e.target)) ?? given[0];
addEventListener('dragover', e => e.preventDefault());
addEventListener('drop', e => {
  e.preventDefault();
  if (e.isTrusted && drawn === 'open' && e.dataTransfer.files.length) target(e).add(e.dataTransfer.files);
});
addEventListener('paste', e => {
  if (!e.isTrusted || drawn !== 'open' || !e.clipboardData.files.length) return;
  e.preventDefault();
  target(e).add(e.clipboardData.files);
});

const full = g => g.picked.size || g.words.trim() || g.pictures.length;
let button, said;
function changed() {
  typed = Date.now();
  button.disabled = !given.every(full);
  said.textContent = note;
  note = '';
}

function answers() {
  return ask.questions.map((q, i) => el('div', {},
    ask.questions.length > 1 ? el('p', { className: 'dim' }, q.text) : null,
    el('p', {}, [...[...given[i].picked].map(n => q.options[n - 1].label), given[i].words.trim()].filter(Boolean).join('\n')),
    given[i].pictures.length ? el('div', { className: 'added' }, given[i].pictures.map(p => el('span', {}, el('img', { src: p.url, alt: '' })))) : null));
}
const card = (kind, title, ...inside) => el('section', { className: `card ${kind}`, role: 'status' }, el('h2', {}, title), ...inside);
const kept = () => {
  const words = given.map(g => g.words.trim()).filter(Boolean).join('\n\n');
  if (!given.some(full)) return [];
  const copy = el('button', { type: 'button', on: { click: () => navigator.clipboard.writeText(words).then(() => (copy.textContent = 'Copied')) } }, 'Copy your words');
  return [el('p', { className: 'dim' }, 'What you had here, not sent:'), ...answers(), words ? el('div', { className: 'go' }, copy) : null];
};

function draw(now) {
  const state = gone ? 'gone' : now.state;
  if (state === drawn && state !== 'held') return;
  if (state === 'held' && drawn === 'held') return void (main.querySelector('.left').textContent = `${now.left}`);
  if (state !== drawn) since = performance.now();
  drawn = state;
  const asked = () => ask.questions.map(q => el('h1', {}, inline(q.text)));
  const below = {
    open: () => {
      button = el('button', { type: 'button', className: 'send', on: { click: send } }, 'Send');
      said = el('span', { className: 'dim', role: 'status' });
      return [...ask.questions.map(one), el('div', { className: 'go' }, button, said)];
    },
    terminal: () => [...asked(), card('over', "This can't be undone", el('p', {}, 'Answer it in pooltime view.'))],
    held: () => [...asked(), card('', el('span', {}, `Goes to ${ask.who} in `, el('span', { className: 'left' }, `${now.left}`), ' s'), ...answers(),
      el('div', { className: 'go' }, el('button', { type: 'button', on: { click: back } }, 'Take back')))],
    sending: () => [...asked(), card('', `Sending to ${ask.who} …`, ...answers())],
    waiting: () => [...asked(), card('', `Waits for ${ask.who}`, el('p', {}, now.why ?? ''), ...answers(),
      el('div', { className: 'go' }, el('button', { type: 'button', on: { click: back } }, 'Take back')))],
    sent: () => [...asked(), card('sent', `✓ ${ask.who} has your answer`, ...answers(), el('p', { className: 'dim' }, 'You can close this page.'))],
    over: () => [...asked(), card('over', 'This question is over', el('p', {}, now.why ?? ''), ...kept())],
    gone: () => [...asked(), card('over', 'pooltime view was closed', el('p', {}, 'This page can no longer send. Open the question again from pooltime view.'), ...kept())],
  }[state]();
  main.replaceChildren(...(ask.wrote || ask.pictures.length ? [wrote()] : [el('p', { className: 'dim' }, `${ask.who} asks`)]), ...below);
  if (state === 'open') changed(), (typed = 0);
  document.title = ({ sent: '✓ ', over: '– ', gone: '– ' }[state] ?? '') + ask.questions[0].text;
}

// ---- sending: only on a real press, and not on one that was meant for something else ----

const soon = () => performance.now() - since < SETTLED;
for (const what of ['focus', 'resize']) addEventListener(what, () => (since = performance.now()));
document.addEventListener('visibilitychange', () => (since = performance.now()));

async function send(e) {
  if (!e.isTrusted || drawn !== 'open' || button.disabled) return;
  if (soon()) return void (said.textContent = 'Press once more.');
  button.disabled = true;
  try {
    const all = [];
    for (const g of given) {
      for (const p of g.pictures) p.id ??= (await (await call('picture', p.file, p.file.type)).json()).id;
      all.push({ picked: [...g.picked], words: g.words, pictures: g.pictures.map(p => p.id) });
    }
    take(await (await call('answer', { version: ask.version, answers: all })).json());
  } catch (err) {
    if (err.status === undefined) return lost();
    button.disabled = false;
    said.textContent = err.message;
  }
}
async function back(e) {
  if (e.isTrusted) await call('back').then(r => r.json()).then(take, err => err.status === undefined && lost());
}

// ---- what the view says ----

function lost() {
  // Another program could have the port by now: it is told nothing more.
  gone = true;
  if (ask) draw({});
  else main.replaceChildren(card('over', 'Open it again from pooltime view', el('p', {}, 'This page can be opened once, and only while pooltime view runs.')));
}
function take(now) {
  if (now.ask && now.ask.version !== ask?.version) {
    const same = ask && now.ask.questions.length === given.length;
    given = now.ask.questions.map((_, i) => ({ picked: new Set(), words: same ? given[i].words : '', pictures: same ? given[i].pictures : [] }));
    const before = ask;
    ask = now.ask;
    drawn = '';
    draw(now);
    if (before && drawn === 'open') said.textContent = 'The question changed: look at it again.';
  } else draw(now);
}
async function look() {
  if (gone) return;
  try {
    take(await (await call('now', { typed: typed > Date.now() - 600_000, version: ask?.version })).json());
  } catch (e) {
    if (e.status === undefined || !ask || e.status === 403) return lost();
  }
  if (!gone && !['sent', 'over'].includes(drawn)) setTimeout(look, drawn === 'held' || drawn === 'sending' ? 500 : 2000);
}
// What another page frames or opened is nobody's own.
if (self === top && !opener) look();
addEventListener('beforeunload', e => { if (drawn === 'open' && given.some(full)) e.preventDefault(); });
