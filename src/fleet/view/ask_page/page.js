// The page of a question, which goes on to the next one that waits where it was opened from an assistant's page
// (docs/superpowers/specs/2026-12-31-answer-on-page-design.md). What a session wrote only ever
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
let whyDrawn;
let since = performance.now();
let typed = 0;
let gone = false;
let heard; // how it stood when the view said so last
let sending = false; // Send was pressed, and the view hasn't said what came of it
let out = false; // and the answer was handed to the view
let changing = false; // the owner changes an answer that is there
let before; // what was in the fields when they began to
let pressed; // what Send was pressed for
let mine; // the answer from here that arrived last: what was given, and how the list has it once that is read
let base; // what stands in the fields without being unsent: what was sent, or the answer to change
// Each question that the page was shown has its step, and an answer names the one that it is for.
let step = 0, turn = 0;
let stack; // what else waits; without it the page has its one question
const left = new Map(); // what was in the fields of the steps that are not on the screen
let went; // this one was left with its answer on its way
let advance = false; // Send was pressed here: on to the next once the answer is on its way
let wants; // the step whose answer they want to change

const el = (name, props = {}, ...inside) => {
  const { on, ...rest } = props;
  const e = Object.assign(document.createElement(name), rest);
  for (const [what, f] of Object.entries(on ?? {})) e.addEventListener(what, f);
  e.append(...inside.flat().filter(x => x != null && x !== false && x !== ''));
  return e;
};

async function call(what, body, type, at = step) {
  const r = await fetch(`http://127.0.0.1:${port}/${what}`, {
    method: 'POST', cache: 'no-store', credentials: 'omit', referrerPolicy: 'no-referrer',
    headers: { 'x-pooltime-key': key, 'x-pooltime-page': page, 'x-pooltime-step': String(at), 'content-type': type ?? 'application/json' },
    body: type ? body : JSON.stringify(body ?? {}),
  });
  if (!r.ok) throw Object.assign(new Error((await r.text()).slice(0, 300)), { status: r.status });
  return r;
}

// ---- what a session wrote: a little Markdown, as elements ----

// Its parts are bounded, so no text takes long. What isn't drawn as what it says is left as it stands.
const INLINE = /(`{1,3})([^`]+)\1|(?<![\w*])\*\*(\S(?:[\s\S]*?\S)?)\*\*(?!\w)|\[([^\]\n]{1,300})\]\(<?([^\s)>]{1,2000})>?\)|(https?:\/\/[^\s<>"')\]]+)/;
function link(to, text) {
  if (!/^https?:\/\//i.test(to)) return el('span', {}, `${text} (${to})`);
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
    if ((m = /^\s*(```+|~~~+)\s*([\w+#.-]*)\s*$/.exec(l))) {
      const end = lines.findIndex((x, n) => n > i && x.trim() === m[1]);
      if (m[2]) out.push(el('p', { className: 'dim' }, m[2]));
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
      const same = m[1] ? /^\s*(\d{1,4})[.)]\s+/ : /^\s*[-*+]\s+/;
      while (i < lines.length && same.test(lines[i])) {
        const n = +same.exec(lines[i])[1];
        let item = lines[i++].replace(same, '');
        while (i < lines.length && /^\s+\S/.test(lines[i]) && !same.test(lines[i])) item += ' ' + lines[i++].trim();
        list.append(el('li', n ? { value: n } : {}, inline(item)));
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
function enlarge(img) {
  large.replaceChildren(el('img', { src: img.src, alt: img.alt }));
  large.showModal();
}
function picture(p, n) {
  const img = el('img', { alt: p.caption || `Picture ${n + 1}` });
  img.addEventListener('click', () => enlarge(img));
  if (p.link?.startsWith('https://')) return el('figure', {}, el('figcaption', {}, p.caption), link(p.link, p.link));
  if (p.link) return el('figure', {}, el('figcaption', {}, p.caption), el('a', { href: p.link, target: '_blank', rel: 'noopener noreferrer', referrerPolicy: 'no-referrer' }, 'Open the file'));
  const it = el('figure', {}, el('figcaption', {}, p.caption), img);
  call('shown', { n }).then(r => r.blob()).then(b => (img.src = URL.createObjectURL(b)))
    .catch(e => img.replaceWith(el('span', { className: 'dim' }, `Not here: ${e.message}`)));
  return it;
}

const where = x => [x.project, x.machine].filter(Boolean).map(x => el('span', {}, ` · ${x}`));
function wrote() {
  // The end of a long text is what stands nearest to the question: the rest is a press away.
  const text = el('div', { className: 'text' }, el('div', {}, markdown(ask.wrote ?? '')));
  const all = el('button', { type: 'button', className: 'quiet', hidden: true, on: { click: () => { text.classList.remove('long'); all.remove(); } } }, 'Show what came before');
  requestAnimationFrame(() => {
    if (text.scrollHeight > 520) { text.classList.add('long'); all.hidden = false; }
  });
  const by = ask.by ?? ask;
  return el('section', { className: 'wrote' }, el('p', { className: 'dim from' }, 'From ', el('b', {}, by.who), where(by)), all, text,
    ask.run ? [el('p', {}, `In Terminal, on ${ask.run.on}:`), el('pre', {}, ask.run.text)] : null,
    ask.pictures.length ? el('div', { className: 'pics' }, ask.pictures.map(picture)) : null);
}

function one(q, i) {
  const g = given[i];
  const box = el('section', { className: 'ask' }, el('h1', {}, inline(q.text)), q.more ? markdown(q.more) : null);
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
      el('span', {}, el('b', {}, o.label), o.text ? el('span', { className: 'dim' }, o.text) : null,
        q.pick === n + 1 ? el('span', { className: 'pick' }, (ask.by ? `Suggested by ${ask.by.who}` : 'Suggested') + (q.why ? `: ${q.why}` : '')) : null)));
    return input;
  });
  const words = el('textarea', { value: g.words, ariaLabel: 'Your own words' });
  const added = el('div', { className: 'added' });
  const file = el('input', { type: 'file', accept: TYPES.join(), multiple: true, hidden: true, on: { change: () => { add(file.files); file.value = ''; } } });
  const no = el('div', { className: 'no', role: 'status', hidden: true });
  const own = el('div', { className: 'own' }, words, added, no, el('div', { className: 'foot dim' }, 'Paste or drop pictures, or ', file,
    el('button', { type: 'button', className: 'quiet', on: { click: () => file.click() } }, 'choose them')));
  g.hint = () => {
    const picked = [...g.picked].map(n => q.options[n - 1].label).join(', ');
    words.placeholder = !q.options.length ? 'Your answer' : q.alone ? 'Or write what should be different' : picked ? `Add to “${picked}” (optional)` : 'Or write your own answer';
  };
  g.hint();
  const thumbs = () => {
    added.hidden = !g.pictures.length;
    added.replaceChildren(...g.pictures.map(p => el('span', {}, el('img', { src: p.url, alt: p.file.name, on: { click: e => enlarge(e.target) } }),
      el('button', { type: 'button', ariaLabel: 'Remove this picture', on: { click: () => { g.pictures = g.pictures.filter(x => x !== p); drop([p]); thumbs(); changed(); } } }, '×'))));
  };
  function add(files) {
    let why = '';
    for (const f of files) {
      if (!TYPES.includes(f.type)) why = 'Not added: only PNG, JPEG, GIF or WebP.';
      else if (f.size > LARGEST) why = 'Not added: larger than 10 MB.';
      else if (given.flatMap(g => g.pictures).length >= MOST) why = `Not added: ${MOST} pictures at most.`;
      else g.pictures.push({ file: f, url: URL.createObjectURL(f) });
    }
    [no.textContent, no.hidden] = [why, !why];
    thumbs();
    changed();
  }
  g.add = add;
  words.addEventListener('input', () => { g.words = words.value; changed(); });
  own.addEventListener('dragover', () => own.classList.add('over'));
  own.addEventListener('dragleave', e => { if (!own.contains(e.relatedTarget)) own.classList.remove('over'); });
  own.addEventListener('drop', () => own.classList.remove('over'));
  thumbs();
  box.append(own);
  g.own = own;
  return box;
}
// The view has those that were on their way once: they no longer count there.
const drop = all => all.forEach(p => {
  if (p.id) call('drop', { id: p.id }).catch(() => {});
  p.id = undefined;
});
// Pictures count wherever they are pasted or dropped, and a file never opens in the page's place.
const target = e => given.find(g => g.own?.contains(e.target)) ?? given[0];
addEventListener('dragover', e => e.preventDefault());
addEventListener('drop', e => {
  e.preventDefault();
  if (e.isTrusted && drawn === 'open' && e.dataTransfer.files.length) target(e).add(e.dataTransfer.files);
});
addEventListener('paste', e => {
  if (!e.isTrusted || drawn !== 'open' || !e.clipboardData.files.length) return;
  // Words copied from a document bring a picture of themselves; a copied file only its name.
  if (e.clipboardData.types.includes('text/html') && e.clipboardData.getData('text/plain').trim()) return;
  e.preventDefault();
  target(e).add(e.clipboardData.files);
});

const full = g => g.picked.size || g.words.trim() || g.pictures.length;
const copy = all => all.map(g => ({ picked: new Set(g.picked), words: g.words, pictures: [...g.pictures] }));
const same = (a, b) => a?.length === b?.length && a.every((g, i) =>
  [...g.picked].sort().join() === [...b[i].picked].sort().join() && g.words.trim() === b[i].words.trim()
  && g.pictures.length === b[i].pictures.length && g.pictures.every((p, n) => p === b[i].pictures[n]));
const unsent = () => given.some(full) && !(base && same(given, base));
let button, said;
function changed() {
  typed = Date.now();
  // A yes with words beside it would be no yes.
  const mixed = ask.questions.find((q, i) => q.alone && given[i].picked.size && (given[i].words.trim() || given[i].pictures.length));
  button.disabled = !given.every(full) || (changing && !unsent()) || !!mixed;
  said.textContent = mixed ? `“${mixed.options[[...given[ask.questions.indexOf(mixed)].picked][0] - 1].label}” goes alone: take it back, or what you added.` : '';
  for (const g of given) g.hint();
}

function answers(all) {
  return ask.questions.map((q, i) => el('div', {},
    ask.questions.length > 1 ? el('p', { className: 'dim' }, q.text) : null,
    el('p', {}, [...[...all[i].picked].map(n => q.options[n - 1]?.label), all[i].words.trim()].filter(Boolean).join('\n')),
    all[i].pictures.length ? el('div', { className: 'added' }, all[i].pictures.map(p => el('span', {}, el('img', { src: p.url, alt: '' })))) : null));
}
// What an answer says of its pictures is for the session that gets them.
const IMAGE = /\s*\[Image #\d+(?:: [^\]]*)?\]/g;
const plain = text => text.replace(IMAGE, '');
const images = text => (text.match(IMAGE) ?? []).length;
const many = n => (n > 1 ? `${n} pictures` : 'a picture');
// The answer that is there is the one from here.
const own = () => mine && (mine.text === undefined || mine.text === ask.answer?.text);
// Whether `has` is what `all` says: another one could have taken its place before it was read.
function fits([g], has) {
  if (!g.words.trim() && !g.pictures.length) return g.picked.has(has.picked);
  const says = [[...g.picked].map(n => ask.questions[0].options[n - 1]?.label).join(', '), g.words.trim()].filter(Boolean).join(' — ');
  return !has.picked && plain(has.text).trim() === says && images(has.text) === g.pictures.length;
}
function answer() {
  if (own()) return answers(mine.given);
  const { text } = ask.answer, n = images(text);
  return [el('p', {}, plain(text)), n ? el('p', { className: 'dim' }, `with ${many(n)}`) : null];
}
function changes() {
  const { text } = ask.answer, n = images(text), says = plain(text).trim();
  const short = says.length > 120 ? `${[...says].slice(0, 120).join('')}…` : says;
  const what = [short && `“${short}”`, n && `with ${many(n)}`].filter(Boolean).join(' ');
  return `You answered ${what}. Send replaces that${n && !own() ? `: add the ${n > 1 ? 'pictures' : 'picture'} again to keep ${n > 1 ? 'them' : 'it'}` : ''}.`;
}
const card = (kind, title, ...inside) => el('section', { className: `card ${kind}`, role: 'status' }, typeof title === 'string' ? el('h2', {}, title) : title, ...inside);
// Those that only the view can carry out go when it is gone.
const does = (what, click) => el('button', { type: 'button', className: 'asks', on: { click } }, what);
// A press on what only just came up was meant for something else.
const press = click => e => { if (e.isTrusted && !sending && !soon()) click(); };
// Each draw puts them where they are, and what else waits changes them without drawing anew.
const above = el('div'), foot = el('div');
let lined = 0;
const quoted = said => ` · “${said}”`;
function row(l) {
  const [kind, title, what, click] = {
    sent: ['', `✓ ${l.who} has your answer`, l.change && 'Change it', () => { wants = l.step; move('go', { to: l.step }); }],
    sending: ['warn', `Sending to ${l.who} …`],
    waiting: ['warn', `Not there yet, trying again: ${l.who}`, l.back && 'Take back',
      () => call('back', {}, undefined, l.step).then(() => move('go', { to: l.step }), err => err.status === undefined && lost())],
    failed: ['warn', `Your answer to ${l.who} was not sent`, 'Go to it', () => move('go', { to: l.step })],
    unsure: ['warn', `Your answer to ${l.who} may have arrived before another one`, 'Go to it', () => move('go', { to: l.step })],
  }[l.state];
  return el('div', { className: `done ${kind}`, role: 'status' }, el('span', {}, el('b', {}, title), quoted(l.said)), what && !gone && does(what, press(click)));
}
function around() {
  if (!stack) return;
  // What moves what is under it takes no press at once.
  if (stack.lines.length !== lined) [lined, since] = [stack.lines.length, performance.now()];
  const { more, end } = stack;
  above.replaceChildren(...[...stack.lines.map(row), !end && more && el('p', { className: 'dim' }, `${more} more ${more > 1 ? 'wait' : 'waits'} after this one`)].filter(Boolean));
  const moves = !gone && !['open', 'sending', 'loading'].includes(drawn) && more;
  foot.replaceChildren(...(moves ? [el('div', { className: 'go' }, el('button', { type: 'button', className: 'send asks', on: { click: press(() => move('next', {})) } }, 'Next question'))] : []));
}
function finished() {
  const { more, skipped, only } = stack;
  const waits = skipped.length || only.length;
  return [
    more ? card('', `${more} more ${more > 1 ? 'wait' : 'waits'}`) : card('sent', '✓ That was the last one', el('p', {}, 'Nothing else waits for an answer on this page.')),
    waits ? card('', 'Still waiting',
      skipped.flatMap(s => [el('p', {}, `You skipped: “${s.title}”`), el('div', { className: 'go' }, does('Show it', press(() => move('go', { to: s.step }))))]),
      only.length ? el('p', {}, `Only in pooltime view: ${only.map(t => `“${t}”`).join(', ')}.`) : null) : null,
  ].filter(Boolean);
}
async function move(what, body) {
  try {
    take(await (await call(what, body)).json());
  } catch (err) {
    if (err.status === undefined || err.status === 403) lost();
  }
}
const head = (title, more) => el('div', { className: 'head' }, el('h2', {}, title), more);
function toCopy(all) {
  const words = all.map(g => g.words.trim()).filter(Boolean).join('\n\n');
  const button = el('button', { type: 'button', on: { click: () => navigator.clipboard.writeText(words).then(() => (button.textContent = 'Copied')) } }, 'Copy text');
  return words ? el('div', { className: 'go' }, button) : null;
}
const kept = (why = 'Not sent:') => (unsent() ? [el('p', { className: 'dim' }, why), ...answers(given), toCopy(given)] : []);

// The answer that is there, to be changed.
function begin() {
  const { picked, text } = ask.answer;
  given = own() ? copy(mine.given) : [{ picked: new Set(picked ? [picked] : []), words: picked ? '' : plain(text), pictures: [] }];
  base = copy(given);
}
function change() {
  [changing, before] = [true, [copy(given), base]];
  if (!unsent()) begin();
  draw({ state: 'open' });
}
function keep() {
  const had = given.flatMap(g => g.pictures);
  changing = false;
  [given, base] = before;
  drop(had.filter(p => !given.some(g => g.pictures.includes(p))));
  draw({ state: 'open' });
}
function draw(now) {
  const has = !!ask?.answer && !changing && now.state === 'open';
  const state = gone ? 'gone' : stack?.end ? 'end' : has ? 'answered' : !ask && now.state === 'open' ? 'loading' : now.state;
  const why = [now.why, now.said, now.read, has, state === 'end' && JSON.stringify([stack.more, stack.skipped, stack.only])].join();
  if (state === drawn && why === whyDrawn) return around();
  whyDrawn = why;
  if (state !== drawn) since = performance.now();
  drawn = state;
  // One that was over before it was shown is known by nothing but that.
  const asked = () => (ask?.questions ?? []).map(q => el('h1', {}, inline(q.text)));
  const below = {
    open: () => {
      button = el('button', { type: 'button', className: 'send', on: { click: send } }, 'Send');
      said = el('span', { className: 'dim', role: 'status' });
      const keys = el('span', { className: 'dim keys' }, /Mac/.test(navigator.platform) ? '⌘ Enter' : 'Ctrl Enter');
      return [changing && el('p', { className: 'changes' }, changes()), ...ask.questions.map(one),
        el('div', { className: 'go' }, button, keys, changing && el('button', { type: 'button', className: 'quiet', on: { click: keep } }, 'Keep my old answer'), said,
          stack && !changing && el('button', { type: 'button', className: 'quiet skip asks', on: { click: press(() => move('next', { skip: true })) } }, 'Skip for now'))].filter(Boolean);
    },
    loading: () => [card('', 'It can’t be shown yet')],
    end: finished,
    terminal: () => [...asked(), card('over', 'Answer it in pooltime view', el('p', {}, now.why ?? ''), ...kept())],
    sending: () => [...asked(), card('way', 'Sending …', ...answers(pressed ?? given))],
    waiting: () => [...asked(), card('way', now.back ? head('Not there yet, trying again', does('Take back', back)) : 'Checking whether it arrived', el('p', {}, now.why ?? ''), ...answers(pressed ?? given))],
    sent: () => [...asked(), card('sent', `✓ ${ask.who} has your answer`, ...answers(mine.given))],
    answered: () => [...asked(), card('sent', head(`✓ ${ask.who} has ${now.read ? 'read ' : ''}your answer`,
      has && does('Change it', change)), ...answer(), has || now.read ? null : el('p', { className: 'dim' }, 'This one can’t be changed.'),
      ...kept(changing ? 'Too late to change: the assistant has read it. Your change was not sent:' : undefined))],
    there: () => [...asked(), card('sent', '✓ You answered it in pooltime view', now.said ? el('p', {}, now.said) : null, ...kept())],
    over: () => [...asked(), card(unsent() ? 'over' : '', 'This question is over', el('p', {}, now.why ?? ''), ...kept())],
    gone: () => [...asked(), out
      ? card('over', 'Your answer may not have arrived', el('p', {}, 'This page is cut off from pooltime view. Look at the question there.'), ...answers(pressed ?? given), toCopy(pressed ?? given))
      : card('over', 'This page can no longer send', el('p', {}, 'Open the question again from pooltime view.'), ...kept())],
  }[state]();
  const shown = state !== 'end' && ask;
  const framed = shown && (ask.wrote || ask.run || ask.pictures.length);
  const asks = shown && (!framed || ask.by) && el('p', { className: 'dim' }, `${ask.who} asks`, framed ? where(ask) : null);
  main.replaceChildren(...[stack && above, framed && wrote(), asks].filter(Boolean), ...below, ...(stack ? [foot] : []));
  around();
  if (state === 'open') changed(), (typed = 0);
  document.title = state === 'end' ? '✓ Nothing more waits' : ({ sent: '✓ ', answered: '✓ ', there: '✓ ', over: '– ', gone: '– ' }[state] ?? '') + (ask?.questions[0].text ?? 'A question');
}

// ---- sending: only on a real press, and not on one that was meant for something else ----

const soon = () => performance.now() - since < SETTLED;
for (const what of ['focus', 'resize']) addEventListener(what, () => (since = performance.now()));
document.addEventListener('visibilitychange', () => (since = performance.now()));

document.addEventListener('keydown', e => { if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.repeat) send(e); });
async function send(e) {
  if (!e.isTrusted || drawn !== 'open' || button.disabled) return;
  if (soon()) return void (said.textContent = 'Not sent yet. Press Send again.');
  // The question can change while its pictures are on their way: the press was for this one.
  const { version } = ask;
  sending = true;
  advance = !!stack;
  pressed = copy(given);
  draw({ state: 'sending' });
  try {
    const all = [];
    for (const g of pressed) {
      for (const p of g.pictures) p.id ??= (await (await call('picture', p.file, p.file.type)).json()).id;
      all.push({ picked: [...g.picked], words: g.words, pictures: g.pictures.map(p => p.id) });
    }
    if (!sending) return;
    out = true;
    take(await (await call('answer', { version, answers: all })).json());
  } catch (err) {
    // Ended by another page, the key says nothing of what became of it.
    if (err.status && err.status !== 403) out = false;
    if (err.status === undefined || err.status === 403) return lost();
    if (!sending) return;
    sending = advance = false;
    draw({ state: 'open' });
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
  // What was said of an answer that arrived is still so.
  if (['sent', 'answered', 'there', 'end'].includes(drawn)) for (const b of main.querySelectorAll('.asks')) b.remove();
  else if (ask) draw({});
  else main.replaceChildren(card('', 'This page can no longer send', el('p', {}, 'Open the question again from pooltime view.')));
}
// What is in the fields stays with its step.
function enter(to) {
  left.set(step, { ask, given, base, mine, changing, before, went: sending || drawn === 'sending' || drawn === 'waiting' || advance });
  const d = left.get(to) ?? {};
  left.delete(to);
  ({ ask = null, given = [], base, mine, changing = false, before, went } = d);
  [step, pressed, heard, sending, out, advance, drawn, typed] = [to, undefined, undefined, false, false, false, '', 0];
}
function take({ ask: asks, note, maybe, ...now }) {
  if (now.stack) {
    // Of a step that the page has left since.
    if (now.turn < turn) return;
    turn = now.turn;
    stack = now.stack;
    if (now.step !== step) enter(now.step);
  }
  const other = asks && asks.version !== ask?.version;
  // The view hasn't heard of the press yet.
  if (sending && now.state === 'open' && !note && !other) return;
  heard = now;
  sending = false;
  out = ['sending', 'waiting'].includes(now.state);
  // Left with its answer on the way: it went only where the view says so.
  if (went && now.state === 'open' && !now.ours) went = false;
  if (went && now.ours && (now.state === 'answered' || (now.state === 'open' && (asks ?? ask)?.answer))) {
    mine = { given: copy(given) };
    base = mine.given;
    for (const p of given.flatMap(g => g.pictures)) p.id = undefined;
  }
  if (now.state === 'sent' || now.state === 'answered') went = false;
  if (now.state === 'sent') {
    [mine, changing] = [{ given: pressed ?? copy(given) }, false];
    given = copy(mine.given);
    base = mine.given;
    for (const p of given.flatMap(g => g.pictures)) p.id = undefined; // the view has given them on
  }
  const first = !ask, was = ask;
  if (asks) ask = asks;
  // What may have arrived is not unsent.
  if (maybe) [base, changing] = [copy(given), false];
  if (now.state !== 'sent' && mine?.text === undefined && ask?.answer && mine) mine.text = fits(mine.given, ask.answer) ? ask.answer.text : null;
  // The answer is on its way: the next one comes up in the place of what became of it.
  if (advance && !stack.end && ['sent', 'waiting'].includes(now.state)) return void move('next', {});
  if (advance && now.state !== 'sending') advance = false;
  if (other) {
    // What was written stays, and what was picked where it still says the same.
    const still = (q, i) => was?.questions[i]?.text === q.text;
    const picks = (q, i) => JSON.stringify(was.questions[i].options) === JSON.stringify(q.options);
    const had = given.flatMap(g => g.pictures), kept = base && same(given, base);
    given = asks.questions.map((q, i) => (still(q, i) ? { ...given[i], picked: picks(q, i) ? given[i].picked : new Set() } : { picked: new Set(), words: '', pictures: [] }));
    if (kept || maybe) base = copy(given);
    drop(had.filter(p => !given.some(g => g.pictures.includes(p))));
    const at = document.activeElement, field = [...main.querySelectorAll('textarea')].indexOf(at);
    const where = field >= 0 && [at.selectionStart, at.selectionEnd];
    const wrote = typed, rest = a => JSON.stringify({ ...a, version: 0, answer: 0 });
    const only = was?.answer && asks.answer && rest(was) === rest(asks);
    if (!ask.answer) changing = false;
    // It is another answer that they change now.
    else if (changing && !unsent()) begin();
    drawn = '';
    draw(now);
    typed = wrote;
    if (where) {
      const now = main.querySelectorAll('textarea')[field];
      now?.focus({ preventScroll: true });
      now?.setSelectionRange(...where);
    }
    if (!first && drawn === 'open') said.textContent = only ? 'You gave another answer meanwhile: look at it again.' : 'The question changed: look at it again.';
  } else draw(now);
  if (note && drawn === 'open') said.textContent = note;
  if (wants === step && drawn === 'answered' && !now.read) {
    wants = undefined;
    change();
  }
}
// The view answers as soon as there is something else to say than what it said last, or after a while.
async function look() {
  if (gone) return;
  let wait = 0;
  try {
    take(await (await call('now', { typed: typed > Date.now() - 600_000, version: ask?.version, is: heard })).json());
  } catch (e) {
    if (e.status !== 503) return lost();
    wait = 2000;
    if (!ask) main.replaceChildren(card('', 'It can’t be shown yet', el('p', {}, e.message)));
  }
  // More can come to wait.
  if (!gone && (stack || !heard?.last)) setTimeout(look, wait);
}
// Only as the view opened it: another page could lay something over it, or lead the owner to it at the moment of a press.
if (self === top && !opener) look();
else lost();
const kepts = d => !d.went && d.given.some(full) && !(d.base && same(d.given, d.base));
addEventListener('beforeunload', e => {
  if ((drawn === 'open' && unsent()) || (sending && !out) || [...left.values()].some(kepts) || stack?.lines.some(l => l.state === 'failed')) e.preventDefault();
});
