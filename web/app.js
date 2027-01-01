// pooltime dashboard. Vanilla JS, no build step, no inline code (CSP: default-src 'self').
// Reads GET /api/v1/status every 4 s; mutations go to the /api/v1/* management endpoints with
// the HttpOnly session cookie (same-origin fetch; the server checks Host/Origin). Never renders
// credentials: the status document carries none.
"use strict";

(function () {
  // ---- theme (applied before first paint: this script is loaded in <head>) ----------------
  const THEME_KEY = "pooltime-theme";
  function storedTheme() {
    try { return localStorage.getItem(THEME_KEY); } catch (_) { return null; }
  }
  function systemTheme() {
    return window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  }
  function applyTheme(t) { document.documentElement.dataset.theme = t; }
  applyTheme(storedTheme() || systemTheme());

  const POLL_MS = 4000;
  const TIMEOUT_MS = 10000;
  const SIGNIN_POLL_MS = 1500;
  // Login-expiry warn window: the server's (`expiry_warn_secs`, from alerts.warn_days[0]).
  function expiryWarnMs() {
    const s = ui.data && ui.data.expiry_warn_secs;
    return (typeof s === "number" ? s : 3 * 24 * 3600) * 1000;
  }

  // Exact status words (spec §4/§16): the same everywhere, most severe first.
  const WORDS = {
    needs_login: "Needs login",
    billing: "Billing",
    access_denied: "Access denied",
    erroring: "Erroring",
    rate_limited: "Rate-limited",
    expiring: "Expiring",
    ready: "Ready",
  };
  const SEVERITY = { needs_login: 0, billing: 1, access_denied: 2, erroring: 3, rate_limited: 4, expiring: 5, ready: 6 };
  const REASONS = {
    never_logged_in: "never logged in",
    refresh_token_dead: "refresh token rejected by the provider",
    refresh_token_expired: "login expired",
    refresh_token_expiring: "login expiring",
    state_unreadable: "saved state unreadable; recheck it",
    credentials_unreadable: "credentials file unreadable",
    credentials_unavailable: "credentials unavailable",
    billing: "provider reports a billing / entitlement problem",
    access_denied: "provider denied access",
    quota: "quota spent",
  };

  const ui = {
    data: null,
    skew: 0, // server clock minus local clock, so countdowns follow the server's "now"
    lastOk: 0,
    tab: null, // the view whose tab was last scrolled to
    painted: 0, // when the view was last painted
    asked: 0, applied: 0, // status requests are numbered: an older one's answer never replaces a newer one's
    error: null,
    drafts: {}, // unsaved form values, keyed per field, survive re-renders
    msgs: {}, // per-form result messages
    view: "overview",
    // Debugging views (Requests / Events): fetched only while one of them is shown, key holders only.
    journal: { requests: null, stats: null, events: null, errorsOnly: false, client: "", open: {}, details: {}, error: null },
    // Weekly burn (Overview, key holders only): refetched at most every BURN_MS.
    burn: null, burnAt: 0, burnError: null,
    // Routing preview (Routing view, key holders only): refetched on every poll while shown.
    // `model` is the picker's choice; null follows the server's default (most requested model).
    // `models` is the picker list, asked for only on the first load and then every MODELS_MS.
    // `select` is the picker element, kept across repaints; `pickingUntil` holds repaints off
    // while its dropdown may be open.
    routing: { doc: null, model: null, error: null, models: null, modelsAt: 0, select: null, optionsKey: "", pickingUntil: 0 },
    // Usage by project (Projects view, key holders only): refetched at most every USAGE_MS or
    // when the range changes. Each table keeps its own sort ({ key, desc }); "usage" is the
    // server's order (estimated quota, then tokens).
    usage: { doc: null, range: "24h", at: 0, error: null,
      sort: { projects: { key: "usage", desc: true }, sessions: { key: "usage", desc: true } } },
    // Client keys (Keys view, key holders only): refetched at most every KEYS_MS. `created` is the
    // key just added, kept in memory only until it is put away; `confirm` is the key whose
    // removal is being confirmed.
    keys: { doc: null, at: 0, error: null, created: null, copied: false, confirm: null },
    // Account order (Overview, Accounts, Routing), remembered in localStorage; filters are not.
    sort: { key: "reset7", reversed: false },
    filter: { q: "", state: "all", provider: "all" },
  };
  const SORT_STORE = "pooltime-sort";
  // The sort menu used to order by headroom left ("left7", "left5": most left first). Those saved
  // values keep their order under the used keys: least used first is "used" ascending, which is the
  // reverse of the menu's natural direction.
  const OLD_SORT_KEYS = { left7: "used7", left5: "used5" };
  function migrateSort(saved) {
    const key = OLD_SORT_KEYS[saved.key];
    return key ? { key, reversed: !saved.reversed } : { key: saved.key, reversed: !!saved.reversed };
  }
  try {
    const saved = JSON.parse(localStorage.getItem(SORT_STORE) || "null");
    if (saved && typeof saved.key === "string") ui.sort = migrateSort(saved);
  } catch (_) { /* private mode or junk: keep the default */ }
  function setSort(next) {
    ui.sort = next;
    try { localStorage.setItem(SORT_STORE, JSON.stringify(next)); } catch (_) { /* private mode */ }
  }

  let manage = false;

  // ---- tiny DOM helper (textContent only; never innerHTML) ----------------------------------
  function h(tag, attrs) {
    const el = document.createElement(tag);
    if (attrs) {
      for (const k of Object.keys(attrs)) {
        const v = attrs[k];
        if (v === null || v === undefined || v === false) continue;
        if (k === "class") el.className = v;
        else if (k === "text") el.textContent = v;
        else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
        else if (v === true) el.setAttribute(k, "");
        else el.setAttribute(k, String(v));
      }
    }
    for (let i = 2; i < arguments.length; i++) append(el, arguments[i]);
    return el;
  }
  function append(el, c) {
    if (c === null || c === undefined || c === false) return;
    if (Array.isArray(c)) { c.forEach((x) => append(el, x)); return; }
    el.appendChild(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  // A table that scrolls sideways by itself where the window is too narrow for it.
  function wideTable(...kids) { return h("div", { class: "table-wrap" }, h("table", null, ...kids)); }
  // A short list, whose words (`td.words`) go under the rest of their row on a phone.
  function listTable(rows) { return h("div", { class: "table-wrap" }, h("table", { class: "list" }, h("tbody", null, rows))); }
  // Text in such a table: it keeps a readable width, where the table would squeeze it to a word a line.
  function fit(text) { return h("span", { class: "fit", "data-text": text, text }); }
  function $(id) { return document.getElementById(id); }

  // ---- time & number formatting -------------------------------------------------------------
  function now() { return Date.now() + ui.skew; }
  function num(n) { return typeof n === "number" ? n.toLocaleString() : "—"; }
  function compact(n) {
    if (typeof n !== "number") return "—";
    if (n < 1000) return String(n);
    // What would round up to 1000 of a unit is 1.0 of the next.
    const [unit, name] = n < 999500 ? [1e3, "k"] : n < 999.5e6 ? [1e6, "M"] : [1e9, "B"];
    const x = n / unit;
    return x.toFixed(x < 9.95 ? 1 : 0) + name;
  }
  function dur(ms) {
    let s = Math.round(Math.abs(ms) / 1000);
    const d = Math.floor(s / 86400); s -= d * 86400;
    const hr = Math.floor(s / 3600); s -= hr * 3600;
    const m = Math.floor(s / 60);
    if (d > 0) return hr ? d + "d " + hr + "h" : d + "d";
    if (hr > 0) return m ? hr + "h " + m + "m" : hr + "h";
    if (m > 0) return m + "m";
    return "<1m";
  }
  function rel(ts) {
    if (!ts) return "—";
    const diff = Date.parse(ts) - now();
    if (Math.abs(diff) < 60000) return "just now";
    return diff > 0 ? "in " + dur(diff) : dur(diff) + " ago";
  }
  function clock(ts) {
    if (!ts) return "—";
    const d = new Date(ts);
    const opts = { hour: "2-digit", minute: "2-digit", hourCycle: "h23" };
    if (d.toDateString() !== new Date(now()).toDateString()) { opts.month = "short"; opts.day = "numeric"; }
    // Only where a date without a year could be read as the wrong one.
    if (Math.abs(d.getTime() - now()) > 300 * 86400 * 1000) opts.year = "numeric";
    return d.toLocaleString(undefined, opts);
  }
  function pct(x) { return Math.round(x * 100) + "%"; }
  function bytes(n) {
    if (typeof n !== "number") return "—";
    if (n < 1024) return n + " B";
    if (n < 1024 * 1024) return (n / 1024).toFixed(1) + " KiB";
    if (n < 1024 * 1024 * 1024) return (n / 1024 / 1024).toFixed(1) + " MiB";
    return (n / 1024 / 1024 / 1024).toFixed(2) + " GiB";
  }

  // ---- account helpers ----------------------------------------------------------------------
  function isDead(a) { return a.status === "needs_login"; }
  // A dead account never shows leftover usage as headroom (spec §4): its windows are ignored
  // even if a stale snapshot is present.
  // An account that cannot be used shows no usage in any view: what it has left is out of reach.
  function unusable(a) { return ["needs_login", "billing", "access_denied"].includes(a.status); }
  function windowsOf(a) { return isDead(a) ? [] : (a.windows || []); }
  // ---- usage as "used" (pure): shares are 0-1, null = unknown / not shown ----------------------
  function clamp01(x) { return Math.max(0, Math.min(1, x)); }
  // Share used of the account-wide 7-day window. The API's `seven_day_left` is its complement and
  // stays the fallback for a daemon that predates `seven_day_used`.
  function sevenDayUsed(a) {
    if (isDead(a)) return null;
    if (typeof a.seven_day_used === "number") return clamp01(a.seven_day_used);
    return typeof a.seven_day_left === "number" ? clamp01(1 - a.seven_day_left) : null;
  }
  // Pool total in subscriptions (one account = 1.0): the sum of the accounts' 7-day usage. An
  // account with no known usage (logged out, no window yet) has no headroom, so it counts as fully
  // used, the mirror of the old "left" total (and in step with the weekly burn).
  function poolUsed(accts) {
    return accts.reduce((t, a) => { const u = sevenDayUsed(a); return t + (u === null ? 1 : u); }, 0);
  }
  // Bar tone for a used share: accent while there is room, warning from 60%, red from 85%.
  function usedTone(used) { return used > 0.85 ? "bad" : used > 0.6 ? "warn" : ""; }
  function reasonText(r) {
    if (!r) return null;
    if (r.startsWith("quota:")) return windowLabel(r.slice(6)) + " quota spent";
    return REASONS[r] || r.replace(/_/g, " ");
  }
  function windowLabel(key, model) {
    const m = /^(\d+)([hdm])/.exec(String(key));
    let base = key;
    if (m) base = m[1] + (m[2] === "h" ? "-hour" : m[2] === "d" ? "-day" : "-min");
    return model ? base + " · " + model : base;
  }
  // Most severe first (the attention list and the Re-login queue).
  function sorted(accounts) {
    return accounts.slice().sort((a, b) =>
      (SEVERITY[a.status] ?? 9) - (SEVERITY[b.status] ?? 9) || String(a.id).localeCompare(String(b.id)));
  }

  // ---- account order (pure: no DOM, no clock; `t` is "now" in ms) ---------------------------
  // key -> [label, natural direction: 1 = ascending]. The first is the default.
  const SORTS = {
    reset7: ["7-day reset (soonest)", 1],
    used7: ["7-day used (most)", -1],
    used5: ["5-hour used (most)", -1],
    severity: ["State (most severe)", 1],
    name: ["Name", 1],
    activity: ["Activity (busiest)", -1],
  };
  function windowMs(key) {
    const m = /^(\d+)([hdm])/.exec(String(key));
    if (!m) return null;
    return Number(m[1]) * (m[2] === "d" ? 86400000 : m[2] === "h" ? 3600000 : 60000);
  }
  function accountWindow(a, token) {
    return windowsOf(a).find((w) => !w.model && String(w.key).split(/[-_]/).includes(token)) || null;
  }
  // The window's next reset in ms. A reported reset already passed rolls forward by the window
  // length (`assumed`: the next usage check will confirm it); unknown -> null.
  function nextReset(w, t) {
    if (!w || !w.reset) return null;
    const r = Date.parse(w.reset);
    if (isNaN(r)) return null;
    if (r > t) return { at: r, assumed: false };
    const d = windowMs(w.key);
    return d ? { at: r + (Math.floor((t - r) / d) + 1) * d, assumed: true } : null;
  }
  function fiveHourUsed(a) {
    const w = isDead(a) ? null : accountWindow(a, "5h");
    return w && typeof w.utilization === "number" ? clamp01(w.utilization) : null;
  }
  function sortValue(a, key, t) {
    if (unusable(a) && ["reset7", "used7", "used5"].includes(key)) return null; // not shown either
    switch (key) {
      case "reset7": { const r = nextReset(accountWindow(a, "7d"), t); return r ? r.at : null; }
      case "used7": return sevenDayUsed(a);
      case "used5": return fiveHourUsed(a);
      case "severity": return SEVERITY[a.status] ?? 9;
      case "name": return String(a.id);
      case "activity": return (a.in_flight || 0) + (a.sessions || 0);
      default: return null;
    }
  }
  // Comparator for `sort` = { key, reversed }. Accounts without a value (no known 7-day reset,
  // cannot be used, ...) always go after those with one, then by name; ties break on the soonest
  // 7-day reset, then the name.
  function compareAccounts(sort, t) {
    const key = SORTS[sort.key] ? sort.key : "reset7";
    const dir = SORTS[key][1] * (sort.reversed ? -1 : 1);
    const byName = (a, b) => String(a.id).localeCompare(String(b.id));
    const nullsLast = (va, vb) => (va == null ? (vb == null ? 0 : 1) : -1);
    return (a, b) => {
      const va = sortValue(a, key, t), vb = sortValue(b, key, t);
      if (va == null || vb == null) return nullsLast(va, vb) || byName(a, b);
      const d = (typeof va === "string" ? va.localeCompare(vb) : va - vb) * dir;
      if (d || key === "name") return d || byName(a, b);
      if (key !== "reset7") {
        const ra = sortValue(a, "reset7", t), rb = sortValue(b, "reset7", t);
        if (ra == null || rb == null) { if (ra !== rb) return nullsLast(ra, rb); } else if (ra !== rb) return ra - rb;
      }
      return byName(a, b);
    };
  }
  function sortAccounts(accounts, sort, t) { return accounts.slice().sort(compareAccounts(sort, t)); }
  // ---- end account order ----

  // Not usable for new requests right now (bro's "unavailable").
  function isUnavailable(a) { return ["needs_login", "billing", "access_denied", "rate_limited"].includes(a.status); }
  // The last ground-truth usage poll failed (a dead account's failure is its state already).
  function usageWarning(a) { return !isDead(a) && !!a.usage_check && a.usage_check.ok === false; }
  function matchesFilter(a, f) {
    const q = f.q.trim().toLowerCase();
    if (q && !String(a.id).toLowerCase().includes(q) &&
        !String((a.identity && a.identity.email) || "").toLowerCase().includes(q)) return false;
    if (f.provider !== "all" && a.provider !== f.provider) return false;
    if (f.state === "all") return true;
    if (f.state === "unavailable") return isUnavailable(a);
    if (f.state === "usage_warning") return usageWarning(a);
    return a.status === f.state;
  }
  // The server decides `expiring` (warn window from config); an account showing a more severe
  // state (e.g. rate-limited) whose login also expires soon still counts for re-login.
  function loginExpiringSoon(a) {
    if (a.status === "expiring") return true;
    if (isDead(a) || !a.refresh_expires_at) return false;
    return Date.parse(a.refresh_expires_at) - now() <= expiryWarnMs();
  }
  // "expires in 2d 4h" / "expired 3h ago, still working" (only a refused refresh ends a login).
  function expiryCountdown(ts) {
    const left = Date.parse(ts) - now();
    return left > 0 ? "login expires " + rel(ts) : "login expired " + rel(ts) + ", still working";
  }
  function pill(status) {
    return h("span", { class: "pill " + status, text: WORDS[status] || status });
  }

  // ---- journal helpers ----------------------------------------------------------------------
  const OUTCOME_CLASS = { completed: "ready", client_cancelled: "badge", failover: "rate_limited" };
  function outcomePill(o) {
    return h("span", { class: "pill " + (OUTCOME_CLASS[o] || "erroring"), text: String(o || "—").replace(/_/g, " ") });
  }
  function ms(n) {
    if (typeof n !== "number") return "—";
    return n < 1000 ? n + " ms" : (n / 1000).toFixed(n < 10000 ? 2 : 1) + " s";
  }
  function lockedPanel(title) {
    return h("div", { class: "panel" },
      h("h2", { text: title }),
      h("p", { class: "empty", text: "Only shown when managing: run `pooltime unlock` and enter the code above, or `pooltime open`." }));
  }
  // The attempt chain of one request (cross-provider hops show as a provider change).
  function chainView(d) {
    if (!d) return h("p", { class: "empty", text: "Loading…" });
    if (d.error) return h("p", { class: "msg err", text: d.error });
    const r = d.request || {};
    const attempts = d.attempts || [];
    const tokens = typeof r.input_tokens === "number"
      ? r.input_tokens + " in / " + r.output_tokens + " out" + (r.cache_read ? " · " + r.cache_read + " cache read" : "")
      : "—";
    return h("div", { class: "chain" },
      h("p", { class: "dim" },
        h("span", { class: "mono", text: r.id }), " · ", r.provider || "—", " · tokens " + tokens,
        r.session_hash ? h("span", null, " · session ", h("span", { class: "mono", text: r.session_hash })) : null,
        r.client ? h("span", null, " · client ", h("span", { class: "mono", text: r.client })) : null),
      attempts.length
        ? h("ol", null, attempts.map((a, i) => h("li", null,
            i > 0 && a.provider !== attempts[i - 1].provider ? h("span", { class: "pill badge warn", text: "cross-provider" }) : null,
            " ", h("strong", { text: a.account }), " ", h("span", { class: "dim", text: a.provider }), " ",
            outcomePill(a.outcome),
            a.reason ? " " + a.reason : "",
            a.upstream_status != null ? " · upstream " + a.upstream_status : "",
            a.upstream_request_id ? h("span", null, " · ", h("span", { class: "mono", text: a.upstream_request_id })) : null,
            " · " + ms(a.ms))))
        : h("p", { class: "empty", text: "No upstream attempt." }));
  }
  // A usage bar: filled from 0 to 100% as the used share grows (like Anthropic's usage page).
  function bar(used) {
    if (typeof used !== "number") return h("div", { class: "bar none", title: "unknown" });
    const f = clamp01(used);
    const tone = usedTone(f);
    const cls = tone ? "bar " + tone : "bar";
    const fill = h("span");
    fill.style.width = (f * 100).toFixed(1) + "%";
    return h("div", { class: cls }, fill);
  }

  // ---- usage by project tables (Projects view) ----
  // Sort value of a project/session line; "usage" is estimated quota, then tokens.
  function usageValue(l, key) {
    switch (key) {
      case "usage": return [typeof l.est_subs === "number" ? l.est_subs : -1, l.tokens || 0];
      case "project": return [String(l.project || "").toLowerCase(), l.key || ""];
      case "key": return [l.key || ""];
      case "accounts": return [(l.accounts || []).length, l.tokens || 0];
      case "last_seen": return [Date.parse(l.last_seen) || 0];
      case "est_subs": return [typeof l.est_subs === "number" ? l.est_subs : -1];
      default: return [typeof l[key] === "number" ? l[key] : -1];
    }
  }
  function sortLines(lines, sort) {
    const dir = sort.desc ? -1 : 1;
    return lines.slice().sort((a, b) => {
      const va = usageValue(a, sort.key), vb = usageValue(b, sort.key);
      for (let i = 0; i < va.length; i++) {
        if (va[i] < vb[i]) return -dir;
        if (va[i] > vb[i]) return dir;
      }
      return String(a.key).localeCompare(String(b.key));
    });
  }
  function accountsText(l) {
    const accts = l.accounts || [];
    if (!accts.length) return "—";
    return accts.map((a) => l.tokens > 0 ? a.account + " " + pct(a.tokens / l.tokens) : a.account).join(" · ");
  }
  // A sortable table of project (or session) lines; clicking a header sorts by it, again reverses.
  function usageTable(which, lines, projects) {
    const sort = ui.usage.sort[which];
    const cols = [
      projects ? ["project", "Project"] : ["key", "Session"],
      projects ? null : ["project", "Project"],
      ["requests", "Requests"],
      ["input_tokens", "Input"],
      ["output_tokens", "Output"],
      ["cache_read", "Cache read"],
      ["cache_write", "Cache write"],
      ["tokens", "Tokens"],
      ["share", "Share"],
      ["est_subs", "Est. quota"],
      ["accounts", "Accounts"],
      projects ? ["sessions", "Sessions"] : null,
      ["last_seen", "Last seen"],
    ].filter(Boolean);
    // The default "usage" order shows on the estimate's column (on Share without an estimate).
    const usageCol = lines.some((l) => typeof l.est_subs === "number") ? "est_subs" : "share";
    const isActive = (key) => sort.key === key || (sort.key === "usage" && key === usageCol);
    const setSortKey = (key) => {
      const textual = key === "project" || key === "key";
      ui.usage.sort[which] = isActive(key) ? { key: sort.key, desc: !sort.desc } : { key, desc: !textual };
      paintView();
    };
    const th = ([key, label]) => {
      const active = isActive(key);
      return h("th", { class: "sortable", tabindex: 0, title: "Sort by " + label.toLowerCase(),
        "aria-sort": active ? (sort.desc ? "descending" : "ascending") : "none",
        onclick: () => setSortKey(key),
        onkeydown: (ev) => { if (ev.key === "Enter" || ev.key === " ") { ev.preventDefault(); setSortKey(key); } } },
        label + (active ? (sort.desc ? " ↓" : " ↑") : ""));
    };
    if (!lines.length) return h("p", { class: "empty", text: "No requests in this range." });
    const best = Math.max(...lines.map((l) => l.share || 0));
    const rows = sortLines(lines, sort).map((l) => h("tr", null,
      projects
        ? h("td", { class: "nowrap" }, h("strong", { text: l.project }))
        : h("td", { class: "mono" }, fit(l.key)),
      projects ? null : h("td", { class: "nowrap", text: l.project }),
      h("td", { class: "num", text: num(l.requests) }),
      h("td", { class: "num", text: compact(l.input_tokens) }),
      h("td", { class: "num", text: compact(l.output_tokens) }),
      h("td", { class: "num", text: compact(l.cache_read) }),
      h("td", { class: "num", text: compact(l.cache_write) }),
      h("td", { class: "num", text: compact(l.tokens) }),
      h("td", { class: "sharecell" }, h("div", { class: "share" }, scoreBar(l.share, best), h("span", { class: "num", text: pct(l.share || 0) }))),
      h("td", { class: "num", text: typeof l.est_subs === "number" ? l.est_subs.toFixed(3) : "—" }),
      h("td", { class: "small" }, fit(accountsText(l))),
      projects ? h("td", { class: "num", text: num(l.sessions) }) : null,
      h("td", { class: "nowrap dim", text: rel(l.last_seen) })));
    return h("div", { class: "table-wrap" }, h("table", { class: "usage" },
      h("thead", null, h("tr", null, cols.map(th))),
      h("tbody", null, rows)));
  }

  // A score bar: the share of the best score in the table (no usage tone).
  function scoreBar(score, best) {
    if (typeof score !== "number" || !(best > 0)) return h("div", { class: "bar none", title: "not scored" });
    const fill = h("span");
    fill.style.width = (clamp01(score / best) * 100).toFixed(1) + "%";
    return h("div", { class: "bar score" }, fill);
  }

  // The model picker: one element for the page's life, its options rebuilt only when the list
  // changes, so a poll never swaps it out from under an open dropdown.
  function modelPicker(d) {
    const r = ui.routing;
    const done = () => { r.pickingUntil = 0; };
    if (!r.select) {
      r.select = h("select", {
        "aria-label": "model",
        // Safari does not focus a select on click, so hold repaints from the press instead.
        onmousedown: () => { r.pickingUntil = Date.now() + 15000; },
        onfocus: () => { r.pickingUntil = Date.now() + 15000; },
        onblur: done,
        onkeydown: (ev) => { if (ev.key === "Escape") done(); },
        onchange: (ev) => { done(); r.model = ev.target.value; ev.target.blur(); loadRouting().then(render); },
      });
    }
    const list = (r.models || []).slice();
    if (!list.some((m) => m.id === d.model)) list.push({ id: d.model, requests: 0 });
    const key = JSON.stringify(list);
    if (key !== r.optionsKey) {
      r.optionsKey = key;
      r.select.replaceChildren(...list.map((m) => h("option", {
        value: m.id,
        text: m.id + (m.requests ? " · " + m.requests + (m.requests === 1 ? " request" : " requests") + " this week" : ""),
      })));
    }
    if (r.select.value !== d.model) r.select.value = d.model;
    return r.select;
  }
  function routingPicking() {
    return ui.view === "routing" && ui.routing.pickingUntil > Date.now();
  }

  // Routing view: which account the next request for a model goes to, and why
  // (GET /api/v1/routing/preview, the live router's own ranking; key holders only).
  function routingPreview() {
    if (!manage) return lockedPanel("Next request");
    const r = ui.routing;
    const d = r.doc;
    const title = h("h2", { text: "Next request" });
    if (!d) {
      return h("div", { class: "panel" }, title,
        r.error ? h("p", { class: "msg err", text: "Could not load the routing preview: " + r.error }) : h("p", { class: "empty", text: "Loading…" }));
    }
    const picker = h("label", { class: "inline" }, "Model", modelPicker(d));
    const rows = d.accounts || [];
    const best = Math.max(0, ...rows.map((a) => (typeof a.score === "number" ? a.score : 0)));
    const fix = (x) => (typeof x === "number" ? x.toFixed(2) : "—");
    const resets = (f) => f.expiry === "at" ? rel(f.expiry_reset) : f.expiry === "spent" ? "used up" : "not known";
    const body = rows.map((a) => {
      const f = a.factors || {};
      const ov = f.weight_override;
      const ex = a.excluded;
      // Like everywhere else: an account that cannot be used shows no (stale) usage.
      const usage = (x) => (typeof x === "number" && !unusable(a) ? pct(x) : "—");
      return h("tr", { class: a.eligible ? (a.next ? "next" : "") : "excluded" },
        h("td", { class: "nowrap" }, h("strong", { text: a.id }), " ", h("span", { class: "dim small", text: a.provider })),
        h("td", null, a.eligible
          ? h("span", { class: "pill ready", text: "Eligible" })
          : h("span", { class: "small", title: ex ? ex.reason : null }, fit(ex ? ex.detail : "—"))),
        h("td", { class: "num", text: usage(f.five_hour_used) }),
        h("td", { class: "num", text: usage(f.seven_day_used) }),
        h("td", { class: "num", text: resets(f) }),
        h("td", { class: "num", text: fix(f.expiry_share) }),
        h("td", { class: "num", title: "1.00 = no taper", text: fix(f.taper) }),
        h("td", { class: "num", text: String(f.priority) }),
        h("td", { class: "num" }, String(f.effective_weight),
          ov ? h("span", { class: "chip", title: "base weight " + f.weight, text: "until " + clock(ov.until) }) : null),
        h("td", { class: "num", title: f.in_flight ? f.in_flight + " in flight" : null, text: String(f.sessions) }),
        h("td", { class: "num" }, h("strong", { text: fix(a.score) })),
        h("td", { class: "scorecell" }, scoreBar(a.score, best)),
        h("td", { class: "nowrap" }, a.next ? h("span", { class: "pill ready", text: "Next" }) : a.tied ? h("span", { class: "chip", text: "tied" }) : null));
    });
    const heads = ["Account", "Eligible", "5h used", "7d used", "7d resets", "Expiry share", "Taper", "Priority", "Weight", "Sessions", "Score", "", "Next"];
    return h("div", { class: "panel" },
      h("div", { class: "panel-head" }, title, picker),
      h("p", { class: "route-summary", text: d.summary }),
      r.error ? h("p", { class: "msg err", text: "Stale: the last refresh failed (" + r.error + ")" }) : null,
      h("p", { class: "section-note", text:
        "Score = weight × expiry share × taper ÷ (pinned sessions + 1). Only the lowest priority number with an eligible account competes. " +
        "The expiry share favours the account whose 7-day window resets soonest (5, 3, 2, 1, then halving); the taper lowers accounts with little 5-hour room left, " +
        "and accounts over the 5-hour limit sit out while others have room. Exact ties take turns. " + ((d.sticky && d.sticky.note) || "") }),
      h("div", { class: "table-wrap" },
        h("table", { class: "routing" },
          h("thead", null, h("tr", null, heads.map((t) => h("th", { text: t })))),
          h("tbody", null, body))));
  }

  // ---- weekly burn chart (plain SVG via createElementNS; no inline style, CSP-safe) ----------
  const SVG_NS = "http://www.w3.org/2000/svg";
  function s(tag, attrs) {
    const el = document.createElementNS(SVG_NS, tag);
    if (attrs) {
      for (const k of Object.keys(attrs)) {
        const v = attrs[k];
        if (v === null || v === undefined || v === false) continue;
        if (k === "text") el.textContent = v;
        else el.setAttribute(k, String(v));
      }
    }
    for (let i = 2; i < arguments.length; i++) {
      const c = arguments[i];
      if (c) [].concat(c).forEach((x) => x && el.appendChild(x));
    }
    return el;
  }
  function subs(x) { return (typeof x === "number" ? x : 0).toFixed(1); }

  // One bar per ISO week (subs used); the current week adds a dashed "projected" outline; a
  // dashed rule marks the pool size (N subs). Native <title> tooltips per bar.
  function burnChart(b) {
    const weeks = (b.weeks || []).slice(-12);
    const f = b.forecast || {};
    const n = f.accounts || 0;
    const W = 640, H = 200, padL = 30, padR = 8, padT = 14, padB = 22;
    const top = Math.max(1, n, f.projected || 0, ...weeks.map((w) => w.subs_used || 0));
    const max = Math.ceil(top);
    const y = (v) => padT + (H - padT - padB) * (1 - v / max);
    const slot = (W - padL - padR) / Math.max(1, weeks.length);
    const bw = Math.max(6, Math.min(36, slot * 0.6));
    const ticks = [];
    const step = max <= 4 ? 1 : Math.ceil(max / 4);
    for (let v = 0; v <= max; v += step) {
      ticks.push(s("line", { class: "grid", x1: padL, x2: W - padR, y1: y(v), y2: y(v) }));
      ticks.push(s("text", { class: "axis", x: padL - 6, y: y(v) + 4, "text-anchor": "end", text: String(v) }));
    }
    const marks = weeks.map((w, i) => {
      const x = padL + slot * i + (slot - bw) / 2;
      const cur = i === weeks.length - 1 && w.week === f.week;
      const v = w.subs_used || 0;
      const parts = (w.per_account || []).map((a) => a.account + " " + subs(a.consumed)).join(", ");
      const g = s("g", null, s("title", { text: w.week + " (from " + w.start + "): " + subs(v) + " subs" + (parts ? " · " + parts : "") }));
      if (cur && typeof f.projected === "number" && f.projected > v) {
        g.appendChild(s("rect", { class: "proj", x, y: y(f.projected), width: bw, height: Math.max(0, y(v) - y(f.projected)), rx: 3 }));
      }
      g.appendChild(s("rect", { class: cur ? "used cur" : "used", x, y: y(v), width: bw, height: Math.max(0, y(0) - y(v)), rx: 3 }));
      // Hit target the full slot height, so thin bars are easy to hover.
      g.appendChild(s("rect", { class: "hit", x: padL + slot * i, y: padT, width: slot, height: H - padT - padB }));
      g.appendChild(s("text", { class: "axis", x: x + bw / 2, y: H - 6, "text-anchor": "middle", text: (w.week || "").slice(5) }));
      if (cur || i % 4 === 0) g.appendChild(s("text", { class: "val", x: x + bw / 2, y: y(v) - 4, "text-anchor": "middle", text: subs(v) }));
      return g;
    });
    const cap = n ? [
      s("line", { class: "cap", x1: padL, x2: W - padR, y1: y(n), y2: y(n) }),
      s("text", { class: "axis", x: W - padR, y: y(n) - 4, "text-anchor": "end", text: n + (n === 1 ? " sub" : " subs") }),
    ] : null;
    return s("svg", { class: "burn", viewBox: "0 0 " + W + " " + H, role: "img", "aria-label": "Subscriptions used per week" },
      ticks, cap, marks);
  }

  // "Thu 09:00" in the browser's local time.
  // With the date ("Thu 26 Nov 09:00") when more than 6 days away: a bare weekday reads as this week's.
  function weekdayTime(iso) {
    const d = new Date(iso);
    if (isNaN(d)) return "?";
    const far = d.getTime() - Date.now() > 6 * 86400 * 1000;
    const wd = d.toLocaleDateString(undefined, { weekday: "short" });
    const day = far ? wd + " " + d.getDate() + " " + d.toLocaleDateString(undefined, { month: "short" }) : wd;
    return day + " " + String(d.getHours()).padStart(2, "0") + ":" + String(d.getMinutes()).padStart(2, "0");
  }
  function span(secs) {
    if (secs < 3600) return "<1h";
    const hrs = Math.round(secs / 3600);
    return hrs < 48 ? "~" + hrs + "h" : "~" + Math.round(secs / 86400) + " days";
  }

  // The runway forecast (does the 7-day quota last at the current burn rate?), or null.
  function runwayLine(r) {
    if (!r || !r.state || r.state === "unknown") return null;
    const rate = typeof r.rate_per_hour === "number"
      ? " (" + r.rate_per_hour.toFixed(2) + " subs/h over the last " + Math.round(r.rate_window_hours || 0) + "h)"
      : "";
    const low = r.low_confidence ? " · low confidence: only " + Math.round(r.rate_window_hours || 0) + "h of history" : "";
    let text;
    if (r.state === "lasts") text = "Runway: the 7-day quota lasts at the current rate" + rate;
    else if (r.state === "out") {
      text = r.next_reset
        ? "Runway: the pool is out of 7-day quota until the next reset (" + weekdayTime(r.next_reset) + ")"
        : "Runway: the pool is out of 7-day quota (no reset known)";
    } else if (r.next_reset && typeof r.short_by_secs === "number") {
      text = "Runway: at the current rate the pool runs out " + span(r.short_by_secs) +
        " before the next reset (" + weekdayTime(r.next_reset) + ")" + rate;
    } else {
      text = "Runway: at the current rate the pool runs out " + weekdayTime(r.exhausts_at) + " (no reset known)" + rate;
    }
    text += low;
    return r.at_risk
      ? h("p", { class: "runway warn-text" }, h("strong", { text: "⚠ " + text }))
      : h("p", { class: "runway dim", text });
  }

  function burnPanel() {
    const b = ui.burn;
    const title = h("h2", { text: "Weekly burn" });
    if (!b) return h("div", { class: "panel" }, title, h("p", { class: "empty", text: ui.burnError ? "Cannot load the weekly burn: " + ui.burnError : "Loading…" }));
    const f = b.forecast || {};
    const idle = b.idle_accounts || [];
    const pace = typeof f.projected === "number"
      ? "On pace for ~" + subs(f.projected) + " of " + f.accounts + (f.accounts === 1 ? " sub" : " subs") + " this week"
      : "This week just started: no forecast yet";
    return h("div", { class: "panel" }, title,
      ui.burnError ? h("p", { class: "msg err", text: "Stale: the last refresh failed (" + ui.burnError + ")" }) : null,
      h("p", { class: "sub" }, h("strong", { text: pace }), " · " + subs(f.subs_used_so_far) + " used so far (" + pct(f.elapsed_fraction || 0) + " of the week)"),
      runwayLine(b.runway),
      burnChart(b),
      idle.length
        ? h("p", { class: "dim" }, idle.length + (idle.length === 1 ? " sub" : " subs") + " mostly idle this week: ",
            idle.map((id, i) => h("span", null, i ? ", " : "", h("strong", { text: id }))))
        : h("p", { class: "dim", text: "No idle subs this week." }));
  }

  // ---- API ----------------------------------------------------------------------------------
  async function api(method, path, body) {
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), TIMEOUT_MS);
    try {
      const resp = await fetch(path, {
        method,
        credentials: "same-origin",
        cache: "no-store",
        headers: body === undefined ? {} : { "content-type": "application/json" },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: ctl.signal,
      });
      let json = null;
      try { json = await resp.json(); } catch (_) { /* empty body */ }
      if (!resp.ok) {
        const msg = (json && json.error && json.error.message) || "HTTP " + resp.status;
        if (resp.status === 401) lostSession();
        const err = new Error(msg);
        err.status = resp.status;
        throw err;
      }
      return json;
    } catch (e) {
      if (e.name === "AbortError") throw new Error("timed out");
      throw e;
    } finally {
      clearTimeout(timer);
    }
  }

  function lostSession() {
    manage = false;
    document.body.dataset.mode = "read-only";
    render();
  }

  // Requests / Events data (management key required; the read-only view shows a hint instead).
  async function loadJournal() {
    if (!manage || (ui.view !== "requests" && ui.view !== "events")) return;
    const j = ui.journal;
    const { client, errorsOnly } = j;
    try {
      if (ui.view === "requests") {
        const [reqs, stats] = await Promise.all([
          api("GET", "/api/v1/requests?limit=100" + (j.errorsOnly ? "&errors_only=true" : "") +
            (j.client ? "&client=" + encodeURIComponent(j.client) : "")),
          api("GET", "/api/v1/stats"),
        ]);
        if (j.client !== client || j.errorsOnly !== errorsOnly) return; // another filter by now
        j.requests = reqs.requests || [];
        j.stats = stats;
      } else {
        const ev = await api("GET", "/api/v1/timeline?limit=200");
        j.events = ev.events || [];
      }
      j.error = null;
    } catch (e) {
      j.error = e.message;
    }
  }

  const BURN_MS = 60000;
  async function loadBurn() {
    if (!manage || ui.view !== "overview" || Date.now() - ui.burnAt < BURN_MS) return;
    try {
      ui.burn = await api("GET", "/api/v1/analytics/burn?weeks=12");
      ui.burnError = null;
    } catch (e) {
      ui.burnError = e.message;
    }
    ui.burnAt = Date.now();
  }

  const USAGE_MS = 30000;
  async function loadUsage(force) {
    const u = ui.usage;
    if (!manage || ui.view !== "projects") return;
    if (!force && u.doc && u.doc.range === u.range && Date.now() - u.at < USAGE_MS) return;
    try {
      u.doc = await api("GET", "/api/v1/analytics/projects?range=" + encodeURIComponent(u.range));
      u.error = null;
    } catch (e) {
      u.error = e.message;
    }
    u.at = Date.now();
  }

  async function setUsageRange(r) {
    ui.usage.range = r;
    paintView();
    await loadUsage(true);
    render();
  }

  const KEYS_MS = 15000;
  // Also for the Requests view: its client filter offers the keys.
  async function loadKeys(force) {
    const k = ui.keys;
    const seq = k.seq = (k.seq || 0) + (force ? 1 : 0);
    if (!manage || (ui.view !== "keys" && ui.view !== "requests")) return;
    // There it only needs their names, and the usage costs the pool a pass over its journal.
    const every = ui.view === "keys" ? KEYS_MS : 300000;
    if (!force && k.doc && Date.now() - k.at < every) return;
    try {
      const doc = await api("GET", "/api/v1/keys");
      if (seq !== k.seq) return; // asked before a key was added or removed
      k.doc = doc;
      k.error = null;
    } catch (e) {
      if (seq !== k.seq) return;
      k.error = e.message;
    }
    k.at = Date.now();
  }

  const MODELS_MS = 300000;
  async function loadRouting() {
    if (!manage || ui.view !== "routing") return;
    const r = ui.routing;
    // Polls of a chosen model skip the picker list (it costs a journal query).
    const wantModels = !r.models || Date.now() - r.modelsAt > MODELS_MS;
    const q = r.model
      ? "?model=" + encodeURIComponent(r.model) + (wantModels ? "&models=true" : "")
      : "";
    try {
      const doc = await api("GET", "/api/v1/routing/preview" + q);
      if (doc && doc.models) { r.models = doc.models; r.modelsAt = Date.now(); }
      if (doc && !r.model) r.model = doc.model;
      r.doc = doc;
      r.error = null;
    } catch (e) {
      r.error = e.message;
    }
  }

  async function toggleRequest(id) {
    const j = ui.journal;
    if (j.open[id]) { delete j.open[id]; render(); return; }
    j.open[id] = true;
    render();
    try {
      j.details[id] = await api("GET", "/api/v1/requests/" + encodeURIComponent(id));
    } catch (e) {
      j.details[id] = { error: e.message };
    }
    render();
  }

  async function setErrorsOnly(on) {
    ui.journal.errorsOnly = on;
    await loadJournal();
    render();
  }

  async function setClient(client, errorsOnly) {
    ui.journal.client = client;
    if (errorsOnly !== undefined) ui.journal.errorsOnly = errorsOnly;
    ui.journal.requests = null;
    if (document.activeElement && document.activeElement.blur) document.activeElement.blur();
    await loadJournal();
    render();
  }

  async function loadStatus() {
    const n = ++ui.asked;
    const data = await api("GET", "/api/v1/status");
    if (n < ui.applied) return;
    ui.applied = n;
    ui.data = data;
    if (data && data.now) ui.skew = Date.parse(data.now) - Date.now();
  }

  async function poll() {
    try {
      await loadStatus();
      ui.error = null;
      ui.lastOk = Date.now();
      render(true); // what follows may take long
      await loadJournal();
      await loadBurn();
      await loadRouting();
      await loadUsage();
      await loadKeys();
      render(true);
    } catch (e) {
      ui.error = e.message;
      if (ui.data) renderConn();
      else render();
    } finally {
      setTimeout(poll, POLL_MS);
    }
  }

  // ---- rendering ----------------------------------------------------------------------------
  // Typing in a field that a repaint would disturb. A checkbox holds no draft, and the search box
  // keeps its text, focus and caret.
  function editing() {
    const el = document.activeElement;
    return !!el && $("main").contains(el) && /^(INPUT|SELECT|TEXTAREA)$/.test(el.tagName) &&
      el.type !== "checkbox" && el.type !== "search";
  }

  // Text is selected in the view (an id to copy). Holds the polls' repaints off for a minute at most.
  const SELECTING_MS = 60000;
  function selecting() {
    const s = window.getSelection();
    return !!s && !s.isCollapsed && $("main").contains(s.anchorNode) && Date.now() - ui.painted < SELECTING_MS;
  }

  // `polled`: nobody asked for this repaint.
  function render(polled) {
    renderConn();
    renderNav();
    if (!ui.data) {
      const v = $("view-" + ui.view);
      v.replaceChildren(h("div", { class: "panel empty", text: ui.error ? "Cannot reach pooltime: " + ui.error : "Loading…" }));
      return;
    }
    renderBanner();
    // Leave the view alone while the user is typing in it; drafts survive the next render.
    if (editing() || routingPicking() || (polled === true && selecting())) return;
    paintView();
  }

  // What stays the same of a control across repaints: its id, or its words and those of its row.
  function controlKey(el) {
    if (el.id) return el.id;
    if (el.dataset.key) return el.dataset.key;
    const row = el.closest("tr, .card");
    const name = row && row.querySelector("strong, h3");
    return [el.tagName, el.getAttribute("aria-label") || (el.closest("label") || el).textContent, name ? name.textContent : ""].join("|");
  }

  // Repaints the view. The keyboard focus and how far tables are scrolled sideways stay.
  function paintView() {
    const fn = VIEWS[ui.view] || VIEWS.overview;
    const view = $("view-" + ui.view);
    const at = document.activeElement;
    const key = at && at !== view && view.contains(at) ? controlKey(at) : null;
    const caret = key && at.type === "search" ? [at.selectionStart, at.selectionEnd] : null;
    const scrolled = [...view.querySelectorAll(".table-wrap")].map((w) => w.scrollLeft);
    view.replaceChildren(...[].concat(fn(ui.data)));
    ui.painted = Date.now();
    const wraps = view.querySelectorAll(".table-wrap");
    if (wraps.length === scrolled.length) scrolled.forEach((x, i) => { if (x) wraps[i].scrollLeft = x; });
    if (key === null || view.contains(document.activeElement)) return;
    const same = [...view.querySelectorAll("a, button, input, select, [tabindex]")].filter((el) => controlKey(el) === key);
    if (same.length !== 1) return;
    same[0].focus({ preventScroll: true });
    if (caret) try { same[0].setSelectionRange(caret[0], caret[1]); } catch (_) { /* type=search */ }
  }

  // Sort and filter bar over an account list (Overview table, Accounts cards). Changes repaint
  // at once; the search box keeps focus and caret across the repaint.
  function accountToolbar(all, shown) {
    const v = ui.view;
    const f = ui.filter;
    const pick = (fn) => (ev) => { fn(ev.target.value); ev.target.blur(); paintView(); };
    const providers = [...new Set(all.map((a) => a.provider))].sort();
    const present = Object.keys(WORDS).filter((s) => all.some((a) => a.status === s));
    const warned = all.some(usageWarning);
    const searchId = "acct-search-" + v;
    return h("div", { class: "toolbar" },
      h("label", { class: "inline" }, h("span", { class: "dim", text: "Sort" }),
        h("select", { "aria-label": "Sort accounts", onchange: pick((k) => setSort({ key: k, reversed: false })) },
          Object.keys(SORTS).map((k) => h("option", { value: k, selected: ui.sort.key === k, text: SORTS[k][0] })))),
      h("button", { type: "button", class: "small ghost", title: "Reverse the order", "aria-pressed": ui.sort.reversed ? "true" : "false",
        onclick: () => { setSort({ key: ui.sort.key, reversed: !ui.sort.reversed }); paintView(); } },
        ui.sort.reversed ? "Reversed" : "Reverse"),
      h("input", { id: searchId, type: "search", placeholder: "Search name or email", value: f.q, "aria-label": "Search accounts",
        oninput: (ev) => { f.q = ev.target.value; paintView(); } }),
      h("select", { "aria-label": "Account state", onchange: pick((x) => { f.state = x; }) },
        h("option", { value: "all", text: "All states" }),
        h("option", { value: "unavailable", selected: f.state === "unavailable", text: "Unavailable" }),
        warned || f.state === "usage_warning" ? h("option", { value: "usage_warning", selected: f.state === "usage_warning", text: "Usage check failing" }) : null,
        present.concat(present.includes(f.state) || !WORDS[f.state] ? [] : [f.state]).map((s) =>
          h("option", { value: s, selected: f.state === s, text: WORDS[s] }))),
      providers.length > 1 || f.provider !== "all"
        ? h("select", { "aria-label": "Provider", onchange: pick((x) => { f.provider = x; }) },
            h("option", { value: "all", text: "All providers" }),
            providers.map((p) => h("option", { value: p, selected: f.provider === p, text: p })))
        : null,
      h("span", { class: "dim grow-right", text: shown === all.length ? all.length + (all.length === 1 ? " account" : " accounts") : shown + " of " + all.length + " accounts" }),
      shown !== all.length
        ? h("button", { type: "button", class: "small ghost", onclick: () => { ui.filter = { q: "", state: "all", provider: "all" }; paintView(); } }, "Clear filters")
        : null);
  }

  // The accounts to list, filtered and in the chosen order.
  function listed(all) {
    return sortAccounts(all.filter((a) => matchesFilter(a, ui.filter)), ui.sort, now());
  }

  function renderConn() {
    const c = $("conn");
    if (ui.error) {
      c.className = "conn down";
      c.textContent = "offline: " + ui.error;
    } else if (ui.data) {
      c.className = "conn";
      c.textContent = (manage ? "managing" : "read-only") + " · v" + (ui.data.version || "?");
    }
  }

  function renderNav() {
    document.querySelectorAll(".tabs a").forEach((a) => a.classList.toggle("active", a.dataset.view === ui.view));
    document.querySelectorAll(".view").forEach((s) => s.classList.toggle("active", s.dataset.view === ui.view));
    if (ui.tab === ui.view) return;
    ui.tab = ui.view;
    // The row of tabs scrolls on a phone.
    document.querySelectorAll(".tabs a").forEach((a) => { if (a.dataset.view === ui.view) a.scrollIntoView({ block: "nearest", inline: "nearest" }); });
  }

  // "N accounts need login · M expire today [Re-login all]" from the status `counts`.
  function renderBanner() {
    const b = $("banner");
    const accts = ui.data.accounts || [];
    const dead = accts.filter(isDead);
    const expiring = accts.filter((a) => !isDead(a) && loginExpiringSoon(a));
    const blocked = accts.filter((a) => a.status === "billing" || a.status === "access_denied");
    const erroring = accts.filter((a) => a.status === "erroring");
    const c = ui.data.counts || { needs_login: dead.length, expiring_today: 0, expiring: expiring.length };
    const later = c.expiring - c.expiring_today;
    const parts = [];
    if (c.needs_login) parts.push(c.needs_login + (c.needs_login === 1 ? " account needs" : " accounts need") + " login");
    if (c.expiring_today) parts.push(c.expiring_today + (c.expiring_today === 1 ? " expires" : " expire") + " today");
    if (later > 0) parts.push(later + (later === 1 ? " login expires" : " logins expire") + " soon");
    if (blocked.length) parts.push(blocked.length + " blocked (billing / access)");
    if (erroring.length) parts.push(erroring.length + " erroring");
    // Upstream hosts whose DNS lookups keep failing (no account is to blame).
    const dnsDown = ((ui.data.network || {}).dns_down || []).map((o) => o.host);
    if (dnsDown.length) parts.push("DNS lookups failing for " + dnsDown.join(", "));
    if (!parts.length) { b.hidden = true; return; }
    b.hidden = false;
    b.className = dead.length || blocked.length || erroring.length ? "banner" : "banner warn";
    // Re-login all: needs-login first, then the soonest expiry; one sign-in at a time (the
    // dialog starts the next only after the current one has settled).
    const soonest = (a, z) => Date.parse(a.refresh_expires_at) - Date.parse(z.refresh_expires_at);
    const queue = sorted(dead).concat(expiring.slice().sort(soonest)).map((a) => a.id);
    b.replaceChildren(
      h("span", { class: "grow", text: parts.join(" · ") }),
      ...(queue.length && manage
        ? [h("button", { type: "button", class: "small", onclick: () => relogin.start(queue) }, "Re-login all")]
        : []),
      // Read-only view: say how to get the Re-login buttons rather than offering nothing.
      ...(queue.length && !manage
        ? [h("span", null, "run ", h("code", { text: "pooltime unlock" }), " and enter the code above to sign in from here")]
        : []),
      h("a", { href: "#accounts" }, "View accounts"),
    );
  }

  // ---- views --------------------------------------------------------------------------------
  const VIEWS = {
    overview(d) {
      const accts = d.accounts || [];
      const pool = d.pool || {};
      const n = pool.accounts || accts.length;
      const counts = {};
      accts.forEach((a) => { counts[a.status] = (counts[a.status] || 0) + 1; });
      const total = poolUsed(accts);
      const hero = h("div", { class: "panel" },
        h("h2", { text: "7-day picture" }),
        h("div", { class: "hero" },
          h("div", null,
            h("div", { class: "big" }, Math.max(0, total).toFixed(2), " ", h("small", { text: "of " + n + (n === 1 ? " subscription" : " subscriptions") + " used this week" })),
            h("div", { class: "sub", text: heroSub(accts, pool, n) })),
          bar(n ? total / n : null)),
        h("div", { class: "counts" },
          Object.keys(WORDS).filter((s) => counts[s]).map((s) =>
            h("span", { class: "pill " + s, text: counts[s] + " " + WORDS[s] }))));

      const rows = listed(accts).map(accountRow);
      const table = h("div", { class: "panel" },
        h("h2", { text: "Accounts" }),
        accts.length ? accountToolbar(accts, rows.length) : null,
        rows.length
          ? h("div", { class: "table-wrap" }, h("table", { class: "accounts" }, h("thead", null, h("tr", null,
              ["Account", "State", "5-hour used", "7-day used", "7-day reset", "Activity"].map((t) => h("th", { text: t })))),
            h("tbody", null, rows)))
          : h("p", { class: "empty", text: accts.length ? "No accounts match the filters." : "No accounts yet. Add one with `pooltime accounts add`." }));

      // Anything that needs a look, most severe first (needs login on top), whatever the sort.
      const attention = sorted(accts.filter((a) => a.status !== "ready" || loginExpiringSoon(a) || usageWarning(a))).map((a) => h("tr", null,
        h("td", { class: "nowrap" }, h("strong", { text: a.id })),
        h("td", null, pill(a.status)),
        h("td", { class: "dim nowrap", text: a.status_since ? "for " + dur(now() - Date.parse(a.status_since)) : "—" }),
        h("td", { class: "words" }, fit([statusDetail(a), usageWarning(a) ? usageCheckText(a) : ""].filter(Boolean).join(" · "))),
        h("td", { class: "nowrap" }, (isDead(a) || loginExpiringSoon(a)) && manage
          ? h("button", { type: "button", class: "small", onclick: () => relogin.start([a.id]) }, "Re-login")
          : null)));
      const list = h("div", { class: "panel" },
        h("h2", { text: "Needs attention" }),
        attention.length
          ? listTable(attention)
          : h("p", { class: "empty", text: accts.length ? "Nothing: every account is ready." : "—" }));
      return [hero, list, table, manage ? burnPanel() : lockedPanel("Weekly burn")];
    },

    accounts(d) {
      const all = d.accounts || [];
      if (!all.length) return h("div", { class: "panel empty", text: "No accounts yet. Add one with `pooltime accounts add`." });
      const accts = listed(all);
      return [
        h("div", { class: "panel toolbar-panel" }, accountToolbar(all, accts.length)),
        accts.length ? h("div", { class: "cards" }, accts.map(accountCard)) : h("div", { class: "panel empty", text: "No accounts match the filters." }),
      ];
    },

    routing(d) {
      const accts = sortAccounts(d.accounts || [], ui.sort, now());
      const ro = !manage;
      const rows = accts.map((a) => {
        const key = "routing:" + a.id;
        const dr = ui.drafts[key] || {};
        const set = (field) => (ev) => { (ui.drafts[key] = ui.drafts[key] || {})[field] = ev.target.value; };
        const ov = a.weight_override;
        return h("tr", null,
          h("td", { class: "nowrap" }, h("strong", { text: a.id }), " ", pill(a.status)),
          h("td", null, h("input", { type: "number", min: 0, step: 1, value: dr.priority ?? a.priority, disabled: ro, "aria-label": "priority of " + a.id, oninput: set("priority") })),
          h("td", null, h("input", { type: "number", min: 0, step: 0.1, value: dr.weight ?? a.weight, disabled: ro, "aria-label": "weight of " + a.id, oninput: set("weight") })),
          h("td", null, h("input", { type: "datetime-local", class: "until-input", value: dr.until ?? "", disabled: ro, "aria-label": "until of " + a.id, oninput: set("until") })),
          h("td", { class: "nowrap" }, ov
            ? h("span", null, "weight " + ov.weight + " until " + clock(ov.until) + " ",
              manage ? h("button", { type: "button", class: "small ghost", onclick: () => saveRouting(a, { until: null }) }, "Cancel") : null)
            : h("span", { class: "dim", text: "—" })),
          h("td", { class: "nowrap" },
            manage ? h("button", { type: "button", class: "small", onclick: () => saveRouting(a) }, "Save") : null,
            " ", msgEl(key)));
      });
      const table = h("div", { class: "panel" },
        h("h2", { text: "Priority & weight" }),
        h("p", { class: "section-note", text: "Lower priority number is preferred. With “until”, the weight is a temporary override that reverts by itself at that time." }),
        wideTable(
          h("thead", null, h("tr", null, ["Account", "Priority", "Weight", "Until (optional)", "Active override", ""].map((t) => h("th", { text: t })))),
          h("tbody", null, rows)));

      const t = d.tuning || {};
      const tk = "tuning";
      const td = ui.drafts[tk] || {};
      const field = (name, label, help) => [
        h("label", { for: "tune-" + name, text: label }),
        h("input", { id: "tune-" + name, type: "number", step: 0.05, min: 0, value: td[name] ?? t[name], disabled: ro,
          oninput: (ev) => { (ui.drafts[tk] = ui.drafts[tk] || {})[name] = ev.target.value; } }),
        h("span", { class: "help", text: help }),
      ];
      const tuning = h("div", { class: "panel" },
        h("h2", { text: "Tuning" }),
        h("div", { class: "form-grid" },
          field("five_hour_exp", "5-hour exponent", "How strongly 5-hour usage lowers an account's score."),
          field("min_headroom", "Minimum headroom", "Accounts with less 5-hour headroom than this are skipped while others have room (0.1 = skipped above 90% used)."),
          field("headroom_taper_start", "Headroom taper start", "Below this headroom an account's share tapers off (0.2 = from 80% 5-hour used).")),
        h("div", { class: "inline card-actions" },
          manage ? h("button", { type: "button", onclick: saveTuning }, "Save tuning") : null, msgEl(tk)));
      return [routingPreview(), table, tuning];
    },

    mappings(d) {
      const m = d.mapping || { enabled: false, mappings: [] };
      const ro = !manage;
      const rows = (m.mappings || []).map((row) => {
        const key = "map:" + row.from;
        const effort = row.effort ? Object.keys(row.effort).sort().map((k) => k + " → " + row.effort[k]).join(", ") : "";
        return h("tr", null,
          h("td", { class: "mono", text: row.from }),
          h("td", null, h("input", { value: ui.drafts[key] ?? row.to, disabled: ro, "aria-label": "target for " + row.from,
            oninput: (ev) => { ui.drafts[key] = ev.target.value; } })),
          h("td", { class: "dim" }, fit(effort || "—")),
          h("td", { class: "nowrap" },
            manage ? h("button", { type: "button", class: "small", onclick: () => saveMapping(row, ui.drafts[key] ?? row.to, key) }, "Save") : null,
            " ", msgEl(key)));
      });
      const addKey = "map:new";
      const add = ui.drafts[addKey] || {};
      const addRow = manage ? h("tr", null,
        h("td", null, h("input", { placeholder: "family, e.g. opus", value: add.from ?? "", "aria-label": "new mapping from",
          oninput: (ev) => { (ui.drafts[addKey] = ui.drafts[addKey] || {}).from = ev.target.value; } })),
        h("td", null, h("input", { placeholder: "route id", value: add.to ?? "", "aria-label": "new mapping to",
          oninput: (ev) => { (ui.drafts[addKey] = ui.drafts[addKey] || {}).to = ev.target.value; } })),
        h("td", null),
        h("td", { class: "nowrap" },
          h("button", { type: "button", class: "small", onclick: () => saveMapping({ from: (ui.drafts[addKey] || {}).from || "" }, (ui.drafts[addKey] || {}).to || "", addKey) }, "Add"),
          " ", msgEl(addKey))) : null;
      return h("div", { class: "panel" },
        h("h2", { text: "Model mappings" }),
        h("div", { class: "inline" },
          h("label", { class: "inline" },
            h("input", { type: "checkbox", checked: ui.drafts["map:enabled"] ?? !!m.enabled, disabled: ro, onchange: (ev) => setMappingEnabled(ev.target.checked) }),
            "Route mapped Claude families to their targets"),
          h("span", { class: "pill " + (m.enabled ? "ready" : "badge"), text: m.enabled ? "On" : "Off" }),
          msgEl("map:enabled")),
        h("p", { class: "section-note", text: "Requests for a mapped family go to the target route instead." }),
        wideTable(
          h("thead", null, h("tr", null, ["From", "To", "Effort", ""].map((t) => h("th", { text: t })))),
          h("tbody", null, rows, addRow)));
    },

    projects() {
      if (!manage) return lockedPanel("Usage by project");
      const u = ui.usage;
      const doc = u.doc && u.doc.range === u.range ? u.doc : null;
      const ranges = h("div", { class: "inline" },
        ["24h", "7d", "30d"].map((r) => h("button", { type: "button", class: "small" + (u.range === r ? "" : " ghost"),
          "aria-pressed": u.range === r ? "true" : "false", onclick: () => setUsageRange(r) }, r === "24h" ? "24 hours" : r === "7d" ? "7 days" : "30 days")),
        u.error ? h("span", { class: "msg err", text: u.error }) : null);
      const t = (doc && doc.totals) || {};
      const q = doc && doc.quota;
      const note = !doc ? "" : q
        ? "Est. quota: each account's sampled 7-day usage in this range (" + q.consumed.toFixed(2) + " subscriptions in all" +
          (q.unattributed > 0 ? ", " + q.unattributed.toFixed(2) + " with no recorded requests behind it" : "") +
          ") split over the projects by weighted tokens (output ×5, cache write ×1.25, cache read ×0.1). An estimate."
        : "No usage history in this range, so no quota estimate: tokens only.";
      const head = h("div", { class: "panel" },
        h("div", { class: "panel-head" }, h("h2", { text: "Usage by project" }), ranges),
        doc ? h("p", { class: "section-note" },
          num(t.requests) + " requests · " + compact(t.tokens) + " tokens (" + compact(t.input_tokens) + " in · " +
          compact(t.output_tokens) + " out · " + compact(t.cache_read) + " cache read · " + compact(t.cache_write) + " cache write). " +
          "The project is the git repository (or directory) of the Claude Code session; \"unknown\" has no session or no working directory. " + note) : null,
        doc ? usageTable("projects", doc.projects || [], true) : h("p", { class: "empty", text: u.error ? "" : "Loading…" }));
      const sessions = h("div", { class: "panel" },
        h("h2", { text: "Sessions" }),
        doc && doc.sessions_total > (doc.sessions || []).length
          ? h("p", { class: "section-note", text: "The " + doc.sessions.length + " sessions with the most usage of " + doc.sessions_total + "." })
          : null,
        doc ? usageTable("sessions", doc.sessions || [], false) : h("p", { class: "empty", text: u.error ? "" : "Loading…" }));
      return [head, sessions];
    },

    requests() {
      if (!manage) return lockedPanel("Recent requests");
      const j = ui.journal;
      const st = j.stats || {};
      const statRows = (st.accounts || []).map((a) => h("tr", null,
        h("td", { class: "nowrap" }, h("strong", { text: a.account })),
        h("td", { class: "dim", text: a.provider }),
        h("td", { class: "num", text: String(a.attempts) }),
        h("td", { class: "num" + (a.errors ? " bad" : ""), text: a.errors + " (" + pct(a.error_rate || 0) + ")" }),
        h("td", { class: "num", text: ms(a.p50_ms) }),
        h("td", { class: "num", text: ms(a.p95_ms) })));
      const stats = h("div", { class: "panel" },
        h("h2", { text: "Accounts, last 24 hours" }),
        h("p", { class: "section-note", text: "Attempts per account; latency is attempt start to first byte (or failure)." }),
        statRows.length
          ? wideTable(
            h("thead", null, h("tr", null, ["Account", "Provider", "Attempts", "Errors", "p50", "p95"].map((t) => h("th", { text: t })))),
            h("tbody", null, statRows))
          : h("p", { class: "empty", text: j.stats ? "No requests in the last 24 hours." : j.error ? "—" : "Loading…" }));

      const rows = [];
      (j.requests || []).forEach((r) => {
        const open = !!j.open[r.id];
        rows.push(h("tr", { class: "clickable" + (open ? " open" : ""), tabindex: 0, "data-key": "request " + r.id, title: "Show the attempt chain",
          onclick: () => toggleRequest(r.id),
          onkeydown: (ev) => { if (ev.key === "Enter" || ev.key === " ") { ev.preventDefault(); toggleRequest(r.id); } } },
          h("td", { class: "nowrap dim", text: clock(r.time) }),
          h("td", { class: "mono" }, fit(r.model || r.path || "—")),
          h("td", null, outcomePill(r.outcome)),
          h("td", { class: "num", text: r.status == null ? "—" : String(r.status) }),
          h("td", { class: "nowrap", text: r.account || "—" }),
          h("td", { class: "num", text: String(r.attempts || 0) }),
          h("td", { class: "num", text: ms(r.ttfb_ms) }),
          h("td", { class: "num", text: ms(r.total_ms) }),
          h("td", { class: "dim" }, fit(r.reason || ""))));
        if (open) rows.push(h("tr", { class: "chain-row" }, h("td", { colspan: 9 }, chainView(j.details[r.id]))));
      });
      const list = h("div", { class: "panel" },
        h("h2", { text: "Recent requests" }),
        h("div", { class: "inline" },
          h("label", { class: "inline" },
            h("input", { type: "checkbox", checked: j.errorsOnly, onchange: (ev) => setErrorsOnly(ev.target.checked) }),
            "Errors only"),
          clientPicker(j),
          j.error ? h("span", { class: "msg err", text: j.error }) : null),
        rows.length
          ? wideTable(
            h("thead", null, h("tr", null, ["Time", "Model", "Outcome", "Status", "Account", "Attempts", "TTFB", "Total", "Reason"].map((t) => h("th", { text: t })))),
            h("tbody", null, rows))
          : h("p", { class: "empty", text: !j.requests ? (j.error ? "" : "Loading…") : j.client || j.errorsOnly ? "No requests match." : "No requests recorded." }));

      const s = st.storage || {};
      const kv = (k, v) => [h("dt", { text: k }), h("dd", null, v)];
      const storage = h("div", { class: "panel" },
        h("h2", { text: "Storage used" }),
        h("dl", { class: "kv" },
          kv("Database", bytes(s.db_bytes)),
          kv("Logs", bytes(s.logs_bytes)),
          kv("Journal", typeof st.journal_requests === "number" ? st.journal_requests + " requests" : "—")));
      return [list, stats, storage];
    },

    events() {
      if (!manage) return lockedPanel("Events");
      const j = ui.journal;
      const rows = (j.events || []).map((e) => h("tr", null,
        h("td", { class: "nowrap dim", text: clock(e.time) + " (" + rel(e.time) + ")" }),
        h("td", { class: "nowrap" }, h("strong", { text: e.account })),
        h("td", { class: "nowrap" }, e.from_state ? pill(e.from_state) : h("span", { class: "dim", text: "—" }), " → ", e.to_state ? pill(e.to_state) : "—"),
        h("td", null, fit(reasonText(e.reason) || ""))));
      return h("div", { class: "panel" },
        h("h2", { text: "Events" }),
        h("p", { class: "section-note", text: "Every account state change, newest first." }),
        j.error ? h("p", { class: "msg err", text: j.error }) : null,
        rows.length
          ? wideTable(
            h("thead", null, h("tr", null, ["When", "Account", "Change", "Reason"].map((t) => h("th", { text: t })))),
            h("tbody", null, rows))
          : h("p", { class: "empty", text: j.events ? "No events recorded." : j.error ? "" : "Loading…" }));
    },

    keys() {
      if (!manage) return lockedPanel("Client keys");
      const k = ui.keys;
      const draft = "keys:new";
      const top = h("div", { class: "panel" },
        h("h2", { text: "Client keys" }),
        h("p", { class: "section-note", text: "A client key lets Claude Code outside the fleet, in a CI job for example, send requests through this pool. Anthropic refuses requests from other programs. " +
          "It can only run requests: it cannot manage the pool or see accounts. A key is shown once, when it is added. Lost it? Remove it and add a new one." }),
        h("form", { class: "inline", onsubmit: (ev) => { ev.preventDefault(); addKey(); } },
          h("input", { placeholder: "name, e.g. ci-app", value: ui.drafts[draft] ?? "", "aria-label": "name of the new key",
            autocomplete: "off", spellcheck: "false", maxlength: 64, oninput: (ev) => { ui.drafts[draft] = ev.target.value; } }),
          h("button", { type: "submit", class: "small" }, "Add key"),
          msgEl(draft)),
        k.error ? h("p", { class: "msg err", text: k.error }) : null,
        keysUse(k.doc));
      const errs = (x) => (x.last_24h || {}).errors || 0;
      const used = (x) => x.last_used ? Date.parse(x.last_used) : 0;
      const list = ((k.doc && k.doc.keys) || []).slice()
        .sort((a, b) => (errs(b) > 0) - (errs(a) > 0) || weekUse(b) - weekUse(a) || used(b) - used(a) || a.name.localeCompare(b.name));
      const body = list.length ? h("div", { class: "cards" }, list.map(keyCard))
        : k.doc ? h("div", { class: "panel" }, h("p", { class: "empty", text: "No client keys. Add one for each place that uses the pool (one per repository), " +
          "so each can be watched and removed by itself." }))
        : k.error ? null : h("div", { class: "panel" }, h("p", { class: "empty", text: "Loading…" }));
      return [top, k.created ? createdKey(k.created) : null, body].filter(Boolean);
    },

    settings(d) {
      // Absent without a session (local paths are for the key holder); null = config unreadable.
      const profiles = d.profiles || [];
      const st = d.storage || {};
      const pk = "profiles";
      const prof = h("div", { class: "panel" },
        h("h2", { text: "Connected Claude Code profiles" }),
        profiles.length
          ? listTable(profiles.map((p) => h("tr", null,
              h("td", { class: "nowrap" }, h("strong", { text: p.id })),
              h("td", { class: "words mono dim" }, fit(p.settings_dir)),
              h("td", { class: "nowrap" }, manage
                ? h("button", { type: "button", class: "small ghost", onclick: () => profileAction("disconnect", [p.id]) }, "Disconnect")
                : null))))
          : h("p", { class: "empty", text: d.profiles === undefined ? "Not shown in the read-only view."
              : d.profiles === null ? "Profiles unavailable (config.toml could not be read)." : "No profiles connected." }),
        manage ? h("div", { class: "inline card-actions" },
          h("input", { placeholder: "profile id or settings dir", value: ui.drafts[pk] ?? "", "aria-label": "profile to connect",
            oninput: (ev) => { ui.drafts[pk] = ev.target.value; } }),
          h("button", { type: "button", class: "small", onclick: () => profileAction("connect", [ui.drafts[pk] || ""]) }, "Connect"),
          h("button", { type: "button", class: "small ghost", onclick: () => profileAction("connect", null) }, "Connect all found"),
          msgEl(pk)) : null);
      const kv = (k, v) => [h("dt", { text: k }), h("dd", null, v)];
      const about = h("div", { class: "panel" },
        h("h2", { text: "About" }),
        h("dl", { class: "kv" },
          kv("Version", d.version || "—"),
          kv("Session", manage ? "managing (session cookie)" : "read-only"),
          kv("Data dir", h("span", { class: "mono", text: st.home || "—" })),
          kv("Database", bytes(st.db_bytes)),
          kv("Logs", bytes(st.logs_bytes)),
          kv("Theme", h("span", null, document.documentElement.dataset.theme, " (", h("code", { text: THEME_KEY }), " in localStorage)"))));
      return [prof, about];
    },
  };

  // The Requests view's client filter: every key, and the one filtered by even if it is gone.
  function clientPicker(j) {
    const clients = ((ui.keys.doc && ui.keys.doc.keys) || []).map((k) => k.client);
    if (j.client && !clients.includes(j.client)) clients.push(j.client);
    if (!clients.length) return null;
    return h("select", { "aria-label": "Client", onchange: (ev) => setClient(ev.target.value) },
      h("option", { value: "", selected: !j.client, text: "All clients" }),
      clients.map((c) => h("option", { value: c, selected: j.client === c, text: c })));
  }

  // A share of one subscription's week, from an estimate in subscriptions. `pooltime keys list`
  // rounds the same way (`sub_pct` in src/cli/keys.rs).
  function subPct(est) {
    const p = est * 100;
    if (p < 0.005) return "<0.01%";
    const scale = p >= 10 ? 1 : p >= 1 ? 10 : 100;
    return Math.round(p * scale) / scale + "%";
  }

  const estOf = (w) => w && w.requests && typeof w.est_subs === "number" ? w.est_subs : null;
  // For sorting: unknown after every number, nothing used last.
  const weekUse = (k) => estOf(k.last_7d) ?? ((k.last_7d || {}).requests ? -1 : -2);
  const DAY_MS = 24 * 3600 * 1000;
  const keyAge = (k) => now() - Date.parse(k.created_at);

  // What all keys used of the pool this week, and what the estimate is. Nothing from a pool that
  // does not estimate it yet.
  function keysUse(doc) {
    const pool = doc && doc.pool;
    const active = ((doc && doc.keys) || []).filter((k) => (k.last_7d || {}).requests);
    if (!pool || !active.length) return null;
    const ests = active.map((k) => estOf(k.last_7d)).filter((e) => e !== null);
    const unknown = active.length - ests.length;
    const whole = (pool.last_7d || {}).est_subs;
    const parts = [];
    if (ests.length && active.length > 1) {
      parts.push("all keys together used about " + subPct(ests.reduce((t, e) => t + e, 0)) + " of one subscription's week" +
        (unknown ? " (without " + unknown + " whose use is unknown)" : "") + ".");
    }
    if (typeof whole === "number") {
      parts.push((parts.length ? "The" : "the") + " whole pool used " + whole.toFixed(2) + " of its " + pool.accounts +
        (pool.accounts === 1 ? " subscription." : " subscriptions."));
    }
    if (!parts.length) return null;
    const cut = active.some(cutShort) ? " No request from before " + clock(ui.keys.doc.recorded_since) + " is recorded, so keys count from then." : "";
    return [h("p", { class: "keysum", text: "Last 7 days: " + parts.join(" ") + cut }),
      h("p", { class: "section-note last", text: "Subscription use is an estimate: what each account used of its weekly allowance, " +
        "split between the requests it served by their tokens. 100% is all one subscription may use in a week." })];
  }

  // How far back the recorded requests go: past everything when the pool doesn't say.
  const recorded = () => {
    const at = Date.parse((ui.keys.doc || {}).recorded_since);
    return Number.isNaN(at) ? Infinity : now() - at;
  };

  function spanOf(ms) {
    const [n, unit] = ms >= 2 * DAY_MS ? [Math.floor(ms / DAY_MS), "day"] : [Math.max(1, Math.floor(ms / 3600000)), "hour"];
    return n === 1 ? unit : n + " " + unit + "s";
  }

  // Whether the requests recorded begin within the 7 days and after the key was made. A day is let
  // pass: a new pool's first request comes a little after its first key.
  const cutShort = (k) => recorded() < 7 * DAY_MS && recorded() < keyAge(k) - DAY_MS;

  // The time a key's 7 days cover: the numbers of a younger key, or of a shorter record, are never
  // scaled up.
  function keySpan(k) {
    if (cutShort(k)) return "since " + clock(ui.keys.doc.recorded_since) + ", nothing older is recorded";
    return keyAge(k) < 7 * DAY_MS ? "its first " + spanOf(keyAge(k)) : "last 7 days";
  }

  function keyUse(k) {
    const w = k.last_7d || {};
    if (!w.requests || w.est_subs === undefined) return null;
    if (w.est_subs === null) {
      return h("div", { class: "keyuse" }, h("p", { class: "dim",
        text: "Subscription use unknown: the accounts' usage was not measured in this time." }));
    }
    const n = w.sessions || 0;
    return h("div", { class: "keyuse" },
      h("div", null, h("span", { class: "big", text: subPct(w.est_subs) }), " of one subscription's week"),
      h("div", { class: "dim small", text: keySpan(k) + (n ? " · " + num(n) + (n === 1 ? " session"
        : " sessions, about " + subPct(w.est_subs / n) + " each") : "") }));
  }

  function keyCard(k) {
    const kv = (t, v) => [h("dt", { text: t }), h("dd", null, v)];
    const day = k.last_24h || {};
    const week = k.last_7d || {};
    const month = estOf(k.last_30d);
    const weeks = Math.min(keyAge(k), recorded(), 30 * DAY_MS) / (7 * DAY_MS);
    const recent = k.last_used && now() - Date.parse(k.last_used) < DAY_MS;
    const state = day.errors ? ["erroring", day.errors + (day.errors === 1 ? " error" : " errors")]
      : recent ? ["ready", "in use"]
      : ["badge", k.last_used ? "idle" : "never used"];
    const totals = (w, link) => !w.requests ? "—" : [
      num(w.requests) + (w.requests === 1 ? " request" : " requests") + " · " + compact(w.tokens) + " tokens",
      w.errors ? h("div", { class: "bad-text" }, num(w.errors) + (w.errors === 1 ? " error" : " errors"),
        link ? [" · ", h("a", { href: "#requests", onclick: () => setClient(k.client, true) }, "show")] : null) : null];
    const asking = ui.keys.confirm === k.name;
    const ask = (name) => { ui.keys.confirm = name; delete ui.msgs["keys:" + k.name]; paintView(); };
    return h("div", { class: "card" + (day.errors ? " sev-erroring" : recent ? " sev-ready" : "") },
      h("div", { class: "card-head" }, h("h3", { text: k.name }), h("span", { class: "pill " + state[0], text: state[1] })),
      keyUse(k),
      h("dl", { class: "kv" },
        kv("Last used", k.last_used ? rel(k.last_used) + " (" + clock(k.last_used) + ")" : "never"),
        kv("24 hours", totals(day, true)),
        kv("7 days", totals(week, false)),
        month !== null && weeks >= 2 ? kv("30 days", subPct(month / weeks) + " a week on average") : null,
        kv("Created", rel(k.created_at) + " (" + clock(k.created_at) + ")")),
      // Not on a key just made: nothing had time to use it.
      k.last_used || now() - Date.parse(k.created_at) < 600000 ? null : h("p", { class: "dim small", text: "If the client already ran, check its base URL and that its secret holds the whole key." }),
      asking ? h("p", { class: "bad-text", text: "Remove " + k.name + "? " + (k.last_used
        ? "It was last used " + rel(k.last_used) + ". Whatever uses it stops working at once, and this cannot be undone."
        : "No use of it is recorded. This cannot be undone.") }) : null,
      h("div", { class: "card-actions" },
        asking
          ? [h("button", { type: "button", class: "small danger", onclick: () => removeKey(k) }, "Remove key"),
             h("button", { type: "button", class: "small ghost", onclick: () => ask(null) }, "Cancel")]
          : h("button", { type: "button", class: "small ghost", onclick: () => ask(k.name) }, "Remove"),
        msgEl("keys:" + k.name)));
  }

  // The key just added: the one time it can be copied. It sits in a read-only field, which holds
  // repaints off while focused, so selecting it by hand works too.
  function createdKey(c) {
    const copied = ui.keys.copied;
    // Copied by hand counts too; no repaint, which would lose the selection.
    const field = (label, value, oncopy) => h("input", { class: "mono grow", readonly: true, value, "aria-label": label,
      onfocus: (ev) => ev.target.select(), oncopy });
    const keyField = field("the new key", c.key, () => { ui.keys.copied = true; });
    const urlField = c.base_url ? field("base URL", c.base_url, () => {}) : null;
    return h("div", { class: "panel" },
      h("h2", { text: "Copy the key for " + c.name + " now" }),
      h("p", { class: "warn-text", text: "It is shown only this once: pooltime keeps a hash, not the key." }),
      h("div", { class: "inline" }, h("label", { class: "field", text: "Key" }), keyField,
        h("button", { type: "button", class: "small", onclick: async () => {
          if (await copyFrom(keyField, "keys:copy")) { ui.keys.copied = true; paintView(); }
        } }, "Copy key"), msgEl("keys:copy")),
      h("div", { class: "inline" }, h("label", { class: "field", text: "Base URL" }),
        urlField || h("span", { class: "dim grow" }, "Not known: this pool has no public address with a trusted certificate, so a client outside its network can't reach it yet (see ",
          h("code", { text: "pooltime server join-url" }), "). Once it has one, it is ", h("code", { text: "https://<fleet server>/fleet/v1/inference" }), "."),
        urlField ? h("button", { type: "button", class: "small ghost", onclick: async () => { if (await copyFrom(urlField, "keys:copyurl")) paintView(); } }, "Copy") : null,
        msgEl("keys:copyurl")),
      h("p", { class: "section-note" }, "Give the client both: ", h("code", { text: "ANTHROPIC_BASE_URL" }), " (the base URL) and ",
        h("code", { text: "ANTHROPIC_API_KEY" }), " (the key). In GitHub Actions, save the key as a secret and pass it to claude-code-action as ",
        h("code", { text: "anthropic_api_key" }), "."),
      h("div", { class: "card-actions" },
        h("button", { type: "button", class: copied ? "small" : "small ghost",
          onclick: () => { ui.keys.created = null; ui.keys.copied = false; paintView(); } }, copied ? "Done" : "Hide without copying")));
  }

  function statusDetail(a) {
    const bits = [];
    const r = a.status === "expiring" ? null : reasonText(a.reason);
    if (r) bits.push(r);
    if (a.until && (a.status === "rate_limited" || a.status === "access_denied")) {
      bits.push("until " + clock(a.until) + " (" + rel(a.until) + ")");
    }
    if (a.status === "erroring" && a.count) bits.push(a.count + (a.count === 1 ? " failure" : " failures") + " in 15 min");
    if (loginExpiringSoon(a) && a.refresh_expires_at) bits.push(expiryCountdown(a.refresh_expires_at));
    return bits.join(" · ");
  }

  // "2 of 7 accounts ready · 3 in flight · 4 active sessions · 1 usage check failing"
  function heroSub(accts, pool, n) {
    const sum = (k) => accts.reduce((t, a) => t + (a[k] || 0), 0);
    const warned = accts.filter(usageWarning).length;
    return [(pool.available ?? 0) + " of " + n + (n === 1 ? " account" : " accounts") + " ready",
      sum("in_flight") + " in flight",
      sum("sessions") + (sum("sessions") === 1 ? " active session" : " active sessions"),
      warned ? warned + (warned === 1 ? " usage check failing" : " usage checks failing") : null,
    ].filter(Boolean).join(" · ");
  }
  function usageCheckText(a) {
    const c = a.usage_check;
    if (!c) return "usage not checked yet";
    return c.ok ? "usage checked " + rel(c.at) : "usage check failed (" + (c.error || "error") + ", " + rel(c.at) + ")";
  }
  // "anthropic · max" (plan when known).
  function planText(a) {
    return [a.provider, a.plan].filter(Boolean).join(" · ");
  }
  // Routing knobs off their defaults, as chips: "P10", "×5 until 00:00".
  function routingChips(a) {
    const chips = [];
    if (typeof a.priority === "number" && a.priority !== 100) chips.push(h("span", { class: "chip", title: "priority (lower is preferred)", text: "P" + a.priority }));
    if (a.weight_override) chips.push(h("span", { class: "chip", title: "temporary weight, base " + a.weight, text: "×" + a.weight_override.weight + " until " + clock(a.weight_override.until) }));
    else if (typeof a.weight === "number" && a.weight !== 1) chips.push(h("span", { class: "chip", title: "routing weight", text: "×" + a.weight }));
    return chips;
  }
  // Reset text for a window: "resets 09:00 (in 4d 21h)", flagged when estimated or rolled forward.
  function resetText(w, short) {
    const r = nextReset(w, now());
    if (!r) return w && w.reset ? "reset passed, next not reported" : "reset not reported";
    const when = short ? rel(new Date(r.at).toISOString()) : clock(r.at) + " (" + rel(new Date(r.at).toISOString()) + ")";
    return "resets " + when + (r.assumed ? ", assumed (awaiting usage check)" : w.reset_estimated ? ", estimated" : "");
  }

  function usedText(w) { return pct(w.utilization) + " used · " + resetText(w, true); }

  // One row of the Overview accounts table.
  function accountRow(a) {
    const used5 = unusable(a) ? null : fiveHourUsed(a), used7 = unusable(a) ? null : sevenDayUsed(a);
    const w5 = accountWindow(a, "5h"), w7 = accountWindow(a, "7d");
    const r7 = nextReset(w7, now());
    const meter = (used, w) => h("div", { class: "meter" }, bar(used),
      h("span", { class: "dim", text: used === null ? "—" : pct(used) + " used" + (w ? " · " + resetText(w, true) : "") }));
    const busy = (a.in_flight || 0) + (a.sessions || 0);
    return h("tr", { class: "sev-" + a.status },
      h("td", null,
        h("div", { class: "nowrap" }, h("strong", { text: a.id })),
        h("div", { class: "meta" }, h("span", { class: "dim", text: planText(a) }), routingChips(a),
          usageWarning(a) ? h("span", { class: "chip warn", title: usageCheckText(a), text: "usage check failed" }) : null)),
      h("td", null, pill(a.status),
        loginExpiringSoon(a) && a.status !== "expiring" ? [" ", h("span", { class: "pill badge warn", text: "expiring" })] : null,
        h("div", { class: "dim small nowrap", text: a.status_since ? "for " + dur(now() - Date.parse(a.status_since)) : "" })),
      h("td", { class: "metercell" }, isDead(a) ? h("span", { class: "dim", text: "—" }) : meter(used5, w5)),
      h("td", { class: "metercell" }, isDead(a) ? h("span", { class: "dim", text: "—" }) : meter(used7, null)),
      h("td", { class: "num" }, used7 === null || !r7
        ? h("span", { class: "dim", text: "—" })
        : [h("div", { text: clock(r7.at) }),
           h("div", { class: "dim small", text: rel(new Date(r7.at).toISOString()) + (r7.assumed ? " (assumed)" : w7.reset_estimated ? " (estimated)" : "") })]),
      h("td", { class: "num" + (busy ? "" : " dim"), text: (a.in_flight || 0) + " in flight · " + (a.sessions || 0) + (a.sessions === 1 ? " session" : " sessions") }));
  }

  function accountCard(a) {
    const dead = isDead(a);
    const kv = (k, v, cls) => [h("dt", { text: k }), h("dd", { class: cls || null }, v)];
    let expiry = "—";
    let expiryCls = null;
    if (a.refresh_expires_at) {
      const left = Date.parse(a.refresh_expires_at) - now();
      expiry = (left > 0 ? "expires " : "expired ") + rel(a.refresh_expires_at) + " (" + clock(a.refresh_expires_at) + ")";
      expiryCls = left <= 0 ? "bad-text" : left < expiryWarnMs() ? "warn-text" : null;
    }
    // The access token refreshes by itself; shown for completeness (never for a dead account).
    const token = dead || !a.expires_at ? null
      : Date.parse(a.expires_at) > now() ? "expires " + rel(a.expires_at) + " (refreshes by itself)" : "expired, refreshes on next use";
    const ov = a.weight_override;
    const routingText = "priority " + a.priority + " · weight " + a.effective_weight +
      (ov ? " (override until " + clock(ov.until) + ", base " + a.weight + ")" : "");
    const c = a.counters || {};
    const win = c.window || {};
    const life = c.lifetime || {};
    const since = c.window_started_at ? " since " + clock(c.window_started_at) : "";
    const requests = c.window
      ? num(win.requests) + since + (win.errors ? " (" + num(win.errors) + " failed)" : "") + " · " + num(life.requests) + " all time"
      : null;
    // Codex counts cached tokens in its input, Anthropic beside it: "in" is without them here.
    const input = a.provider === "openai" ? Math.max(0, (win.input_tokens || 0) - (win.cache_read || 0)) : win.input_tokens;
    const tokens = c.window && (win.input_tokens || win.output_tokens || win.cache_read || win.cache_write)
      ? compact(input) + " in · " + compact(win.output_tokens) + " out · " + compact(win.cache_read) + " cache read · " + compact(win.cache_write) + " cache write" + since
      : null;
    const used7 = unusable(a) ? null : sevenDayUsed(a);
    const w7 = accountWindow(a, "7d");
    const week = used7 === null ? "—" : pct(used7) + " used" + (w7 ? " · " + resetText(w7) : "");
    const wins = unusable(a) ? [] : windowsOf(a);
    const windows = !wins.length
      ? h("p", { class: "dim usage-none", text: dead ? "— (no usage shown while logged out)"
          : unusable(a) ? "— (no usage shown while it cannot be used)" : "—" })
      // Words too long for the room beside a bar go under it, in the whole card: its bars stay comparable.
      : h("div", { class: "windows" + (wins.some((w) => usedText(w).length > 40) ? " under" : "") }, wins.map((w) => [
          h("span", { class: "label", text: windowLabel(w.key, w.model) }),
          h("div", { class: "fill" }, bar(w.utilization)),
          h("span", { class: "val", text: usedText(w) }),
        ]));
    const fresh = [
      a.usage_updated_at ? "snapshot " + rel(a.usage_updated_at) : null,
      a.unified_status ? "status " + a.unified_status : null,
    ].filter(Boolean).join(" · ");
    const check = a.usage_check;
    return h("div", { class: "card sev-" + a.status },
      h("div", { class: "card-head" },
        h("h3", { text: a.id }),
        h("span", { class: "pill badge", text: a.provider }),
        a.plan ? h("span", { class: "pill badge", title: "subscription plan", text: a.plan }) : null,
        pill(a.status),
        loginExpiringSoon(a) && a.status !== "expiring" ? h("span", { class: "pill badge warn", text: "expiring" }) : null),
      a.identity && a.identity.email ? h("div", { class: "email", text: a.identity.email }) : null,
      h("dl", { class: "kv" },
        kv("Since", a.status_since ? rel(a.status_since) + " (" + clock(a.status_since) + ")" : "—"),
        kv("Why", a.status === "expiring" || a.status === "erroring"
          ? statusDetail(a)
          : reasonText(a.reason) || (a.status === "ready" ? "usable" : "—")),
        a.until && a.status !== "expiring" ? kv("Until", clock(a.until) + " (" + rel(a.until) + ")") : null,
        dead && !manage ? kv("Fix", h("span", null, h("code", { text: "pooltime accounts login " + a.id }),
          " — or run ", h("code", { text: "pooltime unlock" }), " and enter the code at the top to sign in from this page")) : null,
        kv("7-day", week),
        kv("Login", expiry, expiryCls),
        token ? kv("Token", token) : null,
        a.tier ? kv("Rate tier", h("span", { class: "mono", text: a.tier })) : null,
        kv("Routing", routingText),
        kv("Activity", a.in_flight + " in flight · " + a.sessions + (a.sessions === 1 ? " session" : " sessions")),
        kv("Last used", a.last_used_at ? rel(a.last_used_at) + " (" + clock(a.last_used_at) + ")" : "—"),
        requests ? kv("Requests", requests) : null,
        tokens ? kv("Tokens", tokens) : null,
        a.last_error ? kv("Last error", reasonText(a.last_error.reason) + " · " + rel(a.last_error.at)) : null),
      h("div", { class: "usage" },
        h("div", { class: "usage-title" }, "Usage",
          check || fresh ? h("span", { class: "usage-fresh" + (check && !check.ok ? " warn-text" : ""),
            text: [check ? usageCheckText(a) : null, fresh || null].filter(Boolean).join(" · ") }) : null),
        windows),
      manage ? h("div", { class: "card-actions" },
        h("button", { type: "button", class: dead ? "small" : "small ghost", onclick: () => relogin.start([a.id]) }, "Re-login"),
        a.status === "billing" ? h("button", { type: "button", class: "small ghost", onclick: () => recheck(a.id) }, "Recheck billing") : null,
        msgEl("acct:" + a.id)) : null);
  }

  // ---- per-form messages ----
  function msgEl(key) {
    const m = ui.msgs[key];
    return h("span", { class: "msg row-msg" + (m ? (m.ok ? " ok" : " err") : ""), text: m ? m.text : "" });
  }
  function setMsg(key, ok, text, lasts) {
    const msg = ui.msgs[key] = { ok, text };
    if (ok || lasts) setTimeout(() => { if (ui.msgs[key] === msg) { delete ui.msgs[key]; render(); } }, lasts || 4000);
  }
  // `say` reads the answer where it can be one that saved nothing: [done, text, how long it shows].
  async function mutate(key, method, path, body, say) {
    try {
      const out = await api(method, path, body);
      setMsg(key, ...(say ? say(out) : [true, "Saved"]));
      await refresh();
      return out;
    } catch (e) {
      setMsg(key, false, e.message);
      render();
      return null;
    }
  }
  async function refresh() {
    try {
      await loadStatus();
    } catch (_) { /* the poll loop reports it */ }
    if (document.activeElement && document.activeElement.blur) document.activeElement.blur();
    render();
  }

  // ---- mutations ----
  async function saveRouting(a, explicit) {
    const key = "routing:" + a.id;
    let body = explicit;
    if (!body) {
      const dr = ui.drafts[key] || {};
      body = {};
      if (dr.priority !== undefined && dr.priority !== "") body.priority = Number(dr.priority);
      if (dr.weight !== undefined && dr.weight !== "") body.weight = Number(dr.weight);
      if (dr.until) {
        const t = new Date(dr.until);
        if (isNaN(t.getTime())) { setMsg(key, false, "until is not a valid time"); render(); return; }
        body.until = t.toISOString();
        if (body.weight === undefined) body.weight = Number(a.weight);
      }
      if (!Object.keys(body).length) { setMsg(key, false, "nothing changed"); render(); return; }
    }
    const out = await mutate(key, "POST", "/api/v1/accounts/" + encodeURIComponent(a.id) + "/routing", body);
    if (out) delete ui.drafts[key];
    render();
  }
  async function saveTuning() {
    const dr = ui.drafts.tuning || {};
    const body = {};
    for (const k of Object.keys(dr)) if (dr[k] !== "") body[k] = Number(dr[k]);
    if (!Object.keys(body).length) { setMsg("tuning", false, "nothing changed"); render(); return; }
    if (await mutate("tuning", "POST", "/api/v1/tuning", body)) delete ui.drafts.tuning;
    render();
  }
  async function saveMapping(row, to, key) {
    const m = { from: String(row.from || "").trim(), to: String(to || "").trim() };
    if (row.effort) m.effort = row.effort;
    if (!m.from || !m.to) { setMsg(key, false, "from and to are required"); render(); return; }
    if (await mutate(key, "POST", "/api/v1/mappings", { mappings: [m] })) delete ui.drafts[key];
    render();
  }
  async function setMappingEnabled(on) {
    const key = "map:enabled";
    ui.drafts[key] = on; // shown until the pool has answered
    await mutate(key, "POST", "/api/v1/mappings", { enabled: on });
    if (ui.drafts[key] === on) delete ui.drafts[key]; // else pressed again meanwhile
    render();
  }
  function profilesSaid(out) {
    const not = ((out && out.profiles) || []).filter((p) => p.outcome === "gave_up").map((p) => p.id);
    return not.length
      ? [false, "Not all was written for " + not.join(", ") + ": Claude Code kept changing its settings. Try again."]
      : [true, "Saved"];
  }
  async function profileAction(kind, names) {
    const body = names === null ? { all: true } : { profiles: names.filter((n) => n.trim()) };
    if (body.profiles && !body.profiles.length) { setMsg("profiles", false, "enter a profile id or directory"); render(); return; }
    const out = await mutate("profiles", "POST", "/api/v1/profiles/" + kind, body, profilesSaid);
    if (out && profilesSaid(out)[0]) delete ui.drafts.profiles;
    render();
  }
  async function copyFrom(input, msg) {
    let done = false;
    try {
      await navigator.clipboard.writeText(input.value);
      done = true;
    } catch (_) {
      input.focus();
      input.select();
      try { done = document.execCommand("copy"); } catch (_) { /* said below */ }
      if (done) input.blur();
    }
    // Not copied: it stays selected (no repaint), to copy by hand.
    if (done) setMsg(msg, true, "Copied");
    else {
      const said = input.parentElement.querySelector(".msg");
      if (said) { said.textContent = "Could not copy: it is selected, copy it by hand"; said.className = "msg err"; }
    }
    return done;
  }
  async function addKey() {
    const at = "keys:new";
    const name = (ui.drafts[at] || "").trim();
    const refuse = (text) => { setMsg(at, false, text); paintView(); };
    if (!name) return refuse("enter a name");
    if (!/^[A-Za-z0-9._-]{1,64}$/.test(name)) return refuse("Use 1 to 64 letters, digits, - _ or .");
    if (ui.keys.created && !ui.keys.copied) return refuse("Copy the key for " + ui.keys.created.name + " first, or hide it");
    if (ui.keys.adding) return;
    ui.keys.adding = true;
    try {
      const made = await api("POST", "/api/v1/keys", { name });
      ui.keys.created = made;
      ui.keys.copied = false;
      delete ui.drafts[at];
      delete ui.msgs[at];
    } catch (e) {
      return refuse(e.status === 409 ? "A key named " + name + " exists. Pick another name, or remove it first." : e.message);
    } finally {
      ui.keys.adding = false;
    }
    await loadKeys(true);
    await refresh();
  }
  async function removeKey(k) {
    try {
      await api("DELETE", "/api/v1/keys/" + encodeURIComponent(k.name));
    } catch (e) {
      // Gone already: removed elsewhere, which is what was asked for.
      if (e.status !== 404) { setMsg("keys:" + k.name, false, e.message); render(); return; }
    }
    ui.keys.confirm = null;
    if (ui.keys.created && ui.keys.created.name === k.name) ui.keys.created = null;
    setMsg("keys:new", true, "Removed " + k.name + ". Its past requests stay in Requests as " + k.client + ".");
    await loadKeys(true);
    await refresh();
  }
  function recheckSaid(out) {
    if (!out) return [true, "Checked"];
    if (out.status === "billing") return [false, "Checked: still a billing problem", 15000];
    // The pool lifts the block before it asks; only the answer to that says whether billing is fine.
    const why = out.refresh && out.refresh !== "ok" ? out.refresh : out.poll;
    if (!why || why === "ok") return [true, "Checked"];
    return why === "not_supported" ? [true, "Billing block lifted; not checked (usage checks are off)", 15000]
      : [false, "Billing block lifted, but its usage could not be read (" + why + ")", 15000];
  }
  function recheck(id) { mutate("acct:" + id, "POST", "/api/v1/accounts/" + encodeURIComponent(id) + "/recheck", {}, recheckSaid); }

  // ---- re-login flow ------------------------------------------------------------------------
  // POST /accounts/{id}/login -> open authorize_url in a new tab -> poll GET /signin/{id} until
  // it settles: saved | mismatch (retry) | needs_binding (confirm -> POST /bind) | failed.
  // The code#state paste box (POST /signin/{id}/code) covers a browser on another machine.
  const relogin = {
    queue: [],
    index: 0,
    signin: null,
    timer: null,
    run: 0, // counts sign-ins begun and the dialog's closing: a late answer to an older one is dropped
    busy: false, // a code or a confirmation is on its way: a second press would be refused

    start(ids) {
      this.queue = ids.slice();
      this.index = 0;
      const d = $("relogin");
      if (!d.open) d.showModal();
      this.begin();
    },

    current() { return this.queue[this.index]; },

    hasMore() { return this.index + 1 < this.queue.length; },

    show(opts) {
      $("relogin-title").textContent = "Re-login: " + this.current();
      $("relogin-step").textContent = this.queue.length > 1 ? "Account " + (this.index + 1) + " of " + this.queue.length : "";
      $("relogin-status").textContent = opts.status || "";
      $("relogin-status").className = "status-line" + (opts.err ? " bad-text" : "");
      $("relogin-link-row").hidden = !opts.link;
      if (opts.link) $("relogin-link").href = opts.link;
      $("relogin-code").hidden = !opts.code;
      $("relogin-bind").hidden = !opts.bind;
      $("relogin-retry").hidden = !opts.retry;
      // Every settled-but-unsaved state (retry offered) can also skip ahead while accounts remain.
      $("relogin-next").hidden = !((opts.next || opts.retry) && this.hasMore());
    },

    async begin() {
      clearTimeout(this.timer);
      this.signin = null;
      this.busy = false;
      const run = ++this.run;
      const id = this.current();
      // Open the tab now, inside the click, so popup blockers allow it; navigate it once the
      // URL is known. The opener link is cut so the sign-in page cannot script this tab.
      let tab = null;
      try { tab = window.open("about:blank", "_blank"); if (tab) tab.opener = null; } catch (_) { tab = null; }
      this.show({ status: "Starting sign-in…" });
      try {
        const out = await api("POST", "/api/v1/accounts/" + encodeURIComponent(id) + "/login", { mode: "callback" });
        if (run !== this.run) { if (tab) tab.close(); return; }
        this.signin = out.signin_id;
        if (tab) tab.location.href = out.authorize_url;
        this.show({ status: "Waiting for you to sign in in the new tab…", link: out.authorize_url, code: true });
        this.timer = setTimeout(() => this.check(), SIGNIN_POLL_MS);
      } catch (e) {
        if (tab) tab.close();
        if (run !== this.run) return;
        this.show({ status: "Could not start sign-in: " + e.message, err: true, retry: true });
      }
    },

    async check() {
      const sid = this.signin;
      if (!sid || !$("relogin").open) return;
      let v;
      try {
        v = await api("GET", "/api/v1/signin/" + encodeURIComponent(sid));
      } catch (e) {
        if (sid !== this.signin) return;
        if (e.status === 404) { this.show({ status: "The sign-in expired.", err: true, retry: true }); return; }
        this.timer = setTimeout(() => this.check(), SIGNIN_POLL_MS);
        return;
      }
      if (sid !== this.signin) return;
      const who = (i) => (i && i.email) || "an account without an email on file";
      switch (v.status) {
        case "pending":
          this.timer = setTimeout(() => this.check(), SIGNIN_POLL_MS);
          return;
        case "saved":
          this.done("Signed in as " + who(v.identity) + ". Saved.");
          return;
        case "needs_binding":
          this.show({ status: "Signed in as " + who(v.got) + ". This account has no identity on file yet: bind it to " + who(v.got) + "?", bind: true, retry: true });
          return;
        case "mismatch":
          this.show({ status: v.message || ("Signed in as " + who(v.got) + ", expected " + who(v.expected) + ". Nothing was saved."), err: true, retry: true });
          return;
        default:
          this.show({ status: "Sign-in failed: " + (v.message || v.status), err: true, retry: true });
      }
    },

    done(text) {
      this.show({ status: text, next: true });
      refresh();
    },

    async bind() {
      if (!this.signin || this.busy) return;
      const run = this.run;
      this.busy = true;
      try {
        const out = await api("POST", "/api/v1/signin/" + encodeURIComponent(this.signin) + "/bind", {});
        if (run !== this.run) { refresh(); return; }
        this.done("Bound to " + ((out.identity && out.identity.email) || "this sign-in") + ". Saved.");
      } catch (e) {
        if (run === this.run) this.show({ status: "Could not bind: " + e.message, err: true, retry: true });
      } finally {
        if (run === this.run) this.busy = false;
      }
    },

    async submitCode(code) {
      if (!this.signin || this.busy || !code.trim()) return;
      const run = this.run;
      this.busy = true;
      try {
        await api("POST", "/api/v1/signin/" + encodeURIComponent(this.signin) + "/code", { code: code.trim() });
        if (run !== this.run) return;
        $("relogin-code-input").value = "";
        this.show({ status: "Code accepted, finishing…" });
        clearTimeout(this.timer);
        this.timer = setTimeout(() => this.check(), 300);
      } catch (e) {
        if (run !== this.run) return;
        $("relogin-status").textContent = "Code rejected: " + e.message;
        $("relogin-status").className = "status-line bad-text";
      } finally {
        if (run === this.run) this.busy = false;
      }
    },

    close() {
      clearTimeout(this.timer);
      this.signin = null;
      this.run++;
      const d = $("relogin");
      if (d.open) d.close();
    },
  };

  // ---- wiring -------------------------------------------------------------------------------
  function route() {
    const v = (location.hash || "").replace(/^#/, "");
    ui.view = VIEWS[v] ? v : "overview";
    render();
    loadJournal().then(render);
    loadRouting().then(render);
    loadUsage().then(render);
    loadKeys().then(render);
  }

  function init() {
    manage = document.body.dataset.mode === "manage";
    // A key that was not accepted (or any leftover query) never stays in the address bar.
    if (location.search) history.replaceState(null, "", location.pathname + location.hash);

    $("theme").addEventListener("click", () => {
      const next = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
      applyTheme(next);
      try { localStorage.setItem(THEME_KEY, next); } catch (_) { /* private mode */ }
      render();
    });
    $("key-form").addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const k = $("key-input").value.trim();
      if (!k) return;
      try {
        // A short one-time code from `pooltime unlock`, or the 64-hex management key itself.
        await api("POST", "/api/v1/session", k.length <= 16 ? { code: k } : { k });
        location.reload();
      } catch (e) {
        $("key-msg").textContent = e.message;
        $("key-msg").className = "msg err";
      } finally {
        $("key-input").value = "";
      }
    });
    $("relogin-close").addEventListener("click", () => relogin.close());
    $("relogin").addEventListener("close", () => relogin.close());
    $("relogin-retry").addEventListener("click", () => relogin.begin());
    $("relogin-bind").addEventListener("click", () => relogin.bind());
    $("relogin-next").addEventListener("click", () => { relogin.index++; relogin.begin(); });
    $("relogin-code").addEventListener("submit", (ev) => { ev.preventDefault(); relogin.submitCode($("relogin-code-input").value); });
    // A key that was not copied is lost with the page.
    window.addEventListener("beforeunload", (ev) => {
      if (ui.keys.created && !ui.keys.copied) { ev.preventDefault(); ev.returnValue = ""; }
    });
    window.addEventListener("hashchange", route);
    route();
    poll();
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init);
  else init();
})();
