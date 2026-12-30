-- `fleet.db` as pooltime 1.82.0 makes it, with the old Assistant's tables (the schema of a database
-- that version made, and one made-up row in each table).

CREATE TABLE assistant_activity (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 at INTEGER NOT NULL,
                 profile TEXT NOT NULL,
                 session_id TEXT,
                 project TEXT,
                 kind TEXT NOT NULL,
                 text TEXT NOT NULL,
                 item_id INTEGER,
                 by_owner INTEGER NOT NULL,
                 text_stored INTEGER NOT NULL
             );
CREATE TABLE assistant_answers (
                 session_id TEXT NOT NULL,
                 item TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 lines TEXT NOT NULL,
                 shown INTEGER
             );
CREATE TABLE assistant_delivered (
                 session_id TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 line TEXT NOT NULL
             );
CREATE TABLE assistant_driving (
                 session_id TEXT PRIMARY KEY
             );
CREATE TABLE assistant_items (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 profile TEXT NOT NULL,
                 text_stored INTEGER NOT NULL,
                 session_id TEXT NOT NULL,
                 machine TEXT NOT NULL,
                 project TEXT NOT NULL,
                 name TEXT,
                 level TEXT NOT NULL,
                 care TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 stall TEXT NOT NULL,
                 question TEXT,
                 steps TEXT,
                 suggested_answers TEXT,
                 reply TEXT,
                 reason TEXT,
                 precedent TEXT,
                 confidence TEXT,
                 always_ask INTEGER NOT NULL,
                 decision_key TEXT,
                 fingerprint TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 resolved_at INTEGER,
                 resolution TEXT,
                 owner_text TEXT,
                 outcome TEXT
             , safe_would_send INTEGER, owner_always_ask INTEGER, to_check INTEGER NOT NULL DEFAULT 0, wrong_note TEXT, brief TEXT, judged_at INTEGER, ask TEXT, looks TEXT, question_at INTEGER, in_text INTEGER NOT NULL DEFAULT 0, unread TEXT, place TEXT, asked TEXT, queued INTEGER NOT NULL DEFAULT 0, answers TEXT, since TEXT, answered TEXT, later TEXT, looked_at INTEGER, job_seen_at INTEGER);
CREATE TABLE assistant_kv (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
CREATE TABLE assistant_project_summaries (
                 profile TEXT NOT NULL,
                 project TEXT NOT NULL,
                 overall TEXT,
                 moving TEXT,
                 at INTEGER NOT NULL,
                 facts TEXT,
                 PRIMARY KEY (profile, project)
             );
CREATE TABLE assistant_seen (
                 fingerprint TEXT PRIMARY KEY,
                 at INTEGER NOT NULL
             );
CREATE TABLE assistant_settings (
                 scope TEXT NOT NULL,
                 profile TEXT NOT NULL,
                 key TEXT NOT NULL,
                 level TEXT,
                 care TEXT,
                 set_at INTEGER NOT NULL,
                 PRIMARY KEY (scope, profile, key)
             );
CREATE TABLE assistant_summary_tries (
                 profile TEXT NOT NULL,
                 project TEXT NOT NULL,
                 not_before INTEGER NOT NULL,
                 fails INTEGER NOT NULL,
                 day TEXT NOT NULL,
                 PRIMARY KEY (profile, project)
             );
CREATE TABLE automated_owned (
                 session_id TEXT PRIMARY KEY,
                 at INTEGER NOT NULL
             );
CREATE TABLE automated_sessions (
                 session_id TEXT PRIMARY KEY,
                 waiting_on TEXT,
                 kept TEXT,
                 repeats INTEGER NOT NULL,
                 at INTEGER NOT NULL
             );
CREATE TABLE join_codes (
                 code_hash TEXT PRIMARY KEY,
                 role TEXT NOT NULL,
                 name TEXT NOT NULL,
                 expires_at INTEGER NOT NULL,
                 used_at INTEGER
             , url TEXT, trust TEXT, setup TEXT);
CREATE TABLE join_hosts (
                 host TEXT PRIMARY KEY,
                 last_at INTEGER NOT NULL
             );
CREATE TABLE needs_you (
                 session_id TEXT PRIMARY KEY,
                 what TEXT NOT NULL,
                 blocked INTEGER NOT NULL,
                 since INTEGER NOT NULL,
                 at INTEGER NOT NULL
             );
CREATE TABLE needs_you_dismissed (
                 session_id TEXT NOT NULL,
                 shell_id TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 PRIMARY KEY (session_id, shell_id)
             );
CREATE TABLE needs_you_told (
                 session_id TEXT NOT NULL,
                 shell_id TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 PRIMARY KEY (session_id, shell_id)
             );
CREATE TABLE notices_told (
                 about TEXT PRIMARY KEY,
                 version TEXT NOT NULL,
                 at INTEGER NOT NULL
             );
CREATE TABLE pin_order (
                 place INTEGER PRIMARY KEY,
                 session_id TEXT NOT NULL
             );
CREATE TABLE prompt_counts (
                 project TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 asked INTEGER NOT NULL,
                 allowed INTEGER NOT NULL,
                 denied INTEGER NOT NULL,
                 first_at INTEGER NOT NULL,
                 last_at INTEGER NOT NULL,
                 PRIMARY KEY (project, kind)
             );
CREATE TABLE proxy_keys (
                 key_hash TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 revoked_at INTEGER
             );
CREATE TABLE push_news (
                 session_id TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 name TEXT NOT NULL,
                 profile_label TEXT,
                 message TEXT NOT NULL,
                 done TEXT NOT NULL,
                 PRIMARY KEY (session_id, at)
             );
CREATE TABLE push_tokens (
                 token TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 role TEXT NOT NULL,
                 platform TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             , prefs TEXT);
CREATE TABLE session_news (
                 session_id TEXT PRIMARY KEY,
                 told TEXT NOT NULL,
                 at INTEGER NOT NULL
             );
CREATE TABLE tokens (
                 token_hash TEXT PRIMARY KEY,
                 role TEXT NOT NULL,
                 name TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 revoked_at INTEGER
             );
CREATE TABLE weight_samples (
                 project TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 machine TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 cost REAL NOT NULL
             );
CREATE TABLE weight_suggestions (
                 project TEXT PRIMARY KEY,
                 weight REAL NOT NULL,
                 observed REAL NOT NULL,
                 suggested REAL NOT NULL,
                 sessions INTEGER NOT NULL,
                 at INTEGER NOT NULL
             );
CREATE INDEX assistant_activity_at ON assistant_activity (at);
CREATE INDEX assistant_answers_at
                 ON assistant_answers (session_id, at);
CREATE INDEX assistant_delivered_at
                 ON assistant_delivered (session_id, at);
CREATE INDEX assistant_delivered_line ON assistant_delivered (line);
CREATE INDEX assistant_items_created ON assistant_items (created_at);
CREATE INDEX assistant_items_project
                 ON assistant_items (profile, project, created_at);
CREATE INDEX weight_samples_project ON weight_samples (project, at);

INSERT INTO assistant_activity (id, at, profile, session_id, project, kind, text, item_id, by_owner, text_stored)
    VALUES (1, 1, 'assistant_activity profile', 'assistant_activity session_id', 'assistant_activity project', 'assistant_activity kind', 'assistant_activity text', 1, 1, 1);
INSERT INTO assistant_answers (session_id, item, at, lines, shown)
    VALUES ('assistant_answers session_id', 'assistant_answers item', 1, 'assistant_answers lines', 1);
INSERT INTO assistant_delivered (session_id, at, line)
    VALUES ('assistant_delivered session_id', 1, 'assistant_delivered line');
INSERT INTO assistant_driving (session_id)
    VALUES ('assistant_driving session_id');
INSERT INTO assistant_items (id, profile, text_stored, session_id, machine, project, name, level, care, kind, stall, question, steps, suggested_answers, reply, reason, precedent, confidence, always_ask, decision_key, fingerprint, created_at, resolved_at, resolution, owner_text, outcome, safe_would_send, owner_always_ask, to_check, wrong_note, brief, judged_at, ask, looks, question_at, in_text, unread, place, asked, queued, answers, since, answered, later, looked_at, job_seen_at)
    VALUES (1, 'assistant_items profile', 1, 'assistant_items session_id', 'assistant_items machine', 'assistant_items project', 'assistant_items name', 'assistant_items level', 'assistant_items care', 'assistant_items kind', 'assistant_items stall', 'assistant_items question', 'assistant_items steps', 'assistant_items suggested_answers', 'assistant_items reply', 'assistant_items reason', 'assistant_items precedent', 'assistant_items confidence', 1, 'assistant_items decision_key', 'assistant_items fingerprint', 1, 1, 'assistant_items resolution', 'assistant_items owner_text', 'assistant_items outcome', 1, 1, 1, 'assistant_items wrong_note', 'assistant_items brief', 1, 'assistant_items ask', 'assistant_items looks', 1, 1, 'assistant_items unread', 'assistant_items place', 'assistant_items asked', 1, 'assistant_items answers', 'assistant_items since', 'assistant_items answered', 'assistant_items later', 1, 1);
INSERT INTO assistant_kv (key, value)
    VALUES ('assistant_kv key', 'assistant_kv value');
INSERT INTO assistant_project_summaries (profile, project, overall, moving, at, facts)
    VALUES ('assistant_project_summaries profile', 'assistant_project_summaries project', 'assistant_project_summaries overall', 'assistant_project_summaries moving', 1, 'assistant_project_summaries facts');
INSERT INTO assistant_seen (fingerprint, at)
    VALUES ('assistant_seen fingerprint', 1);
INSERT INTO assistant_settings (scope, profile, key, level, care, set_at)
    VALUES ('assistant_settings scope', 'assistant_settings profile', 'assistant_settings key', 'assistant_settings level', 'assistant_settings care', 1);
INSERT INTO assistant_summary_tries (profile, project, not_before, fails, day)
    VALUES ('assistant_summary_tries profile', 'assistant_summary_tries project', 1, 1, 'assistant_summary_tries day');
INSERT INTO automated_owned (session_id, at)
    VALUES ('automated_owned session_id', 1);
INSERT INTO automated_sessions (session_id, waiting_on, kept, repeats, at)
    VALUES ('automated_sessions session_id', 'automated_sessions waiting_on', 'automated_sessions kept', 1, 1);
INSERT INTO join_codes (code_hash, role, name, expires_at, used_at, url, trust, setup)
    VALUES ('join_codes code_hash', 'join_codes role', 'join_codes name', 1, 1, 'join_codes url', 'join_codes trust', 'join_codes setup');
INSERT INTO join_hosts (host, last_at)
    VALUES ('join_hosts host', 1);
INSERT INTO needs_you (session_id, what, blocked, since, at)
    VALUES ('needs_you session_id', 'needs_you what', 1, 1, 1);
INSERT INTO needs_you_dismissed (session_id, shell_id, at)
    VALUES ('needs_you_dismissed session_id', 'needs_you_dismissed shell_id', 1);
INSERT INTO needs_you_told (session_id, shell_id, at)
    VALUES ('needs_you_told session_id', 'needs_you_told shell_id', 1);
INSERT INTO notices_told (about, version, at)
    VALUES ('notices_told about', 'notices_told version', 1);
INSERT INTO pin_order (place, session_id)
    VALUES (1, 'pin_order session_id');
INSERT INTO prompt_counts (project, kind, asked, allowed, denied, first_at, last_at)
    VALUES ('prompt_counts project', 'prompt_counts kind', 1, 1, 1, 1, 1);
INSERT INTO proxy_keys (key_hash, name, created_at, revoked_at)
    VALUES ('proxy_keys key_hash', 'proxy_keys name', 1, 1);
INSERT INTO push_news (session_id, at, name, profile_label, message, done)
    VALUES ('push_news session_id', 1, 'push_news name', 'push_news profile_label', 'push_news message', 'push_news done');
INSERT INTO push_tokens (token, name, role, platform, created_at, prefs)
    VALUES ('push_tokens token', 'push_tokens name', 'push_tokens role', 'push_tokens platform', 1, 'push_tokens prefs');
INSERT INTO session_news (session_id, told, at)
    VALUES ('session_news session_id', 'session_news told', 1);
INSERT INTO tokens (token_hash, role, name, created_at, revoked_at)
    VALUES ('tokens token_hash', 'tokens role', 'tokens name', 1, 1);
INSERT INTO weight_samples (project, session_id, machine, at, cost)
    VALUES ('weight_samples project', 'weight_samples session_id', 'weight_samples machine', 1, 1.0);
INSERT INTO weight_suggestions (project, weight, observed, suggested, sessions, at)
    VALUES ('weight_suggestions project', 1.0, 1.0, 1.0, 1, 1);
