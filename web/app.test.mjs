// Runs app.js, as it is, against made-up elements and a made-up pool: `node web/app.test.mjs`.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const script = fs.readFileSync(new URL('app.js', import.meta.url), 'utf8');
const html = fs.readFileSync(new URL('index.html', import.meta.url), 'utf8');

// ---- as much of a page as app.js uses ----

class Node {
  constructor() { this.parent = null; }
  remove() { if (this.parent) this.parent.kids = this.parent.kids.filter((k) => k !== this); this.parent = null; }
}
class Text extends Node {
  constructor(t) { super(); this.textContent = t; }
}
const dash = (k) => 'data-' + k.replace(/[A-Z]/g, (c) => '-' + c.toLowerCase());
class El extends Node {
  constructor(doc, tag) {
    super();
    Object.assign(this, { doc, tagName: tag.toUpperCase(), kids: [], on: {}, attrs: {}, style: {}, scrollLeft: 0, open: false });
    this.dataset = new Proxy({}, { get: (_, k) => this.attrs[dash(k)], set: (_, k, v) => ((this.attrs[dash(k)] = String(v)), true) });
    this.classList = {
      contains: (c) => this.className.split(' ').includes(c),
      toggle: (c, on) => { this.className = [...this.className.split(' ').filter((x) => x && x !== c), ...(on ? [c] : [])].join(' '); },
    };
  }
  setAttribute(k, v) { this.attrs[k] = String(v); if (k === 'value' || k === 'checked') this['_' + k] = undefined; }
  getAttribute(k) { return this.attrs[k] ?? null; }
  get className() { return this.attrs.class ?? ''; } set className(v) { this.attrs.class = v; }
  get id() { return this.attrs.id ?? ''; }
  get type() { return this.attrs.type ?? 'text'; }
  get hidden() { return 'hidden' in this.attrs; } set hidden(v) { if (v) this.attrs.hidden = ''; else delete this.attrs.hidden; }
  get checked() { return this._checked ?? 'checked' in this.attrs; } set checked(v) { this._checked = v; }
  get value() {
    if (this.tagName !== 'SELECT' || this._value !== undefined) return this._value ?? this.attrs.value ?? '';
    const o = this.all('option');
    return (o.find((x) => 'selected' in x.attrs) ?? o[0])?.attrs.value ?? '';
  }
  set value(v) { this._value = v; }
  addEventListener(what, f) { (this.on[what] ??= []).push(f); }
  appendChild(k) { k.remove(); k.parent = this; this.kids.push(k); return k; }
  replaceChildren(...all) { const at = this.doc.activeElement; for (const k of this.kids) k.parent = null; this.kids = []; all.forEach((k) => this.appendChild(k)); if (!this.doc.body.contains(at)) this.doc.activeElement = this.doc.body; }
  get textContent() { return this.kids.map((k) => k.textContent).join(''); }
  set textContent(t) { this.replaceChildren(new Text(t)); }
  contains(k) { for (; k; k = k.parent) if (k === this) return true; return false; }
  is(sel) { return sel.split(',').some((s) => { const m = /^([a-z0-9]*)(?:\.([a-z-]+))?(?:\[([a-z-]+)\])?$/.exec(s.trim()); return (!m[1] || this.tagName === m[1].toUpperCase()) && (!m[2] || this.classList.contains(m[2])) && (!m[3] || m[3] in this.attrs); }); }
  closest(sel) { for (let e = this; e; e = e.parent) if (e.is(sel)) return e; return null; }
  all(sel) { return this.kids.filter((k) => k instanceof El).flatMap((k) => [...(k.is(sel) ? [k] : []), ...k.all(sel)]); }
  querySelectorAll(sel) { return this.all(sel); }
  querySelector(sel) { return this.all(sel)[0] ?? null; }
  focus() { this.doc.activeElement = this; } blur() { this.doc.activeElement = this.doc.body; }
  scrollIntoView() { this.doc.shown = this; }
  setSelectionRange(a, b) { this.selectionStart = a; this.selectionEnd = b; }
  showModal() { this.open = true; } close() { this.open = false; this.fire('close'); }
  fire(what, more = {}) { for (const f of this.on[what] ?? []) f({ target: this, preventDefault() {}, ...more }); }
}

const settle = async () => { for (let i = 0; i < 30; i++) await new Promise((d) => setImmediate(d)); };

/// The page at `hash`, whose pool answers a call by `pool["GET /path"]` (a value, or a function of
/// the body): `{ status }` from 400 on is an error.
async function open(pool, { hash = '', stored = {}, manage = true } = {}) {
  const calls = [], timers = new Map(), tabs = [], doc = {};
  let clock = 0, ids = 0, selected = null;
  doc.body = new El(doc, 'body');
  doc.activeElement = doc.body;
  doc.documentElement = new El(doc, 'html');
  doc.body.dataset.mode = manage ? 'manage' : 'read-only';
  // The elements of index.html that have an id, and its tabs: flat, which is all app.js needs.
  const main = new El(doc, 'main');
  for (const [, tag, attrs] of html.slice(html.indexOf('<body')).matchAll(/<(\w+)([^>]*\b(?:id|data-view)="[^>]*)>/g)) {
    const el = tag === 'main' ? main : new El(doc, tag);
    for (const [, k, v] of attrs.matchAll(/([\w-]+)(?:="([^"]*)")?/g)) el.setAttribute(k, v ?? '');
    (tag === 'section' ? main : doc.body).appendChild(el);
  }
  const byId = (id) => doc.body.all('[id]').find((e) => e.id === id) ?? null;
  const document = Object.assign(doc, {
    readyState: 'complete', getElementById: byId, addEventListener() {},
    createElement: (t) => new El(doc, t), createElementNS: (_, t) => new El(doc, t), createTextNode: (t) => new Text(t),
    querySelectorAll: (s) => (s === '.tabs a' ? doc.body.all('a').filter((a) => a.dataset.view) : doc.body.all(s)),
  });
  const g = {
    document, Node, console, AbortController, URL, stored,
    location: { hash, search: '', pathname: '/' }, navigator: {},
    localStorage: { getItem: (k) => stored[k] ?? null, setItem: (k, v) => { stored[k] = v; } },
    setTimeout: (f, ms) => { timers.set(++ids, [f, clock + ms]); return ids; }, clearTimeout: (id) => timers.delete(id),
    addEventListener() {}, getSelection: () => ({ isCollapsed: !selected, anchorNode: selected }),
    open: () => { const t = { location: {}, closed: false, close() { this.closed = true; } }; tabs.push(t); return t; },
    fetch: async (url, o) => {
      const path = url.split('?')[0], what = o.method + ' ' + path;
      calls.push(what);
      const say = pool[what];
      const got = await (typeof say === 'function' ? say(o.body && JSON.parse(o.body)) : say ?? {});
      const ok = !(got.status >= 400);
      return { ok, status: ok ? 200 : got.status, json: async () => (ok ? got : { error: { message: got.message ?? 'refused' } }) };
    },
  };
  g.window = g;
  vm.runInNewContext(script, g);
  await settle();
  const view = () => main.all('section').find((s) => s.classList.contains('active'));
  return {
    calls, tabs, stored, byId, view, doc, settle,
    text: () => view().textContent,
    button: (words, n = 0) => view().all('button').filter((b) => b.textContent === words)[n],
    labelled: (words) => view().all('[aria-label]').find((e) => e.getAttribute('aria-label') === words),
    press: async (el) => { el.focus(); el.fire('click'); await settle(); },
    tick: async (el, on) => { el.focus(); el.checked = on; el.fire('change'); await settle(); },
    select: (node) => { selected = node; },
    /// Lets `ms` pass, with every timer due by then.
    wait: async (ms) => {
      const end = clock + ms;
      for (;;) {
        const due = [...timers].filter(([, [, at]]) => at <= end).sort((a, b) => a[1][1] - b[1][1])[0];
        if (!due) break;
        timers.delete(due[0]);
        clock = due[1][1];
        due[1][0]();
        await settle();
      }
      clock = end;
    },
  };
}

const STATUS = 'GET /api/v1/status', LOGIN = (id) => `POST /api/v1/accounts/${id}/login`;
const account = (id, more = {}) => ({ id, provider: 'anthropic', status: 'ready', windows: [], priority: 100, weight: 1, in_flight: 0, sessions: 0, seven_day_used: 0.2, seven_day_left: 0.8, ...more });
const status = (more = {}) => ({ now: new Date().toISOString(), version: '1.0.0', accounts: [account('beta'), account('alpha')], mapping: { enabled: true, mappings: [] }, profiles: [], ...more });
const request = (id, more = {}) => ({ id, time: new Date().toISOString(), model: 'm-' + id, outcome: 'completed', status: 200, attempts: 1, ...more });
/// A promise and the function that settles it.
const later = () => { let go; const p = new Promise((d) => { go = d; }); return [p, go]; };

const tests = {
  async 'the chosen order of the accounts is there again after a reload'() {
    const page = await open({ [STATUS]: status() }, { stored: { 'pooltime-sort': '{"key":"name","reversed":false}' } });
    assert.equal(page.labelled('Sort accounts').value, 'name');
    const old = await open({ [STATUS]: status() }, { stored: { 'pooltime-sort': '{"key":"left7","reversed":false}' } });
    assert.equal(old.labelled('Sort accounts').value, 'used7');
  },

  async '"Errors only" shows only them, also while its box has the focus'() {
    const all = [request('good'), request('bad')];
    const page = await open({ [STATUS]: status(), 'GET /api/v1/requests': () => ({ requests: all }) }, { hash: '#requests' });
    assert.match(page.text(), /m-good/);
    all.shift();
    const box = page.view().all('input').find((i) => i.type === 'checkbox');
    await page.tick(box, true);
    assert.doesNotMatch(page.text(), /m-good/);
    assert.equal(page.doc.activeElement.type, 'checkbox', 'the focus stays');
  },

  async 'a switch that could not be saved says so and shows what is so'() {
    const page = await open({ [STATUS]: status(), 'POST /api/v1/mappings': { status: 500, message: 'no space left' } }, { hash: '#mappings' });
    await page.tick(page.view().all('input').find((i) => i.type === 'checkbox'), false);
    assert.match(page.text(), /no space left/);
    assert.equal(page.view().all('input').find((i) => i.type === 'checkbox').checked, true);
  },

  async 'a switch stays as it was put while it is being saved'() {
    const [answer, go] = later();
    const pool = { [STATUS]: status(), 'POST /api/v1/mappings': () => answer };
    const page = await open(pool, { hash: '#mappings' });
    const box = () => page.view().all('input').find((i) => i.type === 'checkbox');
    await page.tick(box(), false);
    await page.wait(4000);
    assert.equal(box().checked, false);
    pool[STATUS] = status({ mapping: { enabled: false, mappings: [] } });
    go({});
    await page.settle();
    assert.equal(box().checked, false);
  },

  async 'a pool that does not answer at first is said to be unreachable'() {
    const pool = { [STATUS]: { status: 500, message: 'nobody there' } };
    const page = await open(pool);
    assert.match(page.text(), /Cannot reach pooltime: nobody there/);
    pool[STATUS] = status();
    await page.wait(4000);
    assert.match(page.text(), /alpha/);
  },

  async 'a session that ended is said to be over by the next read'() {
    const pool = { [STATUS]: status(), 'GET /api/v1/requests': { requests: [] } };
    const page = await open(pool, { hash: '#requests' });
    assert.match(page.byId('conn').textContent, /managing/);
    pool['GET /api/v1/requests'] = { status: 401 };
    await page.wait(4000);
    assert.match(page.byId('conn').textContent, /read-only/);
    assert.equal(page.doc.body.dataset.mode, 'read-only', 'the field to unlock it shows');
  },

  async 'the accounts show before what loads slowly beside them'() {
    const [burn, go] = later();
    const page = await open({ [STATUS]: status(), 'GET /api/v1/analytics/burn': () => burn });
    assert.match(page.text(), /alpha/);
    go({ weeks: [], forecast: {} });
  },

  async 'the next poll leaves the focus, a selection and a scrolled table alone'() {
    const all = [request('one'), request('two')];
    const page = await open({ [STATUS]: status(), 'GET /api/v1/requests': () => ({ requests: all }) }, { hash: '#requests' });
    const row = (n) => page.view().all('tr.clickable')[n];
    row(1).focus();
    all.unshift(request('new'));
    await page.wait(4000);
    assert.match(row(0).textContent, /m-new/);
    assert.ok(page.doc.activeElement === row(2), 'on the same request, though it moved down');

    page.select(row(1));
    all.unshift(request('newest'));
    await page.wait(4000);
    assert.doesNotMatch(page.text(), /m-newest/);
    page.select(null);
    await page.wait(4000);
    assert.match(page.text(), /m-newest/);

    const overview = await open({ [STATUS]: status() });
    overview.view().all('.table-wrap')[0].scrollLeft = 120;
    await overview.wait(4000);
    assert.equal(overview.view().all('.table-wrap')[0].scrollLeft, 120);
  },

  async 'the numbers stay fresh while the cursor is in the search box'() {
    const pool = { [STATUS]: status() };
    const page = await open(pool);
    const box = () => page.labelled('Search accounts');
    box().focus();
    box().value = 'a';
    box().setSelectionRange(1, 1);
    box().fire('input');
    assert.ok(page.doc.activeElement === box());
    pool[STATUS] = status({ accounts: [account('gamma')] });
    await page.wait(4000);
    assert.match(page.text(), /gamma/);
    assert.ok(page.doc.activeElement === box());
    assert.deepEqual([box().value, box().selectionStart], ['a', 1]);
  },

  async 'a typed weight is not repainted away'() {
    const page = await open({ [STATUS]: status() }, { hash: '#routing' });
    const field = page.labelled('weight of alpha');
    field.focus();
    field.value = '3';
    field.fire('input');
    await page.wait(4000);
    assert.ok(page.labelled('weight of alpha') === field);
    field.blur();
    await page.wait(4000);
    assert.equal(page.labelled('weight of alpha').value, '3');
  },

  async 'an older answer never replaces a newer one'() {
    const pool = { [STATUS]: status(), 'POST /api/v1/mappings': {} };
    const page = await open(pool, { hash: '#mappings' });
    const [slow, go] = later();
    pool[STATUS] = () => slow;
    await page.wait(4000);
    pool[STATUS] = status({ mapping: { enabled: false, mappings: [] } });
    const box = () => page.view().all('input').find((i) => i.type === 'checkbox');
    await page.tick(box(), false);
    assert.equal(box().checked, false);
    go(status());
    await page.settle();
    assert.equal(box().checked, false);
  },

  async 'a second press on "Bind" or "Submit code" is not sent'() {
    for (const [what, path, id] of [['click', 'bind', 'relogin-bind'], ['submit', 'code', 'relogin-code']]) {
      const [answer, go] = later();
      const post = `POST /api/v1/signin/s1/${path}`;
      const pool = { [STATUS]: status({ accounts: [account('alpha', { status: 'needs_login' })] }), [LOGIN('alpha')]: { signin_id: 's1', authorize_url: 'x' }, [post]: () => answer, 'GET /api/v1/signin/s1': { status: 'saved' } };
      const page = await open(pool);
      await page.press(page.button('Re-login'));
      page.byId('relogin-code-input').value = 'c#s';
      page.byId(id).fire(what);
      page.byId(id).fire(what);
      go({ identity: { email: 'user@example.com' } });
      await page.settle();
      assert.equal(page.calls.filter((c) => c === post).length, 1);
      assert.match(page.byId('relogin-status').textContent, /Bound to user@example.com|Code accepted/);
    }
  },

  async 'the link of a sign-in that was closed never shows for another account'() {
    const [answer, go] = later();
    const dead = ['alpha', 'beta'].map((id) => account(id, { status: 'needs_login' }));
    const page = await open({ [STATUS]: status({ accounts: dead }), [LOGIN('alpha')]: () => answer, [LOGIN('beta')]: { signin_id: 's2', authorize_url: 'of-beta' } });
    const of = (id) => page.view().all('tr').find((r) => r.textContent.startsWith(id) && r.all('button').length).all('button')[0];
    await page.press(of('alpha'));
    page.byId('relogin').close();
    await page.press(of('beta'));
    go({ signin_id: 's1', authorize_url: 'of-alpha' });
    await page.settle();
    assert.equal(page.byId('relogin-link').href, 'of-beta');
    assert.deepEqual(page.tabs.map((t) => t.closed), [true, false], 'its tab goes too');
  },

  async 'a time on another day has its date, also when it is only hours ago'() {
    const at = (d, h) => new Date(2027, 0, d, h, 5);
    const times = [at(1, 0), at(0, 22), new Date(2025, 10, 22, 8, 5)];
    const pool = { [STATUS]: status({ now: at(1, 1).toISOString() }), 'GET /api/v1/requests': { requests: times.map((t, i) => request('r' + i, { time: t.toISOString() })) } };
    const page = await open(pool, { hash: '#requests' });
    const [today, yesterday, old] = page.view().all('tr.clickable').map((r) => r.all('td')[0].textContent);
    assert.match(today, /^\D*00.05\D*$/);
    assert.match(yesterday, /31.*22.05/);
    assert.doesNotMatch(yesterday, /2026/);
    assert.match(old, /2025/);
  },

  async 'an account\'s card counts cached tokens once'() {
    // Codex's input holds its cached tokens, Anthropic's does not: both cards say what was new.
    const window = { requests: 3, input_tokens: 100, output_tokens: 7, cache_read: 80, cache_write: 0 };
    const of = async (provider, w = window) => (await open({ [STATUS]: status({ accounts: [account('alpha', { provider, counters: { window: w } })] }) }, { hash: '#accounts' })).text();
    assert.match(await of('openai'), /Tokens20 in · 7 out · 80 cache read/);
    assert.match(await of('anthropic'), /Tokens100 in · 7 out · 80 cache read/);
    assert.match(await of('openai', { ...window, input_tokens: 80 }), /Tokens0 in · 7 out · 80 cache read/);
  },

  async 'a key is averaged over the time the journal still holds'() {
    const ago = (days) => new Date(Date.now() - days * 864e5).toISOString();
    const use = { requests: 9, errors: 0, tokens: 900, sessions: 1, est_subs: 0.1 };
    const key = { name: 'ci', client: 'key:ci', created_at: ago(90), last_used: ago(0), last_24h: use, last_7d: use, last_30d: { ...use, est_subs: 0.6 } };
    const text = async (recorded_since) => (await open({ [STATUS]: status(), 'GET /api/v1/keys': { keys: [key], pool: { accounts: 1, last_7d: { est_subs: 0.5 } }, recorded_since } }, { hash: '#keys' })).text();
    assert.match(await text(ago(60)), /14% a week on average/);
    assert.match(await text(ago(21)), /20% a week on average/);
    assert.doesNotMatch(await text(ago(10)), /a week on average/, 'too short for an average');
    const older = /No request from before [^.]+ is recorded, so keys count from then/;
    assert.match(await text(ago(60)), /last 7 days · 1 session/);
    assert.doesNotMatch(await text(ago(60)), older);
    assert.match(await text(ago(3)), /since [^·]+, nothing older is recorded · 1 session/);
    assert.match(await text(ago(3)), older, 'beside what the whole pool used in 7 days');
    // A new pool's first request comes a little after its first key.
    Object.assign(key, { created_at: ago(3.01) });
    assert.match(await text(ago(3)), /its first 3 days · 1 session/);
    assert.doesNotMatch(await text(ago(3)), older);
  },

  async 'an account that cannot be used shows no usage in any view'() {
    const blocked = account('alpha', { status: 'billing', windows: [{ key: '7d', utilization: 0.3, reset: null }], seven_day_used: 0.3 });
    for (const hash of ['', '#accounts']) {
      const page = await open({ [STATUS]: status({ accounts: [blocked] }) }, { hash });
      assert.doesNotMatch(page.text(), /30% used/, hash);
    }
  },

  async 'an account whose usage is not shown is not sorted by it'() {
    const week = (days) => ({ key: '7d', utilization: 0.5, reset: new Date(Date.now() + days * 864e5).toISOString() });
    const page = await open({ [STATUS]: status({ accounts: [account('blocked', { status: 'billing', windows: [week(1)] }), account('usable', { windows: [week(3)] })] }) });
    const names = page.view().all('table').find((t) => t.classList.contains('accounts')).all('strong').map((s) => s.textContent);
    assert.deepEqual(names, ['usable', 'blocked']);
  },

  async 'what was not saved is not called saved'() {
    const pool = { [STATUS]: status({ profiles: [{ id: 'work', settings_dir: '/x' }] }), 'POST /api/v1/profiles/disconnect': { ok: true, profiles: [{ id: 'work', outcome: 'gave_up' }] } };
    const page = await open(pool, { hash: '#settings' });
    const field = page.labelled('profile to connect');
    field.value = '/long/path';
    field.fire('input');
    pool['POST /api/v1/profiles/connect'] = pool['POST /api/v1/profiles/disconnect'];
    await page.press(page.button('Connect'));
    assert.match(page.text(), /Not all was written for work/);
    assert.equal(page.labelled('profile to connect').value, '/long/path', 'there to try again');
    pool['POST /api/v1/profiles/connect'] = pool['POST /api/v1/profiles/disconnect'] = { ok: true, profiles: [{ id: 'work', outcome: 'written' }] };
    const [slow, go] = later();
    pool[STATUS] = () => slow;
    page.button('Connect').fire('click');
    await page.settle();
    await page.wait(6000);
    go(status({ profiles: [{ id: 'work', settings_dir: '/x' }] }));
    await page.settle();
    assert.equal(page.labelled('profile to connect').value, '', 'saved, so emptied');
    await page.press(page.button('Disconnect'));
    assert.match(page.text(), /Saved/);

    const blocked = { [STATUS]: status({ accounts: [account('alpha', { status: 'billing' })] }), 'POST /api/v1/accounts/alpha/recheck': { ok: true, status: 'billing', poll: 'ok', refresh: null } };
    const cards = await open(blocked, { hash: '#accounts' });
    await cards.press(cards.button('Recheck billing'));
    assert.match(cards.text(), /still a billing problem/);
    await cards.wait(12000);
    await cards.press(cards.button('Recheck billing'));
    await cards.wait(12000);
    assert.match(cards.text(), /still a billing problem/, 'the second one has its own time');
    await cards.wait(8000);
    assert.doesNotMatch(cards.text(), /still a billing problem/);
    for (const [poll, said] of [['ok', /Checked/], ['not_supported', /lifted; not checked/], ['transport:timeout', /lifted, but.*transport:timeout/]]) {
      blocked['POST /api/v1/accounts/alpha/recheck'] = { ok: true, status: 'ready', poll, refresh: null };
      await cards.press(cards.button('Recheck billing'));
      assert.match(cards.text(), said);
    }
  },

  async 'a load that failed does not say "Loading…" too'() {
    const failed = { status: 500, message: 'no journal' };
    for (const hash of ['#requests', '#events']) {
      const page = await open({ [STATUS]: status(), 'GET /api/v1/requests': failed, 'GET /api/v1/timeline': failed }, { hash });
      assert.match(page.text(), /no journal/);
      assert.doesNotMatch(page.text(), /Loading/);
    }
  },

  // What holds the columns open is in style.css (`.fit`, `table.list`); here, that the words ask for it.
  async 'words in a table ask for a readable width'() {
    const pool = { [STATUS]: status({ accounts: [account('alpha', { status: 'needs_login', reason: 'refresh_token_dead' })], profiles: [{ id: 'work', settings_dir: '/long/dir' }] }),
      'GET /api/v1/requests': { requests: [request('a', { model: 'claude-opus-5-5' })] }, 'GET /api/v1/timeline': { events: [{ time: new Date().toISOString(), account: 'alpha', to_state: 'billing', reason: 'billing' }] } };
    for (const [hash, words, list] of [['', 'refresh token rejected by the provider', true], ['#requests', 'claude-opus-5-5', false], ['#events', 'provider reports a billing / entitlement problem', false], ['#settings', '/long/dir', true]]) {
      const page = await open(pool, { hash });
      const cell = page.view().all('.fit').find((e) => e.textContent === words);
      assert.equal(cell?.getAttribute('data-text'), words, hash);
      assert.equal(!!cell.closest('table.list'), list, hash);
    }
  },

  async 'one is one, and billions are billions'() {
    const page = await open({ [STATUS]: status({ accounts: [account('alpha')], pool: { accounts: 1, available: 1 } }) });
    assert.match(page.text(), /of 1 subscription used this week/);
    assert.match(page.text(), /1 of 1 account ready/);
    const totals = { requests: 1, tokens: 6565300000, input_tokens: 999000000, output_tokens: 1, cache_read: 1, cache_write: 1 };
    const projects = await open({ [STATUS]: status(), 'GET /api/v1/analytics/projects': { range: '24h', totals, projects: [], sessions: [] } }, { hash: '#projects' });
    assert.match(projects.text(), /6\.6B tokens \(999M in/);
    for (const [n, said] of [[999, '999'], [9999, '10k'], [999600, '1.0M'], [999600000, '1.0B']]) {
      const page = await open({ [STATUS]: status(), 'GET /api/v1/analytics/projects': { range: '24h', totals: { ...totals, tokens: n }, projects: [], sessions: [] } }, { hash: '#projects' });
      assert.ok(page.text().includes(' ' + said + ' tokens'), said);
    }
  },

  async 'the tab of the view opened is scrolled to'() {
    const page = await open({ [STATUS]: status() }, { hash: '#settings' });
    assert.equal(page.doc.shown.dataset.view, 'settings');
  },
};

let failed = 0;
for (const [name, run] of Object.entries(tests)) {
  try { await run(); } catch (e) { failed++; console.error(`FAILED: ${name}\n${e.stack}\n`); }
}
console.log(`${Object.keys(tests).length - failed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
