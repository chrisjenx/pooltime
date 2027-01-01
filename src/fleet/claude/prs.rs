//! Pull requests a session linked, found by scanning its transcript for the `pr-link` entries
//! Claude Code writes when a session opens or pushes a PR, with status from Claude Code's PR
//! status cache. Only PRs of the session's own repository count (`git remote get-url origin` of
//! its cwd), which is what the agent view's badge shows. Both are internal files: anything missing or unreadable only means
//! fewer details, never an error.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::fleet::git::git_out;
use crate::fleet::proto::{PrBadge, PrInfo, SessionInfo};
use crate::secrets::Secret;

/// PRs reported per session.
pub const MAX_PRS: usize = 50;
/// PR urls remembered per transcript (the oldest drop first).
const MAX_REMEMBERED: usize = 200;
const CACHE_FILE: &str = "gh-pr-status-cache.json";
const PREFIX: &str = "https://github.com/";
const PR_LINK_MARK: &[u8] = br#""type":"pr-link""#;

/// Remembers, per transcript, the PR urls seen so far and how far the file was read, so each
/// scan only reads what was appended since the last one.
pub struct PrScanner {
    files: Mutex<HashMap<PathBuf, FileScan>>,
    /// PRs whose head is a session's branch, per `(owner/repo, branch)`: they count even when
    /// the transcript has no `pr-link` (a PR opened by a tool rather than `gh pr create`).
    branches: Arc<Mutex<HashMap<(String, String), BranchScan>>>,
    /// One branch lookup at a time.
    looking: Arc<AtomicBool>,
    lookup: BranchLookup,
    /// `owner/repo` (lower case) of each cwd's origin remote; none when it has no GitHub origin.
    repos: Mutex<HashMap<String, Option<String>>>,
    /// `SessionInfo::project` of each folder sessions were started in.
    projects: Mutex<HashMap<String, String>>,
    /// The parsed PR status cache, reparsed only when its size or mtime changes.
    status: Mutex<Option<StatusCache>>,
    /// Title and state asked of GitHub for the PRs the cache does not know.
    lookups: super::pr_status::PrStatus,
}

struct StatusCache {
    path: PathBuf,
    len: u64,
    mtime: Option<SystemTime>,
    entries: Arc<HashMap<String, CacheEntry>>,
}

impl Default for PrScanner {
    fn default() -> Self {
        Self::with_lookup(gh_branch_prs)
    }
}

impl std::fmt::Debug for PrScanner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrScanner").finish_non_exhaustive()
    }
}

/// A PR found by its head branch.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BranchPr {
    pub number: u64,
    pub url: String,
    pub title: String,
    /// GitHub's `OPEN`, `MERGED`, `CLOSED` or `DRAFT`.
    pub state: String,
}

/// The PRs of `owner/repo` whose head is `branch`, newest first; `None` when GitHub could not
/// be asked. `signin` is the profile's, for a machine without its own.
pub type BranchLookup =
    fn(repo: &str, branch: &str, signin: Option<&Secret>) -> Option<Vec<BranchPr>>;

struct BranchScan {
    checked: Instant,
    failed: bool,
    prs: Vec<BranchPr>,
    /// The profile's sign-in it was asked with.
    signin: Option<Secret>,
}

impl BranchScan {
    /// None yet can change soon, and asking again is free; once there is one, another is rare, and asking
    /// counts ([`super::gh_rest`]). How that one stands is asked by its number. A failure
    /// under another sign-in than `signin` is asked again at once.
    fn stale(&self, signin: Option<&Secret>) -> bool {
        if self.failed && self.signin.as_ref() != signin {
            return true;
        }
        let every = if self.prs.is_empty() && !self.failed {
            BRANCH_RECHECK
        } else {
            BRANCH_RECHECK_FOUND
        };
        self.checked.elapsed() >= every
    }
}

const BRANCH_RECHECK: Duration = Duration::from_secs(120);
const BRANCH_RECHECK_FOUND: Duration = Duration::from_secs(600);

fn gh_branch_prs(repo: &str, branch: &str, signin: Option<&Secret>) -> Option<Vec<BranchPr>> {
    branch_prs_by(Path::new("gh"), repo, branch, signin)
}

/// The newest 5 pull requests of `repo` from its own `branch`, by a read that is free while there are none
/// ([`super::gh_rest`]). One from a fork's branch is found only by its link in the transcript.
fn branch_prs_by(
    gh: &Path,
    repo: &str,
    branch: &str,
    signin: Option<&Secret>,
) -> Option<Vec<BranchPr>> {
    let rows = super::gh_rest::of_branch(gh, repo, branch, "all", 5, signin).ok()?;
    Some(
        (rows.as_array()?.iter())
            .filter_map(|r| {
                Some(BranchPr {
                    number: r["number"].as_u64()?,
                    url: r["url"].as_str()?.to_owned(),
                    title: r["title"].as_str().unwrap_or("").to_owned(),
                    state: r["state"].as_str()?.to_ascii_uppercase(),
                })
            })
            .collect(),
    )
}

#[derive(Debug, Default)]
struct FileScan {
    /// Bytes consumed: always the end of a complete line.
    offset: u64,
    len: u64,
    mtime: Option<SystemTime>,
    /// Oldest mention first.
    urls: Vec<String>,
    /// Crons the session scheduled and has not cancelled.
    crons: super::activity::CronTracker,
    /// Model API errors since the last output.
    stall: super::api_stall::ApiStall,
    /// How often the conversation was compacted, and when it last was.
    compacted: u32,
    compacted_at: Option<u64>,
    /// When its routine is to run next after the last line.
    runs_at: Option<u64>,
    /// Who sent the newest prompt: `human` (the owner) or `peer` (another session).
    turn_origin: Option<&'static str>,
    /// [`SessionInfo::user_wrote_at`].
    user_wrote_at: Option<u64>,
}

impl PrScanner {
    pub fn with_lookup(lookup: BranchLookup) -> PrScanner {
        Self::with_lookups(lookup, super::pr_status::PrStatus::default())
    }

    /// [`Self::with_lookup`], asking GitHub for PR status with `lookups`.
    pub fn with_lookups(lookup: BranchLookup, lookups: super::pr_status::PrStatus) -> PrScanner {
        PrScanner {
            files: Mutex::default(),
            branches: Arc::default(),
            looking: Arc::default(),
            lookup,
            repos: Mutex::default(),
            projects: Mutex::default(),
            status: Mutex::default(),
            lookups,
        }
    }

    /// Claude Code's PR status cache in `config_dir`, parsed again only when it changed.
    fn status_cache(&self, config_dir: &Path) -> Arc<HashMap<String, CacheEntry>> {
        let path = config_dir.join(CACHE_FILE);
        let mut held = self.status.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(meta) = std::fs::metadata(&path) else {
            *held = None;
            return Arc::default();
        };
        let (len, mtime) = (meta.len(), meta.modified().ok());
        if let Some(c) = held
            .as_ref()
            .filter(|c| c.path == path && c.len == len && c.mtime == mtime)
        {
            return c.entries.clone();
        }
        let entries = Arc::new(read_cache(config_dir));
        *held = Some(StatusCache {
            path,
            len,
            mtime,
            entries: entries.clone(),
        });
        entries
    }

    /// What is known of `branch`'s PRs on `repo`, asking GitHub again in the background when
    /// that is out of date.
    fn branch_prs(&self, repo: &str, branch: &str, signin: Option<&Secret>) -> Vec<BranchPr> {
        let key = (repo.to_owned(), branch.to_owned());
        let map = self.branches.lock().unwrap_or_else(|e| e.into_inner());
        let stale = map.get(&key).is_none_or(|b| b.stale(signin));
        if stale && !self.looking.swap(true, Ordering::AcqRel) {
            let (branches, looking, lookup) =
                (self.branches.clone(), self.looking.clone(), self.lookup);
            let (key, signin) = (key.clone(), signin.cloned());
            std::thread::spawn(move || {
                let found = lookup(&key.0, &key.1, signin.as_ref());
                branches.lock().unwrap_or_else(|e| e.into_inner()).insert(
                    key,
                    BranchScan {
                        checked: Instant::now(),
                        failed: found.is_none(),
                        prs: found.unwrap_or_default(),
                        signin,
                    },
                );
                looking.store(false, Ordering::Release);
            });
        }
        map.get(&key).map(|b| b.prs.clone()).unwrap_or_default()
    }

    /// Put the PRs of each session's own branch first.
    fn add_branch_prs(
        &self,
        sessions: &mut [(SessionInfo, Option<PathBuf>)],
        cache: &mut Option<Arc<HashMap<String, CacheEntry>>>,
        config_dir: &Path,
        signin: Option<&Secret>,
    ) {
        let mut wanted = std::collections::HashSet::new();
        for (info, _) in sessions.iter_mut() {
            let Some(branch) = info
                .worktree_branch
                .clone()
                .filter(|b| !matches!(b.as_str(), "" | "main" | "master"))
            else {
                continue;
            };
            let Some(repo) = self.own_repo(&info.cwd) else {
                continue;
            };
            let found = self.branch_prs(&repo, &branch, signin);
            wanted.insert((repo, branch));
            let cache = cache.get_or_insert_with(|| self.status_cache(config_dir));
            let mut prs: Vec<PrInfo> = found
                .iter()
                .filter(|b| !info.prs.iter().any(|p| p.url == b.url))
                .map(|b| {
                    let mut p = pr_info(&b.url, cache);
                    if p.state.is_empty() {
                        p.state = map_state(&b.state);
                    }
                    if p.title.is_empty() {
                        p.title = b.title.clone();
                    }
                    p
                })
                .collect();
            if prs.is_empty() {
                continue;
            }
            prs.append(&mut info.prs);
            prs.truncate(MAX_PRS);
            info.prs = prs;
            info.pr = info.prs.first().map(|p| PrBadge {
                number: p.number,
                url: p.url.clone(),
                state: p.state.clone(),
            });
        }
        // Branches no session is on any more are forgotten.
        self.branches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|k, _| wanted.contains(k));
    }

    /// Fill `prs` and `pr` of each session from its transcript (when its job names one) and the
    /// status cache in `config_dir`. Transcripts, folders and branches no session names any
    /// more are forgotten.
    pub fn apply(&self, config_dir: &Path, sessions: &mut [(SessionInfo, Option<PathBuf>)]) {
        for (info, _) in sessions.iter_mut() {
            info.project = self.project_of(&info.project_dir);
        }
        self.projects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|dir, _| sessions.iter().any(|(s, _)| s.project_dir == *dir));
        self.repos
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|dir, _| {
                sessions
                    .iter()
                    .any(|(s, _)| s.cwd == *dir || s.project_dir == *dir)
            });
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.retain(|p, _| sessions.iter().any(|(_, s)| s.as_deref() == Some(p)));
        let mut cache: Option<Arc<HashMap<String, CacheEntry>>> = None;
        for (info, transcript) in sessions.iter_mut() {
            let Some(path) = transcript else { continue };
            let scan = files.entry(path.clone()).or_default();
            scan.refresh(path);
            if scan.offset > 0 {
                let has = scan.crons.any();
                info.scheduled = Some(has || info.scheduled == Some(true));
            }
            if let (Some(a), Some(cron)) = (info.activity.as_mut(), scan.crons.current()) {
                super::activity::add_schedule(a, cron);
            }
            if let Some(since) = stalled(info, &scan.stall) {
                info.activity = Some(scan.stall.activity(since));
            }
            info.compacted = scan.compacted;
            info.compacted_at = scan.compacted_at;
            info.runs_at = scan.runs_at;
            info.turn_origin = scan.turn_origin.map(str::to_owned);
            info.user_wrote_at = scan.user_wrote_at;
            if scan.urls.is_empty() {
                continue;
            }
            let own = self.own_repo(&info.cwd);
            let cache = cache.get_or_insert_with(|| self.status_cache(config_dir));
            let urls: Vec<&String> = scan
                .urls
                .iter()
                .rev()
                .filter(|u| {
                    own.as_deref()
                        .is_none_or(|o| repo_of(u).as_deref() == Some(o))
                })
                .take(MAX_PRS)
                .collect();
            if urls.is_empty() {
                continue;
            }
            info.prs = urls.iter().map(|u| pr_info(u, cache)).collect();
            info.pr = info.prs.first().map(|p| PrBadge {
                number: p.number,
                url: p.url.clone(),
                state: p.state.clone(),
            });
        }
        drop(files);
        // This profile's own, whatever other profiles the machine serves.
        let signin = super::pr_status::profile_signin(config_dir);
        self.add_branch_prs(sessions, &mut cache, config_dir, signin.as_ref());
        self.add_looked_up(sessions, signin);
    }

    /// Title and state from GitHub for every listed PR: what was looked up wins over the
    /// cache (which can be days old), and PRs still unknown or possibly changed (open ones)
    /// are asked about in the background, the listed order (each session's newest first)
    /// first. A PR still unknown carries why lookups fail, if they do.
    fn add_looked_up(
        &self,
        sessions: &mut [(SessionInfo, Option<PathBuf>)],
        signin: Option<Secret>,
    ) {
        let failure = self.lookups.failure();
        let mut wanted: Vec<String> = Vec::new();
        for (info, _) in sessions.iter_mut() {
            for p in &mut info.prs {
                let known = self.lookups.get(&p.url);
                if let Some(k) = known.as_ref().filter(|k| !k.state.is_empty()) {
                    if !k.title.is_empty() {
                        p.title = k.title.clone();
                    }
                    p.state = k.state.clone();
                }
                if p.state.is_empty() {
                    p.lookup_error = match &known {
                        Some(_) => super::pr_status::NOT_FOUND.to_owned(),
                        None => failure.clone(),
                    };
                }
                if known.is_some() || matches!(p.state.as_str(), "" | "open" | "draft") {
                    wanted.push(p.url.clone());
                }
            }
            if let (Some(badge), Some(first)) = (info.pr.as_mut(), info.prs.first()) {
                badge.state = first.state.clone();
            }
        }
        self.lookups.want(&wanted, signin);
    }
}

impl PrScanner {
    /// `owner/repo` plus the folder inside the checkout for a GitHub checkout, so the same
    /// project matches on every machine wherever it is cloned; else the folder as `~/…`.
    pub(crate) fn project_of(&self, dir: &str) -> String {
        if dir.is_empty() {
            return String::new();
        }
        if let Some(p) = self
            .projects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(dir)
        {
            return p.clone();
        }
        let project = match self.own_repo(dir) {
            Some(repo) => match git_prefix(dir) {
                Some(sub) if !sub.is_empty() => format!("{repo}/{sub}"),
                _ => repo,
            },
            None => crate::fleet::view::model::tilde(dir),
        };
        self.projects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(dir.to_owned(), project.clone());
        project
    }

    fn own_repo(&self, cwd: &str) -> Option<String> {
        if cwd.is_empty() {
            return None;
        }
        let mut repos = self.repos.lock().unwrap_or_else(|e| e.into_inner());
        repos
            .entry(cwd.to_owned())
            .or_insert_with(|| origin_repo(cwd))
            .clone()
    }
}

/// `dir` relative to the top of its checkout, without the trailing `/`. A folder under a
/// Claude Code worktree folder (`.claude/worktrees/<name>`) that git doesn't know as a worktree
/// (one left behind by a rename or a move) counts as the checkout itself, so it files under the
/// repo like the worktree did.
fn git_prefix(dir: &str) -> Option<String> {
    let out = git_out(Path::new(dir), &["rev-parse", "--show-prefix"])?;
    Some(outside_worktree_folder(out.trim().trim_end_matches('/')).to_owned())
}

/// `sub` with a leading `.claude/worktrees/<name>` dropped.
fn outside_worktree_folder(sub: &str) -> &str {
    let Some(rest) = sub.strip_prefix(".claude/worktrees/") else {
        return sub;
    };
    rest.split_once('/').map_or("", |(_, inner)| inner)
}

/// `origin_repo`, remembered per folder for the life of the process (remotes rarely change).
pub fn origin_cached(dir: &str) -> Option<String> {
    static SEEN: std::sync::OnceLock<Mutex<HashMap<String, Option<String>>>> =
        std::sync::OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if let Some(r) = seen.lock().unwrap_or_else(|e| e.into_inner()).get(dir) {
        return r.clone();
    }
    let r = origin_repo(dir);
    seen.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(dir.to_owned(), r.clone());
    r
}

/// The GitHub project `dir` is in (`owner/repo`) and the folder inside it, if any.
pub fn project_at(dir: &Path) -> Option<(String, Option<String>)> {
    let dir = dir.to_string_lossy();
    let repo = origin_repo(&dir)?;
    let sub = git_prefix(&dir).filter(|s| !s.is_empty());
    Some((repo, sub))
}

pub(crate) fn origin_repo(cwd: &str) -> Option<String> {
    parse_remote(&git_out(Path::new(cwd), &["remote", "get-url", "origin"])?)
}

/// `git@github.com:Owner/Repo.git`, `https://github.com/Owner/Repo` and the like → `owner/repo`.
pub fn parse_remote(url: &str) -> Option<String> {
    let rest = url.trim().split_once("github.com")?.1;
    let rest = rest.strip_prefix([':', '/'])?;
    let (owner, rest) = take_name(rest)?;
    let (repo, _) = take_name(rest.strip_prefix('/')?)?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    Some(format!("{owner}/{repo}").to_ascii_lowercase())
}

/// `owner/repo` (lower case) of a PR url.
fn repo_of(url: &str) -> Option<String> {
    let rest = url.strip_prefix(PREFIX)?;
    let mut parts = rest.split('/');
    Some(format!("{}/{}", parts.next()?, parts.next()?).to_ascii_lowercase())
}

impl FileScan {
    /// Read what was added to the transcript at `path`.
    fn refresh(&mut self, path: &Path) {
        let was = self.offset;
        self.read_on(path);
        if self.offset != was {
            let wrote = self.mtime.map(crate::util::unix_ms);
            self.runs_at = wrote.and_then(|at| self.crons.next_run(at));
        }
    }

    fn read_on(&mut self, path: &Path) {
        let Ok(meta) = std::fs::metadata(path) else {
            *self = FileScan::default();
            return;
        };
        let (len, mtime) = (meta.len(), meta.modified().ok());
        if len == self.len && mtime == self.mtime && self.len != 0 {
            return;
        }
        if len < self.offset {
            *self = FileScan::default();
        }
        self.len = len;
        self.mtime = mtime;
        let Ok(mut file) = File::open(path) else {
            return;
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let now = crate::util::now_ms();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if line.last() != Some(&b'\n') {
                        // A line still being written: read it whole next time.
                        return;
                    }
                    self.offset += n as u64;
                    if let Some(url) = pr_link(&line) {
                        self.mention(url);
                    } else {
                        self.crons.feed(&line);
                        self.stall.feed(&line, now);
                        if super::transcript::is_compaction(&line) {
                            self.compacted += 1;
                            self.compacted_at = super::transcript::written_at(&line);
                        }
                        if let Some(origin) = prompt_origin(&line) {
                            self.turn_origin = Some(origin);
                        }
                        let wrote = super::typed::wrote_at(&line);
                        self.user_wrote_at = self.user_wrote_at.max(wrote);
                    }
                }
            }
        }
    }

    fn mention(&mut self, url: String) {
        if let Some(i) = self.urls.iter().position(|u| *u == url) {
            self.urls.remove(i);
        }
        self.urls.push(url);
        if self.urls.len() > MAX_REMEMBERED {
            self.urls.remove(0);
        }
    }
}

/// `human` or `peer` when a transcript line is a main-thread prompt row from the owner or from
/// another session; tool results and other user rows start no turn.
fn prompt_origin(line: &[u8]) -> Option<&'static str> {
    if !line.windows(8).any(|w| w == b"\"origin\"") {
        return None;
    }
    let v: Value = serde_json::from_slice(line).ok()?;
    if v.get("type")?.as_str()? != "user"
        || v.get("isSidechain").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    match v.pointer("/origin/kind")?.as_str()? {
        "human" => Some("human"),
        "peer" => Some("peer"),
        _ => None,
    }
}

/// Since when a session running a turn has been stuck retrying the model API, if it is: not
/// while it waits for an answer or only on background work it started.
fn stalled(info: &SessionInfo, stall: &super::api_stall::ApiStall) -> Option<u64> {
    use crate::fleet::proto::{ActivityKind, SessionState, SessionStatus};
    if info.state != SessionState::Working || info.status == Some(SessionStatus::Waiting) {
        return None;
    }
    let kind = info.activity.as_ref().map(|a| a.kind);
    if !matches!(
        kind,
        None | Some(ActivityKind::Active | ActivityKind::Idle | ActivityKind::Unknown)
    ) {
        return None;
    }
    stall.stalled_since(crate::util::now_ms())
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// The PR a transcript line links, when it is a `pr-link` entry for a github.com pull request.
pub fn pr_link(line: &[u8]) -> Option<String> {
    if !line.windows(PR_LINK_MARK.len()).any(|w| w == PR_LINK_MARK) {
        return None;
    }
    let v: Value = serde_json::from_slice(line).ok()?;
    if v.get("type")?.as_str()? != "pr-link" {
        return None;
    }
    let url = v.get("prUrl")?.as_str()?;
    let rest = url.strip_prefix(PREFIX)?;
    let (owner, rest) = take_name(rest)?;
    let (repo, rest) = take_name(rest.strip_prefix('/')?)?;
    let digits = rest
        .strip_prefix("/pull/")?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    (!digits.is_empty()).then(|| format!("{PREFIX}{owner}/{repo}/pull/{digits}"))
}

fn take_name(s: &str) -> Option<(&str, &str)> {
    let end = s.find(|c| !is_name_char(c)).unwrap_or(s.len());
    (end > 0).then(|| s.split_at(end))
}

#[derive(Debug, Default, PartialEq)]
pub struct CacheEntry {
    pub title: String,
    pub state: String,
    pub passed: u32,
    pub failed: u32,
    pub pending: u32,
}

pub fn read_cache(config_dir: &Path) -> HashMap<String, CacheEntry> {
    std::fs::read_to_string(config_dir.join(CACHE_FILE))
        .ok()
        .map(|t| parse_cache(&t))
        .unwrap_or_default()
}

pub fn parse_cache(text: &str) -> HashMap<String, CacheEntry> {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) else {
        return HashMap::new();
    };
    let count = |checks: &Value, k: &str| {
        checks
            .get(k)
            .and_then(Value::as_u64)
            .map_or(0, |n| n.min(u32::MAX as u64) as u32)
    };
    map.into_iter()
        .map(|(url, v)| {
            let checks = v.get("checks").cloned().unwrap_or(Value::Null);
            let entry = CacheEntry {
                title: v
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                state: v
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                passed: count(&checks, "passed"),
                failed: count(&checks, "failed"),
                pending: count(&checks, "pending"),
            };
            (url, entry)
        })
        .collect()
}

/// Cache states are `OPEN`, `MERGED`, `CLOSED` and `DRAFT` (a draft is a state there, not a
/// flag); anything else is reported as unknown (empty).
pub fn map_state(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        s @ ("open" | "merged" | "closed" | "draft") => s.to_owned(),
        _ => String::new(),
    }
}

fn pr_info(url: &str, cache: &HashMap<String, CacheEntry>) -> PrInfo {
    let number = url
        .rsplit('/')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let mut info = PrInfo {
        number,
        url: url.to_owned(),
        ..PrInfo::default()
    };
    if let Some(c) = cache.get(url) {
        info.title = c.title.clone();
        info.state = map_state(&c.state);
        info.checks_passed = c.passed;
        info.checks_failed = c.failed;
        info.checks_pending = c.pending;
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const A: &str = "https://github.com/acme/app/pull/1";
    const B: &str = "https://github.com/acme/app/pull/22";
    const C: &str = "https://github.com/o.w-n/re_po.x/pull/3";

    fn sessions(path: &Path) -> Vec<(SessionInfo, Option<PathBuf>)> {
        vec![(SessionInfo::default(), Some(path.to_path_buf()))]
    }

    fn append(path: &Path, text: &str) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn link(url: &str) -> String {
        format!(r#"{{"type":"pr-link","sessionId":"s","prNumber":1,"prUrl":"{url}"}}"#)
    }

    fn urls_of(s: &[(SessionInfo, Option<PathBuf>)]) -> Vec<String> {
        s[0].0.prs.iter().map(|p| p.url.clone()).collect()
    }

    #[test]
    fn compactions_of_the_sessions_own_conversation_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let row = r#"{"type":"system","subtype":"compact_boundary","isSidechain":false,"timestamp":"1970-01-01T00:00:07.000Z"}"#;
        let agents = row.replace("false", "true");
        let text = r#"{"type":"user","message":{"content":"say \"compact_boundary\""}}"#;
        let scanner = PrScanner::default();
        let mut s = sessions(&path);
        for (add, want) in [(text, 0), (row, 1), (&agents, 1), (row, 2)] {
            append(&path, &format!("{add}\n"));
            scanner.apply(dir.path(), &mut s);
            assert_eq!(s[0].0.compacted, want);
            assert_eq!(s[0].0.compacted_at, (want > 0).then_some(7000));
        }
    }

    #[test]
    fn a_leftover_worktree_folder_is_the_checkout() {
        assert_eq!(outside_worktree_folder(""), "");
        assert_eq!(outside_worktree_folder("web"), "web");
        assert_eq!(outside_worktree_folder(".claude/worktrees/moved-1"), "");
        assert_eq!(
            outside_worktree_folder(".claude/worktrees/x/web/src"),
            "web/src"
        );
        assert_eq!(
            outside_worktree_folder(".claude/settings"),
            ".claude/settings"
        );
    }

    #[test]
    fn a_scheduled_session_names_its_live_cron() {
        use crate::fleet::claude::activity::tests::lines::{create, delete, result};
        use crate::fleet::proto::{Activity, ActivityKind};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let ls = [
            create("u1", "17 8 * * *"),
            result(
                "u1",
                "Scheduled recurring job aaaa1111 (17 8 * * *).",
                None,
                false,
            ),
        ];
        append(&path, &format!("{}\n", ls.join("\n")));
        let scheduled = || {
            let mut s = sessions(&path);
            s[0].0.activity = Some(Activity {
                kind: ActivityKind::Scheduled,
                label: "next wake-up scheduled".into(),
                wake_pending: true,
                ..Activity::default()
            });
            s
        };
        let scanner = PrScanner::with_lookup(|_, _, _| None);
        let mut s = scheduled();
        scanner.apply(dir.path(), &mut s);
        let a = s[0].0.activity.clone().unwrap();
        assert_eq!(a.label, "next wake-up daily 08:17");
        assert_eq!(a.wake.as_deref(), Some("17 8 * * *"));
        // Cancelled: back to the plain words, read from the appended lines only.
        let ls = [
            delete("u2", "aaaa1111"),
            result("u2", "Cancelled job aaaa1111.", None, false),
        ];
        append(&path, &format!("{}\n", ls.join("\n")));
        let mut s = scheduled();
        scanner.apply(dir.path(), &mut s);
        let a = s[0].0.activity.clone().unwrap();
        assert_eq!((a.label.as_str(), a.wake), ("next wake-up scheduled", None));
    }

    #[test]
    fn a_working_session_stuck_retrying_the_api_says_so_until_output_resumes() {
        use crate::fleet::proto::{Activity, ActivityKind, SessionState, SessionStatus};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let stamp = |ago_s: u64| {
            let ms = crate::util::now_ms() - ago_s * 1000;
            time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
                .unwrap()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap()
        };
        let retry = |ago_s: u64, n: u32| {
            format!(
                r#"{{"parentUuid":"p","isSidechain":false,"type":"system","subtype":"api_error","level":"error","error":{{"message":"Connection error.","isNetworkDown":false,"rateLimits":null}},"retryInMs":4000,"retryAttempt":{n},"maxRetries":10,"source":"request_retry","timestamp":"{}","uuid":"r{n}"}}"#,
                stamp(ago_s)
            )
        };
        let lines = [
            format!(
                r#"{{"type":"user","message":{{"role":"user","content":"go"}},"timestamp":"{}"}}"#,
                stamp(200)
            ),
            retry(150, 1),
            retry(120, 2),
            retry(30, 3),
        ];
        append(&path, &format!("{}\n", lines.join("\n")));
        let working = |status| {
            let mut s = sessions(&path);
            s[0].0.state = SessionState::Working;
            s[0].0.status = Some(status);
            s[0].0.activity = Some(Activity {
                kind: ActivityKind::Active,
                label: "working".into(),
                ..Activity::default()
            });
            s
        };
        let scanner = PrScanner::with_lookup(|_, _, _| None);
        let mut s = working(SessionStatus::Busy);
        scanner.apply(dir.path(), &mut s);
        let a = s[0].0.activity.clone().unwrap();
        assert_eq!(a.kind, ActivityKind::Stalled);
        assert_eq!(a.label, "can't reach the model API, retrying");
        assert!(a.since.is_some());
        // Waiting on the owner is needs input, whatever the transcript says.
        let mut s = working(SessionStatus::Waiting);
        scanner.apply(dir.path(), &mut s);
        assert_eq!(s[0].0.activity.as_ref().unwrap().kind, ActivityKind::Active);

        // Output again: plain working.
        append(
            &path,
            &format!(
                r#"{{"isSidechain":false,"type":"assistant","message":{{"role":"assistant","content":[{{"type":"text","text":"back"}}]}},"timestamp":"{}"}}"#,
                stamp(1)
            ),
        );
        append(&path, "\n");
        let mut s = working(SessionStatus::Busy);
        scanner.apply(dir.path(), &mut s);
        assert_eq!(s[0].0.activity.as_ref().unwrap().kind, ActivityKind::Active);
    }

    #[test]
    fn turn_origin_follows_the_last_prompt_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let human = r#"{"type":"user","isSidechain":false,"origin":{"kind":"human"},"message":{"role":"user","content":"go"}}"#;
        let peer = r#"{"type":"user","isSidechain":false,"isMeta":true,"origin":{"kind":"peer","from":"uds:/tmp/cc-socks/1.sock","verifiedPeerPid":2,"msg_id":"m1","name":"remote-helper","fromMode":"prompting","body":"hi"},"message":{"role":"user","content":"hi"}}"#;
        let tool_result = r#"{"type":"user","isSidechain":false,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#;
        let side_peer = r#"{"type":"user","isSidechain":true,"origin":{"kind":"peer"},"message":{"role":"user","content":"x"}}"#;
        let other = r#"{"type":"user","isSidechain":false,"origin":{"kind":"task-notification"},"message":{"role":"user","content":"x"}}"#;
        let scanner = PrScanner::with_lookup(|_, _, _| None);
        let origin = |scanner: &PrScanner| {
            let mut s = sessions(&path);
            scanner.apply(dir.path(), &mut s);
            s[0].0.turn_origin.clone()
        };
        assert_eq!(origin(&scanner), None, "no transcript yet");
        append(&path, &format!("{human}\n"));
        assert_eq!(origin(&scanner).as_deref(), Some("human"));
        append(&path, &format!("{peer}\n"));
        assert_eq!(origin(&scanner).as_deref(), Some("peer"));
        // Tool results, other origins and sidechain rows do not start a turn.
        append(&path, &format!("{tool_result}\n{other}\n{side_peer}\n"));
        assert_eq!(origin(&scanner).as_deref(), Some("peer"));
        append(&path, &format!("{human}\n"));
        assert_eq!(origin(&scanner).as_deref(), Some("human"));
        append(&path, &format!("{peer}\n{tool_result}\n"));
        assert_eq!(origin(&scanner).as_deref(), Some("peer"));
        // A fresh scanner reading the whole file agrees.
        assert_eq!(
            origin(&PrScanner::with_lookup(|_, _, _| None)).as_deref(),
            Some("peer")
        );
    }

    #[test]
    fn when_the_owner_last_wrote_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let said = |id: &str, kind: &str, at: &str| {
            format!(
                "{}\n",
                serde_json::json!({"type": "user", "uuid": id, "timestamp": at, "origin": {"kind": kind},
                    "promptSource": "typed", "message": {"role": "user", "content": "It is plugged in"}})
            )
        };
        let scanner = PrScanner::with_lookup(|_, _, _| None);
        let wrote = || {
            let mut s = sessions(&path);
            scanner.apply(dir.path(), &mut s);
            s[0].0.user_wrote_at
        };
        assert_eq!(wrote(), None);
        append(&path, &said("a", "human", "1970-01-01T00:00:05Z"));
        assert_eq!(wrote(), Some(5000));
        append(&path, &said("b", "peer", "1970-01-01T00:00:07Z"));
        assert_eq!(wrote(), Some(5000), "another session's");
        append(&path, &said("c", "human", "1970-01-01T00:00:09Z"));
        assert_eq!(wrote(), Some(9000));
    }

    #[test]
    fn only_pr_link_entries_count_and_lookalikes_do_not() {
        assert_eq!(pr_link(link(A).as_bytes()).as_deref(), Some(A));
        assert_eq!(pr_link(link(C).as_bytes()).as_deref(), Some(C));
        // A PR url merely mentioned in a message, tool result or attachment is not a link.
        let mention = format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"text","text":"see {A}"}}]}}}}"#
        );
        assert_eq!(pr_link(mention.as_bytes()), None);
        let quoted = format!(r#"{{"type":"user","text":"\"type\":\"pr-link\" {A}"}}"#);
        assert_eq!(pr_link(quoted.as_bytes()), None);
        for bad in [
            link("https://github.com/acme/app/issues/5"),
            link("https://github.com/acme/app/pull/"),
            link("https://example.com/a/b/pull/9"),
            r#"{"type":"pr-link"}"#.to_owned(),
            "{\"type\":\"pr-link\" broken".to_owned(),
        ] {
            assert_eq!(pr_link(bad.as_bytes()), None, "{bad}");
        }
    }

    #[test]
    fn remotes_parse_to_lower_case_owner_repo() {
        for (url, want) in [
            ("git@github.com:Acme/App.git\n", Some("acme/app")),
            ("https://github.com/Acme/App", Some("acme/app")),
            ("https://x:tok@github.com/o.w/re_po.git", Some("o.w/re_po")),
            ("ssh://git@github.com/a/b.git", Some("a/b")),
            ("git@gitlab.com:a/b.git", None),
            ("", None),
        ] {
            assert_eq!(parse_remote(url).as_deref(), want, "{url}");
        }
    }

    #[test]
    fn a_project_is_its_github_repo_and_subfolder_wherever_it_is_cloned() {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("some/where/app");
        std::fs::create_dir_all(clone.join("backend")).unwrap();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&clone)
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["remote", "add", "origin", "git@github.com:Acme/App.git"]);
        let scanner = PrScanner::default();
        let at = |p: &Path| scanner.project_of(&p.to_string_lossy());
        assert_eq!(at(&clone), "acme/app");
        assert_eq!(at(&clone.join("backend")), "acme/app/backend");
        // Not a GitHub checkout: the folder itself, home-relative.
        assert_eq!(
            scanner.project_of("/Users/x/git/personal"),
            "~/git/personal"
        );
        assert_eq!(scanner.project_of(""), "");
    }

    fn stub_lookup(repo: &str, branch: &str, _: Option<&Secret>) -> Option<Vec<BranchPr>> {
        (repo == "acme/app" && branch == "feat/x").then(|| {
            vec![BranchPr {
                number: 7,
                url: "https://github.com/acme/app/pull/7".into(),
                title: "Bump deps".into(),
                state: "OPEN".into(),
            }]
        })
    }

    #[test]
    fn a_pr_from_the_sessions_branch_counts_without_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("t.jsonl");
        append(&t, &format!("{}\n", link(A)));
        let scanner = PrScanner::with_lookup(stub_lookup);
        scanner
            .repos
            .lock()
            .unwrap()
            .insert("/work/app".into(), Some("acme/app".into()));
        let run = |branch: &str| {
            let mut s = sessions(&t);
            s[0].0.cwd = "/work/app".into();
            s[0].0.worktree_branch = Some(branch.into());
            scanner.apply(dir.path(), &mut s);
            s
        };
        // The lookup runs in the background; a later report has its answer.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let s = loop {
            let s = run("feat/x");
            if s[0].0.prs.len() > 1 || std::time::Instant::now() > deadline {
                break s;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(urls_of(&s), ["https://github.com/acme/app/pull/7", A]);
        let pr = &s[0].0.prs[0];
        assert_eq!(
            (pr.number, pr.state.as_str(), pr.title.as_str()),
            (7, "open", "Bump deps")
        );
        assert_eq!(s[0].0.pr.as_ref().map(|b| b.number), Some(7));
        // The main branch is never looked up.
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(urls_of(&run("main")), [A]);
    }

    #[test]
    fn only_the_sessions_own_repo_counts() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("t.jsonl");
        append(
            &t,
            &format!(
                "{}\n{}\n{}\n",
                link(A),
                link("https://github.com/other/lib/pull/7"),
                link(B)
            ),
        );
        let scanner = PrScanner::default();
        scanner
            .repos
            .lock()
            .unwrap()
            .insert("/work/app".into(), Some("acme/app".into()));
        let mut s = sessions(&t);
        s[0].0.cwd = "/work/app".into();
        scanner.apply(dir.path(), &mut s);
        assert_eq!(urls_of(&s), [B, A]);

        // A cwd with no GitHub origin keeps every link.
        let mut s = sessions(&t);
        s[0].0.cwd = "/nowhere/at/all".into();
        scanner.apply(dir.path(), &mut s);
        assert_eq!(s[0].0.prs.len(), 3);
    }

    #[test]
    fn rescans_only_the_appended_tail_newest_mention_first() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("t.jsonl");
        append(&t, &format!("{}\n{}\n", link(A), link(B)));
        let scanner = PrScanner::default();
        let mut s = sessions(&t);
        scanner.apply(dir.path(), &mut s);
        assert_eq!(urls_of(&s), [B, A]);
        assert_eq!(s[0].0.pr.as_ref().unwrap().number, 22);
        let offset_after_first = scanner.files.lock().unwrap()[&t].offset;
        assert_eq!(offset_after_first, std::fs::metadata(&t).unwrap().len());

        // A mention of the older PR moves it to the front; a partial last line waits.
        let c = link(C);
        append(&t, &format!("{}\n{}", link(A), &c[..c.len() - 2]));
        scanner.apply(dir.path(), &mut s);
        assert_eq!(urls_of(&s), [A, B]);
        let offset = scanner.files.lock().unwrap()[&t].offset;
        assert!(offset > offset_after_first && offset < std::fs::metadata(&t).unwrap().len());

        append(&t, &format!("{}\n", &c[c.len() - 2..]));
        scanner.apply(dir.path(), &mut s);
        assert_eq!(urls_of(&s), [C, A, B]);
    }

    #[test]
    fn unchanged_file_is_not_read_again_and_a_truncated_one_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("t.jsonl");
        append(&t, &format!("{}\n", link(A)));
        let scanner = PrScanner::default();
        let mut s = sessions(&t);
        scanner.apply(dir.path(), &mut s);
        // Poison the remembered state: an unchanged (len, mtime) must trust it.
        scanner.files.lock().unwrap().get_mut(&t).unwrap().urls = vec![B.into()];
        scanner.apply(dir.path(), &mut s);
        assert_eq!(urls_of(&s), [B]);

        std::fs::write(&t, format!("{}\n", link("https://github.com/a/b/pull/3"))).unwrap();
        scanner.apply(dir.path(), &mut s);
        assert_eq!(urls_of(&s), ["https://github.com/a/b/pull/3"]);
    }

    #[test]
    fn missing_transcript_and_forgotten_sessions_are_harmless() {
        let dir = tempfile::tempdir().unwrap();
        let scanner = PrScanner::default();
        let mut s = sessions(&dir.path().join("gone.jsonl"));
        scanner.apply(dir.path(), &mut s);
        assert!(s[0].0.prs.is_empty() && s[0].0.pr.is_none());
        scanner.apply(dir.path(), &mut []);
        assert!(scanner.files.lock().unwrap().is_empty());
    }

    #[test]
    fn caps_at_fifty_newest() {
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("t.jsonl");
        for n in 1..=60 {
            append(
                &t,
                &format!("{}\n", link(&format!("https://github.com/a/b/pull/{n}"))),
            );
        }
        let scanner = PrScanner::default();
        let mut s = sessions(&t);
        scanner.apply(dir.path(), &mut s);
        assert_eq!(s[0].0.prs.len(), MAX_PRS);
        assert_eq!(s[0].0.prs[0].number, 60);
        assert_eq!(s[0].0.prs[MAX_PRS - 1].number, 11);
    }

    #[test]
    fn enriches_from_the_status_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = format!(
            r#"{{"{A}":{{"number":1,"title":"Fix it","state":"DRAFT","checks":{{"passed":3,"failed":1,"pending":2}},"review":null}},
                "{B}":{{"number":22,"title":"Ship","state":"MERGED","checks":{{"passed":9,"failed":0,"pending":0}}}}}}"#
        );
        std::fs::write(dir.path().join(CACHE_FILE), cache).unwrap();
        let t = dir.path().join("t.jsonl");
        append(&t, &format!("{}\n{}\n{}\n", link(A), link(B), link(C)));
        let mut s = sessions(&t);
        PrScanner::default().apply(dir.path(), &mut s);
        let prs = &s[0].0.prs;
        assert_eq!(prs[0].url, C);
        assert_eq!((prs[0].title.as_str(), prs[0].state.as_str()), ("", ""));
        assert_eq!(prs[0].number, 3);
        assert_eq!(prs[1].state, "merged");
        assert_eq!(prs[1].checks_passed, 9);
        assert_eq!(prs[2].state, "draft");
        assert_eq!(prs[2].title, "Fix it");
        assert_eq!(
            (
                prs[2].checks_passed,
                prs[2].checks_failed,
                prs[2].checks_pending
            ),
            (3, 1, 2)
        );
        let badge = s[0].0.pr.as_ref().unwrap();
        assert_eq!((badge.number, badge.url.as_str()), (3, C));
    }

    #[test]
    fn prs_the_cache_does_not_know_are_looked_up_in_one_query() {
        use crate::fleet::claude::pr_status::tests::{calls, fake_gh, settle};
        use crate::fleet::claude::pr_status::PrStatus;
        let dir = tempfile::tempdir().unwrap();
        // The cache knows the oldest PR only (Claude Code stopped writing it).
        let cache = format!(r#"{{"{A}":{{"title":"Old","state":"MERGED"}}}}"#);
        std::fs::write(dir.path().join(CACHE_FILE), cache).unwrap();
        let t = dir.path().join("t.jsonl");
        append(&t, &format!("{}\n{}\n", link(A), link(B)));
        let answer = r#"{"data":{"repository":{"p22":{"number":22,"title":"Ship","state":"MERGED","isDraft":false}}}}"#;
        let gh = fake_gh(dir.path(), &format!("echo '{answer}'"));
        let scanner = PrScanner::with_lookups(|_, _, _| None, PrStatus::with_gh(gh));
        let mut s = sessions(&t);
        scanner.apply(dir.path(), &mut s);
        // Unknown for now, with no failure to show: the view shows a placeholder.
        let p = &s[0].0.prs[0];
        assert_eq!(
            (p.url.as_str(), p.title.as_str(), p.state.as_str()),
            (B, "", "")
        );
        assert_eq!(p.lookup_error, "");
        settle(&scanner.lookups);
        let mut s = sessions(&t);
        scanner.apply(dir.path(), &mut s);
        let got: Vec<(&str, &str)> = s[0]
            .0
            .prs
            .iter()
            .map(|p| (p.title.as_str(), p.state.as_str()))
            .collect();
        assert_eq!(got, [("Ship", "merged"), ("Old", "merged")]);
        assert_eq!(s[0].0.pr.as_ref().unwrap().state, "merged");
        // Only the PR the cache did not know was asked about, once.
        settle(&scanner.lookups);
        let c = calls(dir.path());
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(c[0].contains("p22:") && !c[0].contains("p1:"), "{}", c[0]);
    }

    #[test]
    fn each_profiles_prs_are_looked_up_with_its_own_signin() {
        use crate::fleet::claude::pr_status::tests::{gh_without_signin, settle, signed_in_as};
        use crate::fleet::claude::pr_status::PrStatus;
        let dir = tempfile::tempdir().unwrap();
        let answer = r#"{"data":{"repository":{"p22":{"number":22,"title":"Ship","state":"OPEN","isDraft":false}}}}"#;
        let gh = gh_without_signin(dir.path(), answer);
        std::fs::write(dir.path().join("good"), "made-up-1").unwrap();
        let profile = |name: &str, settings: &str| {
            let d = dir.path().join(name);
            std::fs::create_dir(&d).unwrap();
            std::fs::write(d.join("settings.json"), settings).unwrap();
            append(&d.join("t.jsonl"), &format!("{}\n", link(B)));
            let scanner = PrScanner::with_lookups(|_, _, _| None, PrStatus::with_gh(gh.clone()));
            (d, scanner)
        };
        let state = |(d, scanner): &(PathBuf, PrScanner)| {
            scanner.apply(d, &mut sessions(&d.join("t.jsonl")));
            settle(&scanner.lookups);
            let mut s = sessions(&d.join("t.jsonl"));
            scanner.apply(d, &mut s);
            settle(&scanner.lookups);
            let p = s[0].0.prs[0].clone();
            (p.state, p.lookup_error, signed_in_as(dir.path()))
        };
        let home = profile("home", r#"{"env": {"GH_TOKEN": "made-up-1"}}"#);
        let work = profile("work", r#"{"env": {}}"#);
        let (st, why, by) = state(&home);
        assert_eq!((st.as_str(), why.as_str()), ("open", ""));
        assert_eq!(by, ["none", "given"]);
        // The other profile has none, and is not lent the first one's.
        let (st, why, by) = state(&work);
        assert_eq!((st.as_str(), why.as_str()), ("", "gh not signed in"));
        assert_eq!(by, ["none"]);
        // Delivered to it too: asked at once.
        let env = r#"{"env": {"GH_TOKEN": "made-up-1"}}"#;
        std::fs::write(work.0.join("settings.json"), env).unwrap();
        assert_eq!(state(&work).0, "open");
    }

    #[test]
    fn a_branchs_prs_are_found_with_the_profiles_signin() {
        use crate::fleet::claude::pr_status::tests::{calls, gh_without_signin, signed_in_as};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("good"), "made-up-1").unwrap();
        let list = format!(
            r#"[{{"number":22,"html_url":"{B}","title":"Ship","state":"open","draft":true}}]"#
        );
        for (file, body) in [
            ("list", list.as_str()),
            ("project", r#"{"owner":{"login":"a"}}"#),
        ] {
            std::fs::write(dir.path().join(file), format!("HTTP/2.0 200 OK\n\n{body}")).unwrap();
        }
        let d = dir.path().display();
        let answer = format!(
            r#"'"$(case "$*" in (*pulls*) cat '{d}/list';; (*) cat '{d}/project';; esac)"'"#
        );
        let gh = gh_without_signin(dir.path(), &answer);
        let find = |t: Option<&str>| branch_prs_by(&gh, "a/b", "fix", t.map(Secret::new).as_ref());
        assert_eq!(find(None), None);
        assert_eq!(find(Some("made-up-0")), None);
        assert_eq!(find(Some("made-up-1")).unwrap()[0].state, "DRAFT");
        assert_eq!(
            signed_in_as(dir.path()),
            ["none", "none", "refused", "none", "given", "none", "given"]
        );
        let asked = calls(dir.path());
        assert!(!asked.join(" ").contains("made-up"));
        assert_eq!(
            asked.last().unwrap(),
            "api -i repos/a/b/pulls?head=a%3Afix&state=all&per_page=5"
        );
        // A failure is asked again at once when another sign-in is there, else after a while.
        let failed = BranchScan {
            checked: Instant::now(),
            failed: true,
            prs: vec![],
            signin: None,
        };
        assert!(!failed.stale(None));
        // None yet: soon again, which is free. Once there is one: later.
        let asked = |prs: Vec<BranchPr>, ago: u64| BranchScan {
            checked: Instant::now()
                .checked_sub(Duration::from_secs(ago))
                .unwrap(),
            failed: false,
            prs,
            signin: None,
        };
        let open = || {
            vec![BranchPr {
                state: "OPEN".into(),
                ..BranchPr::default()
            }]
        };
        assert!(!asked(vec![], 100).stale(None));
        assert!(asked(vec![], 130).stale(None));
        assert!(!asked(open(), 500).stale(None));
        assert!(asked(open(), 610).stale(None));
        assert!(failed.stale(Some(&Secret::new("made-up-1"))));
    }

    #[test]
    fn a_branchs_prs_are_read_again_for_free() {
        use crate::fleet::claude::gh_rest::tests::gh_with_tags;
        use crate::fleet::claude::pr_status::tests::calls;
        let dir = tempfile::tempdir().unwrap();
        let row = |n: u64, state: &str, merged: &str| {
            format!(
                r#"{{"number":{n},"html_url":"https://github.com/a/b/pull/{n}","title":"T","state":"{state}","draft":false,"merged_at":{merged}}}"#
            )
        };
        let list = format!(
            "[{},{},{}]",
            row(3, "open", "null"),
            row(2, "closed", r#""2026-12-01T00:00:00Z""#),
            row(1, "closed", "null")
        );
        let gh = gh_with_tags(dir.path(), &list);
        let first = branch_prs_by(&gh, "a/b", "feat/x#1&y", None).unwrap();
        let states: Vec<_> = first.iter().map(|p| p.state.as_str()).collect();
        assert_eq!(states, ["OPEN", "MERGED", "CLOSED"]);
        assert_eq!(first[0].url, "https://github.com/a/b/pull/3");
        assert_eq!(
            branch_prs_by(&gh, "a/b", "feat/x#1&y", None),
            Some(first),
            "the same from what it had"
        );
        let c = calls(dir.path());
        assert!(c[1].contains("head=Now%3Afeat/x%231%26y&"), "{}", c[1]);
        assert!(c[2].contains("If-None-Match"), "{}", c[2]);
    }

    #[test]
    fn a_failed_lookup_says_why_on_the_unknown_prs() {
        use crate::fleet::claude::pr_status::tests::{fake_gh, settle};
        use crate::fleet::claude::pr_status::PrStatus;
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("t.jsonl");
        append(&t, &format!("{}\n", link(B)));
        let gh = fake_gh(dir.path(), "echo 'gh: API rate limit exceeded' >&2; exit 1");
        let scanner = PrScanner::with_lookups(|_, _, _| None, PrStatus::with_gh(gh));
        scanner.apply(dir.path(), &mut sessions(&t));
        settle(&scanner.lookups);
        let mut s = sessions(&t);
        scanner.apply(dir.path(), &mut s);
        assert_eq!(s[0].0.prs[0].lookup_error, "rate limited");
    }

    #[test]
    fn the_status_cache_is_reparsed_only_when_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(CACHE_FILE);
        let scanner = PrScanner::default();
        assert!(scanner.status_cache(dir.path()).is_empty());
        std::fs::write(&file, format!(r#"{{"{A}":{{"title":"One"}}}}"#)).unwrap();
        let first = scanner.status_cache(dir.path());
        assert_eq!(first[A].title, "One");
        assert!(Arc::ptr_eq(&first, &scanner.status_cache(dir.path())));
        std::fs::write(&file, format!(r#"{{"{A}":{{"title":"Two!"}}}}"#)).unwrap();
        assert_eq!(scanner.status_cache(dir.path())[A].title, "Two!");
        std::fs::remove_file(&file).unwrap();
        assert!(scanner.status_cache(dir.path()).is_empty());
    }

    #[test]
    fn folders_of_sessions_that_are_gone_are_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let scanner = PrScanner::default();
        let session = |dir: &str| {
            let mut s = SessionInfo::default();
            (s.cwd, s.project_dir) = (dir.to_owned(), dir.to_owned());
            (s, None)
        };
        scanner.apply(
            dir.path(),
            &mut [session("/nowhere/a"), session("/nowhere/b")],
        );
        assert_eq!(scanner.repos.lock().unwrap().len(), 2);
        assert_eq!(scanner.projects.lock().unwrap().len(), 2);
        scanner.apply(dir.path(), &mut [session("/nowhere/b")]);
        let repos = scanner.repos.lock().unwrap();
        assert_eq!(repos.keys().collect::<Vec<_>>(), ["/nowhere/b"]);
        assert_eq!(scanner.projects.lock().unwrap().len(), 1);
    }

    /// The next run is counted from the last line, so one that didn't happen stays in the past.
    #[test]
    fn a_routine_says_when_it_is_to_run_next() {
        use crate::fleet::claude::activity::tests::lines::{create, delete, result};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let scanner = PrScanner::with_lookup(|_, _, _| None);
        let runs_at = || {
            let mut s = sessions(&path);
            scanner.apply(dir.path(), &mut s);
            s[0].0.runs_at
        };
        let wrote = |at: u64, lines: &[String]| {
            append(&path, &format!("{}\n", lines.join("\n")));
            let at = std::time::UNIX_EPOCH + Duration::from_millis(at);
            let file = File::options().append(true).open(&path).unwrap();
            file.set_modified(at).unwrap();
        };
        let start = 1_800_000_000_000;
        let said = "Scheduled recurring job aaaa1111 (*/10 * * * *).";
        wrote(
            start + 1000,
            &[
                create("u1", "*/10 * * * *"),
                result("u1", said, None, false),
            ],
        );
        assert_eq!(runs_at(), Some(start + 600_000));
        assert_eq!(runs_at(), Some(start + 600_000), "nothing new");
        wrote(start + 601_000, &["{}".into()]);
        assert_eq!(runs_at(), Some(start + 1_200_000), "it ran");
        let gone = "Cancelled job aaaa1111.";
        wrote(
            start + 602_000,
            &[delete("u2", "aaaa1111"), result("u2", gone, None, false)],
        );
        assert_eq!(runs_at(), None);
    }

    /// A sleeping session has no process whose activity could tell.
    #[test]
    fn a_sleeping_sessions_schedule_is_told_from_its_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let scanner = PrScanner::default();
        let look = |known: Option<bool>, path: &Path| {
            let info = SessionInfo {
                scheduled: known,
                ..Default::default()
            };
            let mut s = [(info, Some(path.to_owned()))];
            scanner.apply(dir.path(), &mut s);
            s[0].0.scheduled
        };
        let call = |id: &str, name: &str, input: serde_json::Value| {
            serde_json::json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": id, "name": name, "input": input}]}})
        };
        let result = |id: &str, text: &str| {
            serde_json::json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": id, "content": text}]}})
        };
        let mut text = "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n".to_owned();
        std::fs::write(&path, &text).unwrap();
        assert_eq!(look(None, &path), Some(false));
        assert_eq!(look(Some(true), &path), Some(true), "its job file says so");
        let set = call(
            "t1",
            "CronCreate",
            serde_json::json!({"cron": "0 9 14 1 *", "prompt": "look", "recurring": false}),
        );
        let done = result("t1", "Scheduled one-shot job 0c0a8e34 (0 9 14 1 *)");
        text += &format!("{set}\n{done}\n");
        std::fs::write(&path, &text).unwrap();
        assert_eq!(look(None, &path), Some(true));
        let cancel = call("t2", "CronDelete", serde_json::json!({"id": "0c0a8e34"}));
        text += &format!("{cancel}\n{}\n", result("t2", "Cancelled job 0c0a8e34."));
        std::fs::write(&path, &text).unwrap();
        assert_eq!(look(None, &path), Some(false));
        // A loop that paces itself, until it says that it is over.
        for (stop, has) in [(false, true), (true, false), (false, true)] {
            let input = match stop {
                true => serde_json::json!({"stop": true}),
                false => serde_json::json!({"delaySeconds": 1200, "prompt": "go on"}),
            };
            text += &format!("{}\n", call("t3", "ScheduleWakeup", input));
            std::fs::write(&path, &text).unwrap();
            assert_eq!(look(None, &path), Some(has), "{stop}");
        }
        assert_eq!(look(None, &dir.path().join("gone.jsonl")), None, "unread");
    }

    #[test]
    fn state_mapping_and_bad_cache() {
        for (raw, want) in [
            ("OPEN", "open"),
            ("MERGED", "merged"),
            ("CLOSED", "closed"),
            ("DRAFT", "draft"),
            ("closed", "closed"),
            ("WEIRD", ""),
            ("", ""),
        ] {
            assert_eq!(map_state(raw), want, "{raw}");
        }
        assert!(parse_cache("nope").is_empty());
        assert!(parse_cache("[1]").is_empty());
        let odd = parse_cache(r#"{"u":{"checks":"x","title":5}}"#);
        assert_eq!(odd["u"], CacheEntry::default());
    }
}
