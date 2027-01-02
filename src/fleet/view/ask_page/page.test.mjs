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
  const main = new El('main'), body = new El('body'), calls = [], at = [], timers = [], on = {}, keys = [];
  let clock = 0;
  const document = {
    body, addEventListener: (what, f) => what === 'keydown' && keys.push(f), createElement: n => new El(n), querySelector: () => main,
    getElementById: () => ({ textContent: '{"port": 9, "key": "k"}' }),
  };
  const g = {
    document, opener, crypto, console, URL: { createObjectURL: () => 'blob:x' }, navigator: { platform: 'Mac' },
    performance: { now: () => clock }, requestAnimationFrame() {}, setTimeout: f => timers.push(f),
    addEventListener: (what, f) => (on[what] ??= []).push(f),
    fetch: async (url, o) => {
      const what = url.split('/').at(-1), sent = typeof o.body === 'string' ? JSON.parse(o.body) : o.body;
      at.push([what, +o.headers['x-pooltime-step']]);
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
    main, calls, at, press, wait: ms => (clock += ms),
    enter: async (repeat = false) => { for (const f of keys) f({ key: 'Enter', metaKey: true, repeat, isTrusted: true }); await settle(); },
    moves: () => calls.filter(([w]) => w === 'next' || w === 'go').map(([w, b]) => [w, b]),
    poll: async () => { for (const f of timers.splice(0)) f(); await settle(); },
    send: isTrusted => press(main.querySelector('.send'), isTrusted),
    pick: n => { const i = main.querySelectorAll('input').filter(i => i.type !== 'file'); i[n].checked = true; i[n].on.click[0](); },
    write: text => { const t = main.querySelector('textarea'); t.value = text; t.on.input[0](); },
    button: text => main.querySelectorAll('button').find(b => b.textContent === text),
    leaves: () => { let warns = false; for (const f of on.beforeunload) f({ preventDefault: () => (warns = true) }); return warns; },
    paste: async (files, types = [], plain = '') => { for (const f of on.paste) f({ isTrusted: true, target: main, preventDefault() {}, clipboardData: { files, types, getData: () => plain } }); await settle(); },
    sent: () => calls.filter(([w]) => w === 'answer').map(([, b]) => b),
  };
}
const asks = (version, text, more = {}) => ({ state: 'open', ask: { version, who: 'Shop: cards', project: 'acme/shop', machine: 'mini-1', wrote: '', pictures: [],
  questions: [{ text, more: '', several: false, pick: null, why: '', options: [{ label: 'Yes', text: '' }, { label: 'No', text: '' }] }], ...more } });
const has = (picked, text) => ({ answer: { picked, text } });
const png = { type: 'image/png', size: 9, name: 'a.png' };

const tests = {
  async 'only a real press sends, and none that came too soon'() {
    const p = await open({ now: () => asks('v1', 'Build it?'), answer: () => ({ state: 'sent', last: true }) });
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
    const p = await open({ now: () => now, picture: () => new Promise(d => (arrive = d)), drop: () => ({}), answer: () => ({ state: 'sent', last: true }) });
    p.pick(0);
    await p.paste([png]);
    p.wait(2000);
    await p.send();
    assert.match(p.main.textContent, /Sending …/);
    await p.poll();
    assert.match(p.main.textContent, /Sending …/, 'the view has not heard of the press yet');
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
  async 'it says sent as soon as the view does, and asks no more'() {
    let done, now = asks('v1', 'Build it?');
    const p = await open({ now: () => now, answer: () => new Promise(d => (done = d)) });
    p.pick(1);
    p.wait(2000);
    await p.send();
    assert.match(p.main.textContent, /Sending ….*No/s);
    done((now = { state: 'sent', last: true }));
    await settle();
    assert.match(p.main.textContent, /✓ Shop: cards has your answer.*No/s);
    assert.ok(!/Sending|Not sent|Change it/.test(p.main.textContent), p.main.textContent);
    await p.poll();
    const calls = p.calls.length;
    await p.poll();
    assert.equal(p.calls.length, calls);
  },
  async 'an answer that is refused, or whose picture is, can be sent again as it was'() {
    const no = { status: 400, why: 'Not sent: try again.' };
    for (const fails of ['answer', 'picture']) {
      const view = { now: () => asks('v1', 'Build it?'), drop: () => ({}), picture: () => ({ id: 'p1' }), answer: () => ({ state: 'sent', last: true }) };
      const works = view[fails];
      view[fails] = () => no;
      const p = await open(view);
      p.pick(1);
      await p.paste([png]);
      p.wait(2000);
      await p.send();
      assert.match(p.main.textContent, /Not sent: try again\./);
      view[fails] = works;
      p.wait(2000);
      await p.send();
      assert.deepEqual(p.sent().at(-1).answers, [{ picked: [2], words: '', pictures: ['p1'] }]);
      assert.match(p.main.textContent, /has your answer/);
    }
  },
  async 'an answer that nobody read can be changed, and says which one that is'() {
    let now = asks('v1', 'Build it?');
    const p = await open({ now: () => now, answer: () => ({ state: 'sent' }) });
    p.pick(0);
    p.wait(2000);
    await p.send();
    now = asks('v2', 'Build it?', has(1, 'Yes'));
    await p.poll();
    const { button } = p;
    assert.match(p.main.textContent, /has your answer.*Change it.*Yes/s);
    await p.press(button('Change it'));
    assert.match(p.main.textContent, /You answered “Yes”\. Send replaces that\./);
    assert.ok(p.main.querySelector('.send').disabled, 'nothing is another yet');
    await p.press(button('Keep my old answer'));
    assert.equal(p.main.querySelector('.send'), null);
    await p.press(button('Change it'));
    p.pick(1);
    await p.send();
    assert.equal(p.sent().length, 1, 'a second press that came too soon');
    // Meanwhile it is changed elsewhere: the press would replace another answer than the one that was shown.
    now = asks('v3', 'Build it?', has(null, 'Later\n[Image #1: .pooltime-uploads/answer-1.png]'));
    await p.poll();
    assert.match(p.main.textContent, /You answered “Later” with a picture\. Send replaces that: add the picture again to keep it\..*You gave another answer meanwhile: look at it again/s);
    now = { state: 'answered', read: true, last: true };
    await p.poll();
    assert.match(p.main.textContent, /has read your answer.*Later.*with a picture.*Too late to change: the assistant has read it\. Your change was not sent:.*No/s);
    assert.ok(!button('Change it') && !button('Send'));
  },
  async 'an edit that is given up, or comes too late, is never shown as the answer'() {
    let now = asks('v1', 'Build it?');
    const p = await open({ now: () => now, drop: () => ({}), picture: () => ({ id: 'p1' }), answer: () => ({ state: 'sent' }) });
    p.pick(0);
    await p.paste([png]);
    p.wait(2000);
    await p.send();
    now = asks('v2', 'Build it?', has(null, 'Yes\n[Image #1: .pooltime-uploads/answer-1.png]'));
    await p.poll();
    const card = () => p.main.querySelector('.card');
    const is = () => [card().textContent, card().querySelectorAll('img').length];
    const was = is();
    assert.match(was[0], /has your answer.*Yes/s);
    assert.equal(was[1], 1);
    await p.press(p.button('Change it'));
    assert.match(p.main.textContent, /You answered “Yes” with a picture\. Send replaces that\./);
    p.pick(1);
    p.write('but green');
    await p.press(p.main.querySelector('.added').querySelector('button'));
    await p.press(p.button('Keep my old answer'));
    assert.deepEqual(is(), was);
    // It is read while it is changed.
    await p.press(p.button('Change it'));
    p.write('but green');
    now = { state: 'answered', read: true, last: true };
    await p.poll();
    assert.match(card().textContent, /has read your answer.*Yes.*Too late to change.*Yes\nbut green/s);
    assert.ok(p.button('Copy text'));
  },
  async 'what was sent from here is never called unsent, and another answer in its place is shown'() {
    for (const same of [false, true]) {
      let now = asks('v1', 'Build it?');
      const p = await open({ now: () => now, answer: () => ({ state: 'sent' }) });
      p.pick(0);
      p.wait(2000);
      await p.send();
      now = asks('v2', 'Build it?', has(1, 'Yes'));
      await p.poll();
      if (same) {
        // The same once more: its version stays.
        await p.press(p.button('Change it'));
        p.write('x');
        p.write('');
        assert.ok(p.main.querySelector('.send').disabled);
        now = { state: 'open' };
        await p.press(p.button('Keep my old answer'));
        await p.poll();
      }
      now = asks('v3', 'Build it?', has(2, 'No'));
      await p.poll();
      assert.match(p.main.textContent, /has your answer.*No/s);
      assert.ok(!/Yes|Not sent/.test(p.main.textContent), p.main.textContent);
      await p.press(p.button('Change it'));
      assert.match(p.main.textContent, /You answered “No”/);
      assert.deepEqual(p.main.querySelectorAll('input').map(i => !!i.checked), [false, true, false]);
      assert.ok(!p.leaves());
    }
    // Another one came before the page heard of its own.
    let now = asks('v1', 'Build it?');
    const p = await open({ now: () => now, answer: () => ({ state: 'sent' }) });
    p.pick(0);
    p.wait(2000);
    await p.send();
    now = asks('v2', 'Build it?', has(2, 'No'));
    await p.poll();
    assert.match(p.main.textContent, /has your answer.*No/s);
    assert.ok(!/Yes|Not sent/.test(p.main.textContent));
    now = asks('v1', 'Build it?');
    const q = await open({ now: () => now, answer: () => ({ state: 'sent' }) });
    q.pick(0);
    q.write('in green');
    q.wait(2000);
    await q.send();
    now = asks('v2', 'Build it?', has(null, 'Yes — in green, but only next week'));
    await q.poll();
    assert.match(q.main.textContent, /but only next week/);
  },
  async 'a change that had to wait is said to have arrived'() {
    let now = asks('v2', 'Build it?', has(1, 'Yes')), waits = { state: 'waiting', why: 'Away.', back: true };
    const p = await open({ now: () => now, answer: () => (now = waits) });
    await p.press(p.button('Change it'));
    p.pick(1);
    p.wait(2000);
    await p.send();
    assert.match(p.main.textContent, /Not there yet, trying again.*Take back.*Away\..*No/s);
    now = { state: 'waiting', why: 'No reply.', back: false };
    await p.poll();
    assert.match(p.main.textContent, /Checking whether it arrived.*No reply\./s);
    assert.ok(!p.button('Take back'));
    now = { state: 'sent' };
    await p.poll();
    assert.match(p.main.textContent, /✓ Shop: cards has your answer.*No/s);
    now = asks('v3', 'Build it?', has(2, 'No'));
    await p.poll();
    assert.match(p.main.textContent, /✓ Shop: cards has your answer.*Change it.*No/s);
    assert.ok(!/Not sent|Send/.test(p.main.textContent));
  },
  async 'one that can be changed by nobody says so'() {
    const p = await open({ now: () => ({ ...asks('v1', 'Delete it?', has(1, 'Yes')), state: 'answered', read: false, last: true }) });
    assert.match(p.main.textContent, /has your answer.*Yes.*This one can’t be changed\./s);
    assert.ok(!p.button('Change it'));
  },
  async 'closing it warns while something is not sent, its pictures too'() {
    const p = await open({ now: () => asks('v1', 'Build it?'), picture: () => new Promise(() => {}) });
    assert.ok(!p.leaves());
    await p.paste([png]);
    assert.ok(p.leaves());
    p.wait(2000);
    await p.send();
    assert.match(p.main.textContent, /Sending …/);
    assert.ok(p.leaves(), 'the picture is still on its way to the view');
  },
  async 'an answer given in the terminal is shown, and what was written here stays'() {
    let now = asks('v1', 'Build it?');
    const p = await open({ now: () => now });
    p.main.querySelector('textarea').value = 'but later';
    p.main.querySelector('textarea').on.input[0]();
    now = { state: 'there', said: 'No' };
    await p.poll();
    assert.match(p.main.textContent, /You answered it in pooltime view.*No.*Not sent:.*but later/s);
    assert.equal(p.main.querySelector('.send'), null);
    // Taken back there.
    now = { state: 'open' };
    await p.poll();
    assert.equal(p.main.querySelector('textarea').value, 'but later');
  },
  async 'without the view it says what is known of the answer'() {
    const gone = () => { throw new TypeError('Failed to fetch'); };
    for (const [view, says] of [
      [{}, /can no longer send.*Not sent:/s],
      [{ answer: gone }, /may not have arrived.*but later.*Copy text/s],
      [{ answer: () => ({ status: 403 }) }, /may not have arrived/],
      [{ answer: () => ({ state: 'sending' }) }, /may not have arrived/],
      [{ answer: () => ({ state: 'sent' }) }, /has your answer/],
    ]) {
      const all = { now: () => asks('v1', 'Build it?'), ...view };
      const p = await open(all);
      p.pick(0);
      p.write('but later');
      p.wait(2000);
      if (view.answer) await p.send();
      all.now = gone;
      await p.poll();
      assert.match(p.main.textContent, says);
      if (view.answer) assert.ok(!/Not sent/.test(p.main.textContent));
    }
  },
  async 'without the view what was written can still be copied'() {
    let now = asks('v1', 'Build it?');
    const p = await open({ now: () => now });
    p.write('but later');
    now = { state: 'there', said: 'No' };
    await p.poll();
    now = { status: 403 };
    await p.poll();
    assert.match(p.main.textContent, /You answered it in pooltime view/);
    assert.ok(p.button('Copy text'));
    // What only the view can do is no longer there.
    const q = await open({ now: () => now });
    assert.match(q.main.textContent, /can no longer send/);
    now = asks('v2', 'Build it?', has(1, 'Yes'));
    const r = await open({ now: () => now });
    now = { status: 403 };
    await r.poll();
    assert.match(r.main.textContent, /has your answer.*Yes/s);
    assert.ok(!r.button('Change it'));
  },
  async 'the yes to a plan goes alone'() {
    const now = asks('v1', 'A plan');
    Object.assign(now.ask.questions[0], { alone: true });
    const p = await open({ now: () => now, answer: () => ({ state: 'sent' }) });
    assert.equal(p.main.querySelector('textarea').placeholder, 'Or write what should be different');
    p.pick(0);
    assert.ok(!p.main.querySelector('.send').disabled);
    p.write('and test it');
    assert.ok(p.main.querySelector('.send').disabled);
    assert.match(p.main.textContent, /goes alone/);
    p.write('');
    assert.ok(!p.main.querySelector('.send').disabled);
    p.wait(2000);
    await p.send();
    assert.equal(p.sent().length, 1);
  },
  async 'no text takes long'() {
    const p = await open({ now: () => asks('v1', '?', { wrote: '`'.repeat(40000) + '['.repeat(40000) + '[a]('.repeat(9000) }) });
    const t = performance.now();
    assert.ok(p.main.textContent.length > 100000 && performance.now() - t < 2000);
  },
};
// ---- a page that goes on to what else waits ----

const among = (step, more, told = {}, stack = {}) => ({ ...told, step, turn: told.turn ?? step, stack: { more, lines: [], end: false, skipped: [], only: [], ...stack } });
const line = (more = {}) => ({ step: 0, who: 'Shop: cards', said: 'Yes', state: 'sent', back: false, change: false, ...more });
const first = () => among(0, 1, asks('v1', 'Build it?'));
const second = (stack = {}) => among(1, 0, asks('v2', 'Which colour?'), { lines: [line()], ...stack });

Object.assign(tests, {
  async 'after an answer the next question is there, and takes nothing at once'() {
    let now = first();
    const p = await open({ now: () => now, answer: () => (now = among(0, 1, { state: 'sent' })), next: () => (now = second()) });
    assert.match(p.main.textContent, /1 more waits after this one/);
    assert.ok(p.button('Skip for now'));
    p.pick(0);
    p.wait(2000);
    await p.send();
    assert.deepEqual(p.moves(), [['next', {}]]);
    assert.match(p.main.textContent, /✓ Shop: cards has your answer · “Yes”.*Which colour\?/s);
    assert.ok(!/more waits/.test(p.main.textContent));
    // A double click, a held Enter, a second Enter.
    assert.ok(p.main.querySelector('.send').disabled, 'nothing is picked for it');
    await p.enter();
    p.pick(1);
    await p.send();
    await p.enter(true);
    await p.press(p.button('Skip for now'));
    assert.equal(p.sent().length, 1);
    assert.deepEqual(p.moves(), [['next', {}]]);
    p.wait(2000);
    await p.enter(true);
    assert.equal(p.sent().length, 1, 'held down');
    await p.enter();
    assert.deepEqual(p.sent()[1], { version: 'v2', answers: [{ picked: [2], words: '', pictures: [] }] });
    assert.deepEqual(p.at.filter(([w]) => w === 'answer').map(([, n]) => n), [0, 1]);
  },
  async 'one that is over on the screen says so and stays, until they go on'() {
    let now = first();
    const p = await open({ now: () => now, next: () => (now = second()) });
    p.write('but later');
    now = among(0, 1, { state: 'over', why: 'It was answered in its session.' });
    await p.poll();
    await p.poll();
    assert.match(p.main.textContent, /This question is over.*answered in its session.*but later/s);
    assert.deepEqual(p.moves(), []);
    p.wait(2000);
    await p.press(p.button('Next question'));
    assert.match(p.main.textContent, /Which colour\?/);
    assert.equal(p.main.querySelector('textarea').value, '');
    assert.ok(p.leaves(), 'the words of the first one are still there');
  },
  async 'a late word from the question before changes nothing'() {
    let now = first();
    const p = await open({ now: () => now, answer: () => (now = among(0, 1, { state: 'sent' })), next: () => (now = second()) });
    p.pick(0);
    p.wait(2000);
    await p.send();
    now = among(0, 1, { state: 'sent', turn: 0 });
    await p.poll();
    assert.match(p.main.textContent, /Which colour\?/);
  },
  async 'the last one says so, and what is still waiting'() {
    const skipped = [{ step: 0, title: 'Send it Friday?' }];
    const end = among(1, 0, { state: 'sent', turn: 2 }, { end: true, lines: [line({ step: 1, said: 'Blue', change: true })], skipped, only: ['Shop wants to run a command'] });
    let now = second();
    const p = await open({ now: () => now, answer: () => (now = among(1, 0, { state: 'sent', turn: 1 }, { lines: [line()] })), next: () => (now = end), go: () => (now = among(0, 0, { ...asks('v1', 'Send it Friday?'), turn: 3 })) });
    p.pick(0);
    p.wait(2000);
    await p.send();
    assert.match(p.main.textContent, /has your answer · “Blue”.*Change it.*That was the last one.*You skipped: “Send it Friday\?”.*Only in pooltime view: “Shop wants to run a command”/s);
    assert.equal(p.main.querySelector('.send'), null);
    await p.enter();
    assert.equal(p.sent().length, 1);
    p.wait(2000);
    await p.press(p.button('Show it'));
    assert.deepEqual(p.moves().at(-1), ['go', { to: 0 }]);
    assert.match(p.main.textContent, /Send it Friday\?/);
    assert.ok(p.main.querySelector('.send'));
  },
  async 'an earlier answer can be taken back, changed, and is said to have failed'() {
    const back = { state: 'waiting', why: 'Away.', back: true };
    let now = first();
    const view = {
      now: () => now, answer: () => (now = among(0, 1, back)), next: () => (now = second({ lines: [line({ state: 'waiting', back: true })] })),
      back: () => now, go: () => (now = among(0, 1, { ...asks('v1', 'Build it?'), turn: 2 })),
    };
    const p = await open(view);
    p.pick(0);
    p.write('in green');
    p.wait(2000);
    await p.send();
    assert.match(p.main.textContent, /Not there yet, trying again.*in green|Not there yet, trying again.*“Yes”/s);
    p.wait(2000);
    await p.press(p.button('Take back'));
    assert.deepEqual(p.at.find(([w]) => w === 'back'), ['back', 0]);
    assert.match(p.main.textContent, /Build it\?/);
    assert.equal(p.main.querySelector('textarea').value, 'in green');
    // It failed instead, which the line says in amber and leads back to.
    let later = first();
    const q = await open({ now: () => later, answer: () => (later = among(0, 1, { state: 'sent' })), next: () => (later = second()), go: () => (later = among(0, 1, { state: 'open', turn: 2, note: 'Not sent: no.' })) });
    q.pick(0);
    q.wait(2000);
    await q.send();
    later = second({ lines: [line({ state: 'failed' })] });
    await q.poll();
    assert.match(q.main.textContent, /Your answer to Shop: cards was not sent · “Yes”/);
    assert.ok(q.leaves());
    q.wait(2000);
    await q.press(q.button('Go to it'));
    assert.match(q.main.textContent, /Build it\?.*Not sent: no\./s);
  },
  async 'Change it goes back and opens the answer to be changed'() {
    let now = first();
    const p = await open({
      now: () => now, answer: () => (now = among(0, 1, { state: 'sent' })), next: () => (now = second({ lines: [line({ change: true })] })),
      go: () => (now = among(0, 1, { ...asks('v3', 'Build it?', has(1, 'Yes')), turn: 2 })),
    });
    p.pick(0);
    p.wait(2000);
    await p.send();
    p.wait(2000);
    await p.press(p.button('Change it'));
    assert.match(p.main.textContent, /You answered “Yes”\. Send replaces that\./);
  },
});

tests['an answer that may have arrived is not listed as unsent'] = async () => {
  let now = asks('v1', 'Build it?');
  const p = await open({ now: () => now, answer: () => (now = { state: 'waiting', why: 'No reply.', back: false }) });
  p.pick(0);
  p.write('in green');
  p.wait(2000);
  await p.send();
  now = { ...asks('v2', 'Build it?', has(2, 'No')), maybe: true, note: 'It may have arrived.' };
  await p.poll();
  assert.match(p.main.textContent, /No/);
  assert.ok(!/Not sent|in green/.test(p.main.textContent), p.main.textContent);
  assert.ok(!p.leaves());
};

tests['back on one whose answer did not go, the words are still unsent'] = async () => {
  for (const change of [false, true]) {
    const had = change ? has(2, 'No') : {};
    let now = among(0, 1, asks('v1', 'Build it?', had));
    const p = await open({
      now: () => now, answer: () => (now = among(0, 1, { state: 'waiting', why: 'Away.', back: true, ours: true })),
      next: () => (now = second({ lines: [line({ state: 'failed' })] })),
      go: () => (now = among(0, 1, { ...asks('v3', 'Build it?', has(1, 'Never mind')), turn: 2, ours: false })),
    });
    if (change) { p.wait(2000); await p.press(p.button('Change it')); }
    p.write('MY WORDS');
    p.wait(2000);
    await p.send();
    p.wait(2000);
    await p.press(p.button('Go to it'));
    const seen = p.main.textContent + (p.main.querySelector('textarea')?.value ?? '');
    assert.match(seen, /MY WORDS/, `change: ${change}`);
    // In the field again where they were changing an answer, else beside the one that is there, to copy.
    if (change) assert.ok(p.leaves());
    else assert.match(seen, /Not sent:/);
  }
};

const began = performance.now();
for (const [name, t] of Object.entries(tests)) {
  await t().catch(e => { throw new Error(`${name}: ${e.stack}`); });
  console.log('ok', name);
}
assert.ok(performance.now() - began < 10_000);
