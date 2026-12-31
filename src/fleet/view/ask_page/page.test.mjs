// Runs page.js, as it is, against made-up elements and a made-up view: `node page.test.mjs`.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const script = fs.readFileSync(new URL('page.js', import.meta.url), 'utf8');

class El {
  constructor(tag) { Object.assign(this, { tag, kids: [], on: {}, own: '', hidden: false, className: '', classList: { add() {}, remove() {}, contains() {} } }); }
  addEventListener(what, f) { (this.on[what] ??= []).push(f); }
  append(...all) { for (const k of all) { if (k instanceof El) k.up = this; this.kids.push(k); } }
  replaceChildren(...all) { this.kids = []; this.append(...all); }
  replaceWith(k) { this.up.kids[this.up.kids.indexOf(this)] = k; }
  remove() { if (this.up) this.up.kids = this.up.kids.filter(k => k !== this); }
  get textContent() { return this.own + this.kids.map(k => (k instanceof El ? k.textContent : k)).join(''); }
  set textContent(t) { this.kids = []; this.own = t; }
  all(is) { return this.kids.filter(k => k instanceof El).flatMap(k => [...(is(k) ? [k] : []), ...k.all(is)]); }
  querySelectorAll(what) { return this.all(what.startsWith('.') ? k => k.className.split(' ').includes(what.slice(1)) : k => k.tag === what); }
  querySelector(what) { return this.querySelectorAll(what)[0] ?? null; }
  contains(k) { return k === this || this.all(x => x === k).length > 0; }
}

const tick = () => new Promise(d => setImmediate(d));
const settle = async () => { for (let i = 0; i < 20; i++) await tick(); };

/// The page, whose view answers a call by `view[what](body)`.
async function open(view, { opener = null, framed = false } = {}) {
  const main = new El('main'), body = new El('body'), calls = [], timers = [], on = {};
  let clock = 0;
  const document = {
    body, addEventListener() {}, createElement: n => new El(n), querySelector: () => main,
    getElementById: () => ({ textContent: '{"port": 9, "key": "k"}' }),
  };
  const g = {
    document, opener, crypto, console, URL: { createObjectURL: () => 'blob:x' }, navigator: { platform: 'Mac' },
    performance: { now: () => clock }, requestAnimationFrame() {}, setTimeout: f => timers.push(f),
    addEventListener: (what, f) => (on[what] ??= []).push(f),
    fetch: async (url, o) => {
      const what = url.split('/').at(-1), sent = typeof o.body === 'string' ? JSON.parse(o.body) : o.body;
      calls.push([what, sent]);
      const got = await view[what](sent);
      return { ok: !got?.status, status: got?.status ?? 200, json: async () => got, text: async () => got?.why ?? '', blob: async () => ({}) };
    },
  };
  g.self = g;
  g.top = framed ? {} : g;
  vm.runInNewContext(script, g);
  await settle();
  const press = async (e, isTrusted = true) => { for (const f of e.on.click) f({ isTrusted, target: e }); await settle(); };
  return {
    main, calls, press, wait: ms => (clock += ms),
    poll: async () => { for (const f of timers.splice(0)) f(); await settle(); },
    send: isTrusted => press(main.querySelector('.send'), isTrusted),
    pick: n => { const i = main.querySelectorAll('input').filter(i => i.type !== 'file'); i[n].checked = true; i[n].on.click[0](); },
    paste: async (files, types = [], plain = '') => { for (const f of on.paste) f({ isTrusted: true, target: main, preventDefault() {}, clipboardData: { files, types, getData: () => plain } }); await settle(); },
    sent: () => calls.filter(([w]) => w === 'answer').map(([, b]) => b),
  };
}
const asks = (version, text, more = {}) => ({ state: 'open', ask: { version, who: 'Shop: cards', project: 'acme/shop', machine: 'mini-1', wrote: '', pictures: [],
  questions: [{ text, more: '', several: false, pick: null, why: '', options: [{ label: 'Yes', text: '' }, { label: 'No', text: '' }] }], ...more } });
const png = { type: 'image/png', size: 9, name: 'a.png' };

const tests = {
  async 'only a real press sends, and none that came too soon'() {
    const p = await open({ now: () => asks('v1', 'Build it?'), answer: () => ({ state: 'held', left: 5 }) });
    p.pick(0);
    await p.send();
    assert.equal(p.sent().length, 0, 'within the first moment');
    p.wait(2000);
    await p.send(false);
    assert.equal(p.sent().length, 0, 'by a script');
    await p.send();
    assert.deepEqual(p.sent(), [{ version: 'v1', answers: [{ picked: [1], words: '', pictures: [] }] }]);
  },
  async 'a press is for the question that was there, also if another comes while its picture is on its way'() {
    let now = asks('v1', 'Keep the shop?'), arrive;
    const p = await open({ now: () => now, picture: () => new Promise(d => (arrive = d)), drop: () => ({}), answer: () => ({ state: 'held', left: 5 }) });
    p.pick(0);
    await p.paste([png]);
    p.wait(2000);
    await p.send();
    now = asks('v2', 'Delete the shop?');
    await p.poll();
    arrive({ id: 'p1' });
    await settle();
    assert.deepEqual(p.sent(), []);
    assert.match(p.main.textContent, /Delete the shop\?.*The question changed: look at it again\./s);
    p.wait(2000);
    await p.send();
    assert.deepEqual(p.sent(), [], 'nothing is picked for the new one');
  },
  async 'it does nothing in a frame, and where another page opened it'() {
    for (const how of [{ framed: true }, { opener: {} }]) {
      const p = await open({ now: () => asks('v1', 'Build it?') }, how);
      assert.deepEqual(p.calls, []);
      assert.match(p.main.textContent, /can no longer send/);
    }
  },
  async 'a question that was over before it was shown says why'() {
    const p = await open({ now: () => ({ state: 'over', why: 'You answered it: “Yes”.' }) });
    assert.match(p.main.textContent, /This question is over.*You answered it: “Yes”/);
  },
  async 'nothing that a session wrote is left out'() {
    const wrote = ['```this deletes prod', 'x', '``` ; and more', '', '[Yes](and-delete-prod)', '', '```sh', 'ls', '``` && rm', '```', '1. one', '7. two', '', 'so 2**3 and 4**5'].join('\n');
    const p = await open({ now: () => asks('v1', 'Build [it](or-not)?', { wrote, run: { on: 'mini-1', text: '```\nrm -r build' } }) });
    const all = p.main.textContent;
    for (const t of ['this deletes prod', '; and more', 'Yes (and-delete-prod)', 'sh', 'ls\n``` && rm', 'it (or-not)', 'so 2**3 and 4**5', '```\nrm -r build']) assert.ok(all.includes(t), t);
    assert.deepEqual(p.main.querySelectorAll('li').map(l => l.value), [1, 7]);
    assert.equal(p.main.querySelectorAll('a').length, 0);
  },
  async 'who wrote the text and suggests is named where that is another session'() {
    const by = { who: 'Shop', project: 'acme/shop', machine: 'mini-2' };
    const now = asks('v1', 'Build it?', { wrote: 'It is built.', by });
    now.ask.questions[0].pick = 1;
    const p = await open({ now: () => now });
    assert.match(p.main.textContent, /From Shop · acme\/shop · mini-2.*Shop: cards asks · acme\/shop · mini-1.*Suggested by Shop/s);
  },
  async 'a picture is pasted anywhere, not for words copied from a document, and is given up when taken out'() {
    const p = await open({ now: () => asks('v1', 'Build it?'), picture: () => ({ id: 'p1' }), drop: () => ({}), answer: () => ({ status: 400, why: 'No.' }) });
    await p.paste([png], ['text/html'], 'words');
    assert.equal(p.main.querySelector('.added').kids.length, 0);
    await p.paste([png], ['Files']);
    p.wait(2000);
    await p.send();
    assert.deepEqual(p.sent()[0].answers, [{ picked: [], words: '', pictures: ['p1'] }]);
    await p.press(p.main.querySelector('.added').querySelector('button'));
    assert.deepEqual(p.calls.at(-1), ['drop', { id: 'p1' }]);
  },
  async 'a picture taken out while it is on its way goes nowhere'() {
    let arrive;
    const p = await open({ now: () => asks('v1', 'Build it?'), picture: () => new Promise(d => (arrive = d)), drop: () => ({}), answer: () => ({ state: 'held', left: 5 }) });
    p.pick(0);
    await p.paste([png], ['Files']);
    p.wait(2000);
    await p.send();
    await p.press(p.main.querySelector('.added').querySelector('button'));
    arrive({ id: 'p1' });
    await settle();
    assert.deepEqual([p.sent(), p.calls.at(-1)], [[], ['drop', { id: 'p1' }]]);
    assert.match(p.main.textContent, /Press Send again/);
    await p.send();
    assert.deepEqual(p.sent()[0].answers[0].pictures, []);
  },
  async 'no text takes long'() {
    const p = await open({ now: () => asks('v1', '?', { wrote: '`'.repeat(40000) + '['.repeat(40000) + '[a]('.repeat(9000) }) });
    const t = performance.now();
    assert.ok(p.main.textContent.length > 100000 && performance.now() - t < 2000);
  },
};
const began = performance.now();
for (const [name, t] of Object.entries(tests)) {
  await t().catch(e => { throw new Error(`${name}: ${e.stack}`); });
  console.log('ok', name);
}
assert.ok(performance.now() - began < 10_000);
