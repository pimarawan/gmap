use crate::analysis::{self, Analysis, Coupling, Rank, Settings};
use crate::cache::{Kind, RawChange};
use crate::filter::{self, PathFilter};
use crate::history::{self, History};
use crate::paint::{self, Rgb};
use crate::time;
use anyhow::{bail, Context, Result};
use gix::bstr::ByteSlice;
use gix::ObjectId;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::Path;

/// What to review.
pub enum Target {
    /// `BASE`, `BASE..HEAD`, or nothing for the branch since it left the default branch.
    Range(Option<String>),
    /// The index against HEAD, for a pre-commit hook.
    Staged,
}

/// The change under review, as it would land.
pub struct Change {
    /// "main..HEAD" or "staged changes".
    pub label: String,
    /// History is read up to here, so the change is not evidence about itself.
    pub base: ObjectId,
    pub files: Vec<RawChange>,
    /// (name, email) of whoever made it.
    pub authors: Vec<(String, String)>,
    pub commits: usize,
}

pub fn read_change(dir: &Path, target: &Target) -> Result<Change> {
    let repo = gix::discover(dir).with_context(|| format!("{} is not inside a git repository", dir.display()))?;
    let head = repo.head_commit().context("the repository has no commits yet")?;
    match target {
        Target::Staged => staged(&repo, head.id),
        Target::Range(spec) => {
            let (base_name, head_name) = match spec.as_deref() {
                Some(s) if s.contains("..") => {
                    let (a, b) = s.split_once("..").unwrap();
                    (a.to_string(), if b.is_empty() { "HEAD".to_string() } else { b.to_string() })
                }
                Some(s) => (s.to_string(), "HEAD".to_string()),
                None => (default_base(&repo, head.id)?, "HEAD".to_string()),
            };
            let commit = |name: &str| -> Result<ObjectId> {
                Ok(repo
                    .rev_parse_single(name)
                    .with_context(|| format!("no revision '{name}'"))?
                    .object()?
                    .peel_to_commit()
                    .with_context(|| format!("'{name}' is not a commit"))?
                    .id)
            };
            let tip = commit(&head_name)?;
            let other = commit(&base_name)?;
            let no_common = || format!("{base_name} and {head_name} have no common history");
            let base = repo.merge_base(other, tip).with_context(no_common)?.with_context(no_common)?.detach();
            if base == tip {
                bail!("nothing to review: {head_name} has no commits that {base_name} lacks (try --staged)");
            }
            let mut authors = Vec::new();
            let mut commits = 0;
            for info in repo.rev_walk([tip]).with_hidden([base]).all()? {
                let info = info?;
                if info.parent_ids.len() > 1 {
                    continue;
                }
                commits += 1;
                let c = repo.find_commit(info.id)?;
                let c = c.decode()?;
                let a = c.author()?;
                let who = (a.name.to_str_lossy().into_owned(), a.email.to_str_lossy().into_owned());
                if !authors.contains(&who) {
                    authors.push(who);
                }
            }
            let old = repo.find_commit(base)?.tree_id()?.detach();
            let new = repo.find_commit(tip)?.tree_id()?.detach();
            Ok(Change {
                label: format!("{base_name}..{head_name}"),
                base,
                files: history::diff_trees(&repo, old, new)?,
                authors,
                commits,
            })
        }
    }
}

/// The branch this one most likely forked from: the remote's default, then
/// the usual names. One that points at HEAD itself has nothing to compare.
fn default_base(repo: &gix::Repository, head: ObjectId) -> Result<String> {
    let candidates = [
        ("refs/remotes/origin/HEAD", "origin/HEAD"),
        ("refs/heads/main", "main"),
        ("refs/heads/master", "master"),
        ("refs/remotes/origin/main", "origin/main"),
        ("refs/remotes/origin/master", "origin/master"),
        ("refs/heads/trunk", "trunk"),
    ];
    for (full, short) in candidates {
        let Ok(Some(mut r)) = repo.try_find_reference(full) else { continue };
        let Ok(id) = r.peel_to_id() else { continue };
        if id.detach() != head {
            return Ok(short.to_string());
        }
    }
    bail!("nothing to review: no default branch differs from HEAD. Name a base (gmap review main) or use --staged")
}

fn staged(repo: &gix::Repository, head: ObjectId) -> Result<Change> {
    let tree = repo.find_commit(head)?.tree()?;
    let mut rec = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut rec)?;
    let mut before: HashMap<String, ObjectId> = rec
        .records
        .into_iter()
        .filter(|e| e.mode.is_blob())
        .map(|e| (e.filepath.to_str_lossy().into_owned(), e.oid))
        .collect();
    let index = repo.index_or_empty()?;
    let mut files = Vec::new();
    for e in index.entries() {
        if e.stage_raw() != 0 || !e.mode.to_tree_entry_mode().is_some_and(|m| m.is_blob()) {
            continue;
        }
        let path = e.path(&index).to_str_lossy().into_owned();
        match before.remove(&path) {
            Some(old) if old == e.id => {}
            Some(old) => files.push(measure(repo, Kind::Modify, path, Some(old), Some(e.id))?),
            None => files.push(measure(repo, Kind::Add, path, None, Some(e.id))?),
        }
    }
    for (path, old) in before {
        files.push(measure(repo, Kind::Delete, path, Some(old), None)?);
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let authors = match repo.committer() {
        Some(Ok(sig)) => vec![(sig.name.to_str_lossy().into_owned(), sig.email.to_str_lossy().into_owned())],
        _ => Vec::new(),
    };
    Ok(Change { label: "staged changes".into(), base: head, files, authors, commits: 0 })
}

fn measure(
    repo: &gix::Repository,
    kind: Kind,
    path: String,
    old: Option<ObjectId>,
    new: Option<ObjectId>,
) -> Result<RawChange> {
    let read = |id: Option<ObjectId>| -> Result<Vec<u8>> {
        Ok(match id {
            Some(id) => repo.find_blob(id)?.data.clone(),
            None => Vec::new(),
        })
    };
    let (a, b) = (read(old)?, read(new)?);
    let binary = history::is_binary(&a) || history::is_binary(&b);
    let (added, deleted) = if binary { (0, 0) } else { history::line_diff(&a, &b) };
    Ok(RawChange { kind, path, old: None, added, deleted, binary })
}

pub struct Missing {
    pub path: String,
    /// The changed file that predicts it.
    pub because: String,
    pub shared: u32,
    pub of: u32,
}

pub struct Reviewer {
    pub name: String,
    pub email: String,
    pub knows: usize,
}

pub struct Note {
    pub path: String,
    pub text: String,
}

pub struct Review {
    pub label: String,
    pub commits: usize,
    pub authors: Vec<String>,
    pub files: usize,
    pub added: u64,
    pub deleted: u64,
    pub folders: usize,
    /// Share of past commits that were smaller, and that touched fewer folders.
    pub size_rank: f64,
    pub spread_rank: f64,
    pub new_files: usize,
    pub missing: Vec<Missing>,
    pub reviewers: Vec<Reviewer>,
    /// Changed files with a history worth knowing about, most important first.
    pub notes: Vec<Note>,
    /// Notes left out to keep the list short.
    pub more_notes: usize,
    /// The change is too broad to guess what it left out.
    pub too_broad: bool,
    /// Files with history that none of the authors has changed before, and how many have history.
    pub unfamiliar: (usize, usize),
    /// The authors have no commits in the repository at all.
    pub newcomer: bool,
    /// Nobody else qualifies to review, but the authors themselves know these files.
    pub authors_know: bool,
    /// Nothing changed at all, as opposed to nothing gmap looks at.
    pub empty: bool,
    /// Which of the risk signals fired.
    pub signals: Vec<&'static str>,
}

pub const SIGNALS: usize = 7;
/// Changes touching more files than this get no "probably missing" guesses.
const MAX_FOCUSED: usize = 15;
const MAX_NOTES: usize = 8;

impl Review {
    pub fn level(&self) -> &'static str {
        match self.signals.len() {
            0 | 1 => "low",
            2 | 3 => "medium",
            _ => "high",
        }
    }
}

/// Look at a change the way Kamei et al. ("A large-scale empirical study of
/// just-in-time quality assurance", TSE 2013) found worth looking at: how big
/// and how spread out it is next to this repository's own history, and how
/// familiar its authors are with what they touched. Add what history knows
/// about the files themselves, the files that usually change with them
/// (Zimmermann et al., "Mining version histories to guide software changes",
/// ICSE 2004), and who knows them well enough to review.
pub fn review(h: &History, a: &Analysis, cp: &Coupling, change: &Change, filter: &PathFilter, s: &Settings) -> Review {
    let counted = |p: &str| !filter.excludes(p) && (!s.code_only || filter::is_code(p));
    struct Touched<'a> {
        path: &'a str,
        file: Option<usize>,
        /// The change deletes it, so there is nothing left to look at twice.
        removed: bool,
    }
    let mut touched = Vec::new();
    let (mut added, mut deleted) = (0u64, 0u64);
    for rc in change.files.iter().filter(|rc| counted(&rc.path)) {
        let before = match rc.kind {
            Kind::Add => None,
            Kind::Rename => rc.old.as_deref(),
            _ => Some(rc.path.as_str()),
        };
        let file = before.and_then(|p| h.path_id(p)).and_then(|p| a.file_index(p));
        touched.push(Touched { path: &rc.path, file, removed: rc.kind == Kind::Delete });
        added += rc.added as u64;
        deleted += rc.deleted as u64;
    }
    let folders = folders(touched.iter().map(|t| t.path));

    // Size and spread against every past commit, counted the same way.
    let mut sizes = Vec::with_capacity(a.commits.len());
    let mut spreads = Vec::with_capacity(a.commits.len());
    for &ci in &a.commits {
        let changes: Vec<&history::Change> =
            h.changes(&h.commits[ci as usize]).iter().filter(|c| counted(&h.paths[c.path as usize])).collect();
        if changes.is_empty() {
            continue;
        }
        sizes.push(changes.iter().map(|c| (c.added + c.deleted) as u64).sum::<u64>());
        spreads.push(folders_of(changes.iter().map(|c| h.paths[c.path as usize].as_str())));
    }
    let below = |v: &[u64], x: u64| {
        if v.is_empty() {
            0.0
        } else {
            v.iter().filter(|&&y| y < x).count() as f64 / v.len() as f64
        }
    };
    let size_rank = below(&sizes, added + deleted);
    let spread_rank = below(&spreads, folders as u64);

    let authors: Vec<u32> = change.authors.iter().filter_map(|(n, e)| h.find_person(n, e)).collect();
    let names: Vec<String> = change.authors.iter().map(|(n, _)| n.clone()).collect();
    let ids: HashSet<usize> = touched.iter().filter_map(|t| t.file).collect();

    // Files that usually change with these but were left alone. A sweeping
    // change touches so much that the guesses turn into noise.
    let too_broad = touched.len() > MAX_FOCUSED;
    let missing: Vec<Missing> = if too_broad {
        Vec::new()
    } else {
        guess(&rules(cp, &GUESSING), &ids, GUESSING.top)
            .into_iter()
            .map(|(to, _, from, shared, of)| Missing {
                path: h.paths[a.files[to].path as usize].clone(),
                because: h.paths[a.files[from].path as usize].clone(),
                shared,
                of,
            })
            .collect()
    };

    // Who knows these files: their owners first, then anyone with a real share of the commits.
    let mut score: HashMap<u32, (f64, usize)> = HashMap::new();
    for &i in &ids {
        let f = &a.files[i];
        for &(p, n) in &f.authors {
            let share = n as f64 / f.revs.max(1) as f64;
            let owner = f.owners.contains(&p);
            if owner || share >= 0.25 {
                let e = score.entry(p).or_default();
                e.0 += share + owner as u8 as f64;
                e.1 += 1;
            }
        }
    }
    let authors_know = score.keys().any(|p| authors.contains(p));
    let mut reviewers: Vec<(u32, f64, usize)> = score
        .into_iter()
        .filter(|(p, _)| !authors.contains(p) && a.person(*p).is_some_and(|s| s.active))
        .map(|(p, (sc, k))| (p, sc, k))
        .collect();
    reviewers.sort_by(|x, y| y.1.total_cmp(&x.1).then(x.0.cmp(&y.0)));
    let reviewers: Vec<Reviewer> = reviewers
        .into_iter()
        .take(3)
        .map(|(p, _, knows)| Reviewer {
            name: h.people[p as usize].name.clone(),
            email: h.people[p as usize].email.clone(),
            knows,
        })
        .collect();

    // What history says about each changed file.
    let ranked = a.hotspots(Rank::Changes);
    let top = (ranked.len() / 20).clamp(5, 25).min(ranked.len());
    let rank_of: HashMap<usize, usize> = ranked[..top].iter().enumerate().map(|(k, &i)| (i, k + 1)).collect();
    let mut notes: Vec<(f64, Note)> = Vec::new();
    let (mut hot, mut fixed, mut orphaned) = (false, false, false);
    for t in touched.iter().filter(|t| !t.removed) {
        let Some(i) = t.file else { continue };
        let f = &a.files[i];
        let mut said = Vec::new();
        // A top hotspot counts most, then repeated fixes, then lost knowledge.
        let mut weight = 0.0;
        if let Some(&r) = rank_of.get(&i) {
            said.push(format!("hotspot #{r} of {}", ranked.len()));
            weight += 3.0 - r as f64 / top as f64;
            hot = true;
        }
        if f.recent_fixes >= 2 {
            said.push(format!("{} bug fixes in the last year", f.recent_fixes));
            weight += 1.0 + f.recent_fixes as f64 / 10.0;
            fixed = true;
        }
        if !f.owners.is_empty() && f.owners.iter().all(|&o| a.person(o).is_some_and(|p| !p.active)) {
            let o = f.owners[0];
            let gone = a.person(o).map_or(0, |p| a.now - p.last);
            said.push(format!(
                "nobody active knows it; {} last committed {} ago",
                h.people[o as usize].name,
                time::span(gone)
            ));
            weight += 1.0;
            orphaned = true;
        }
        if !said.is_empty() {
            notes.push((weight, Note { path: t.path.to_string(), text: said.join("; ") }));
        }
    }
    notes.sort_by(|x, y| y.0.total_cmp(&x.0).then(x.1.path.cmp(&y.1.path)));
    let more_notes = notes.len().saturating_sub(MAX_NOTES);
    let notes: Vec<Note> = notes.into_iter().take(MAX_NOTES).map(|(_, n)| n).collect();

    let with_history: Vec<&analysis::FileStat> = ids.iter().map(|&i| &a.files[i]).filter(|f| f.revs > 0).collect();
    let unfamiliar = with_history.iter().filter(|f| !f.authors.iter().any(|(p, _)| authors.contains(p))).count();
    let newcomer = authors.is_empty() && !change.authors.is_empty();

    let mut signals = Vec::new();
    if !missing.is_empty() {
        signals.push("co-change");
    }
    if touched.len() >= 3 && size_rank >= 0.9 {
        signals.push("large");
    }
    if folders >= 2 && spread_rank >= 0.9 {
        signals.push("spread");
    }
    if hot {
        signals.push("hotspot");
    }
    if fixed {
        signals.push("bug-prone");
    }
    if orphaned {
        signals.push("orphaned");
    }
    if with_history.len() >= 2 && unfamiliar * 2 > with_history.len() {
        signals.push("unfamiliar");
    }

    Review {
        label: change.label.clone(),
        commits: change.commits,
        authors: names,
        files: touched.len(),
        added,
        deleted,
        folders,
        size_rank,
        spread_rank,
        new_files: touched.iter().filter(|t| t.file.is_none()).count(),
        missing,
        reviewers,
        notes,
        more_notes,
        too_broad,
        unfamiliar: (unfamiliar, with_history.len()),
        newcomer,
        authors_know,
        empty: change.files.is_empty(),
        signals,
    }
}

/// How well "probably missing" would have done on this repository, measured
/// the way Zimmermann et al. evaluated ROSE: learn from the older commits,
/// then for each focused newer commit hide one changed file at a time and see
/// whether it is predicted from the others.
pub struct Backtest {
    pub trained_on: usize,
    pub tested: usize,
    /// Queries: one per hidden file.
    pub queries: usize,
    /// Queries where gmap suggested anything at all.
    pub answered: usize,
    /// Queries where the hidden file was among the suggestions.
    pub hits: usize,
    pub suggestions: usize,
    pub cutoff: i64,
}

/// How "probably missing" turns coupling into guesses.
#[derive(Clone, Copy, Debug)]
pub struct Guessing {
    /// Of the commits that changed the file you touched, the share that also changed the guess.
    pub confidence: f64,
    pub min_shared: u32,
    /// Learn only from this much history before the change; old habits fade.
    pub recent: Option<i64>,
    /// At most this many guesses per change.
    pub top: usize,
}

/// Chosen by `review --backtest` on tokio, ripgrep and git: requiring five
/// shared commits and keeping the three strongest guesses raised the share of
/// guesses that were right from about 13% to about 20% while still speaking up
/// on a fifth to a third of changes. Learning from only recent history did
/// not help consistently.
pub const GUESSING: Guessing = Guessing { confidence: 0.6, min_shared: 5, recent: None, top: 3 };

/// Directional rules `from -> to` with their confidence, from significant pairs.
fn rules(cp: &Coupling, g: &Guessing) -> HashMap<usize, Vec<(usize, f64, u32, u32)>> {
    let mut rules: HashMap<usize, Vec<(usize, f64, u32, u32)>> = HashMap::new();
    for p in cp.pairs.iter().filter(|p| p.shared >= g.min_shared) {
        for (from, to, revs) in [(p.a, p.b, p.revs_a), (p.b, p.a, p.revs_b)] {
            let confidence = if revs == 0 { 0.0 } else { p.shared as f64 / revs as f64 };
            if confidence >= g.confidence {
                rules.entry(from).or_default().push((to, confidence, p.shared, revs));
            }
        }
    }
    rules
}

/// Files the rules expect alongside `set` but that `set` lacks, strongest first:
/// (file, confidence, the file it follows from, shared commits, that file's commits).
fn guess(
    rules: &HashMap<usize, Vec<(usize, f64, u32, u32)>>,
    set: &HashSet<usize>,
    top: usize,
) -> Vec<(usize, f64, usize, u32, u32)> {
    let mut best: HashMap<usize, (f64, usize, u32, u32)> = HashMap::new();
    for &from in set {
        for &(to, c, shared, revs) in rules.get(&from).into_iter().flatten() {
            if set.contains(&to) {
                continue;
            }
            if best.get(&to).is_none_or(|b| c > b.0) {
                best.insert(to, (c, from, shared, revs));
            }
        }
    }
    let mut v: Vec<(usize, f64, usize, u32, u32)> = best.into_iter().map(|(t, (c, f, s, r))| (t, c, f, s, r)).collect();
    v.sort_by(|x, y| y.1.total_cmp(&x.1).then(y.3.cmp(&x.3)).then(x.0.cmp(&y.0)));
    v.truncate(top);
    v
}

pub fn backtest(h: &History, filter: &PathFilter, s: &Settings, split: f64) -> Backtest {
    backtest_with(h, filter, s, split, &GUESSING)
}

pub fn backtest_with(h: &History, filter: &PathFilter, s: &Settings, split: f64, g: &Guessing) -> Backtest {
    let human: Vec<usize> = (0..h.commits.len())
        .filter(|&i| {
            let c = &h.commits[i];
            !c.ignored && !c.partial && (s.bots || !h.people[c.author as usize].bot)
        })
        .collect();
    // Commits are newest first: the first `split` of them are the test, the rest teach.
    let cut = ((human.len() as f64) * split).round() as usize;
    let cutoff = human.get(cut).map_or(i64::MIN, |&i| h.commits[i].time + 1);
    let since = g.recent.map(|r| cutoff - r).or(s.since);
    let train = Settings { until: Some(cutoff), since, author: None, prefix: s.prefix.clone(), ..*s };
    let a = analysis::analyze(h, filter, &train);
    let cp = analysis::coupling(h, &a, s.max_changeset, 3);
    let rules = rules(&cp, g);

    let mut out =
        Backtest { trained_on: a.commits.len(), tested: 0, queries: 0, answered: 0, hits: 0, suggestions: 0, cutoff };
    for &ci in human.iter().take(cut) {
        let c = &h.commits[ci];
        let mut set: Vec<usize> =
            h.changes(c).iter().filter(|ch| ch.kind != Kind::Add).filter_map(|ch| a.file_index(ch.path)).collect();
        set.sort_unstable();
        set.dedup();
        if set.len() < 2 || set.len() > MAX_FOCUSED {
            continue;
        }
        out.tested += 1;
        for &hidden in &set {
            out.queries += 1;
            let rest: HashSet<usize> = set.iter().copied().filter(|&x| x != hidden).collect();
            let guesses = guess(&rules, &rest, g.top);
            if !guesses.is_empty() {
                out.answered += 1;
                out.suggestions += guesses.len();
                out.hits += guesses.iter().any(|x| x.0 == hidden) as usize;
            }
        }
    }
    out
}

pub fn backtest_text(b: &Backtest, out: &mut impl Write) -> io::Result<()> {
    // Percentages over a handful of commits would look like a verdict and mean nothing.
    if b.tested < 20 {
        return writeln!(
            out,
            "Not enough history to measure this: {} {} to learn from, then {} focused {} to test on.\n\
             It needs a few hundred commits.",
            paint::thousands(b.trained_on as u64),
            if b.trained_on == 1 { "commit" } else { "commits" },
            b.tested,
            if b.tested == 1 { "commit" } else { "commits" },
        );
    }
    let pct = |x: usize, of: usize| if of == 0 { 0.0 } else { 100.0 * x as f64 / of as f64 };
    writeln!(out, "Learned from {} commits up to {}.", paint::thousands(b.trained_on as u64), time::date(b.cutoff))?;
    writeln!(
        out,
        "Tested on {} later commits of 2 to {MAX_FOCUSED} files, hiding each changed file in turn: {} tries.",
        paint::thousands(b.tested as u64),
        paint::thousands(b.queries as u64)
    )?;
    writeln!(out)?;
    writeln!(out, "  found the hidden file    {:>5.1}%  of tries", pct(b.hits, b.queries))?;
    writeln!(out, "  said anything            {:>5.1}%  of tries", pct(b.answered, b.queries))?;
    writeln!(out, "  right when it spoke      {:>5.1}%  of those", pct(b.hits, b.answered))?;
    writeln!(out, "  suggestions that were it {:>5.1}%", pct(b.hits, b.suggestions))
}

fn folders<'a>(paths: impl Iterator<Item = &'a str>) -> usize {
    folders_of(paths) as usize
}

fn folders_of<'a>(paths: impl Iterator<Item = &'a str>) -> u64 {
    paths.map(|p| p.rsplit_once('/').map_or("", |(d, _)| d)).collect::<HashSet<_>>().len() as u64
}

/// A GitHub login from a noreply address like `123+name@users.noreply.github.com`.
pub fn github_login(email: &str) -> Option<&str> {
    let user = email.strip_suffix("@users.noreply.github.com")?;
    let user = user.split_once('+').map_or(user, |(_, u)| u);
    (!user.is_empty()).then_some(user)
}

fn files_word(n: usize) -> &'static str {
    if n == 1 {
        "file"
    } else {
        "files"
    }
}

fn summary(r: &Review) -> String {
    let size = if r.size_rank >= 0.995 {
        "Larger than any past commit.".to_string()
    } else if r.size_rank >= 0.5 {
        format!("Larger than {:.0}% of past commits.", r.size_rank * 100.0)
    } else {
        "Smaller than most past commits.".to_string()
    };
    format!(
        "{} {}, +{} -{}, in {} {}. {size}",
        r.files,
        files_word(r.files),
        paint::thousands(r.added),
        paint::thousands(r.deleted),
        r.folders,
        if r.folders == 1 { "folder" } else { "folders" },
    )
}

/// What to say when there is nobody to suggest.
fn no_reviewers(r: &Review) -> &'static str {
    if r.authors_know {
        "Only the authors of this change know these files well."
    } else {
        "Nobody active knows these files well."
    }
}

fn nothing(r: &Review) -> &'static str {
    match (r.empty, r.label == "staged changes") {
        (true, true) => "Nothing is staged.",
        (true, false) => "No files changed.",
        _ => "No source files changed. (--all looks at every file.)",
    }
}

fn familiarity(r: &Review) -> Option<String> {
    let who = match r.authors.as_slice() {
        [] => return None,
        [one] => one.clone(),
        _ => "The authors".to_string(),
    };
    if r.newcomer {
        return Some(format!("{who} has no earlier commits here."));
    }
    let (n, of) = r.unfamiliar;
    (r.signals.contains(&"unfamiliar")).then(|| format!("{who} has not changed {n} of these {of} files before."))
}

pub fn text(r: &Review, color: bool, width: usize, out: &mut impl Write) -> io::Result<()> {
    let paint =
        |c: Rgb, s: &str| if color { format!("\x1b[38;2;{};{};{}m{s}\x1b[0m", c.0, c.1, c.2) } else { s.to_string() };
    let dim = |s: &str| if color { format!("\x1b[2m{s}\x1b[0m") } else { s.to_string() };
    let bold = |s: &str| if color { format!("\x1b[1m{s}\x1b[0m") } else { s.to_string() };
    let longest = r
        .missing
        .iter()
        .map(|m| paint::width(&m.path))
        .chain(r.notes.iter().map(|n| paint::width(&n.path)))
        .chain(r.reviewers.iter().map(|p| paint::width(&p.name)))
        .max()
        .unwrap_or(20);
    let cw = longest.clamp(20, if width == usize::MAX { 60 } else { (width / 2).clamp(20, 60) });
    let col = |s: &str| paint::fit(&paint::tail(s, cw), cw);
    let rest = |used: usize| if width == usize::MAX { usize::MAX / 2 } else { width.saturating_sub(used).max(20) };
    // A path and what to say about it: side by side when they fit, otherwise
    // the explanation goes on its own line under the path rather than being cut.
    let item = |path: &str, text: &str| {
        if width == usize::MAX || cw + 6 + paint::width(text) <= width {
            format!("    {}  {}", col(path), dim(text))
        } else {
            let p = paint::tail(path, width.saturating_sub(4).max(10));
            format!("    {p}\n      {}", dim(&paint::head(text, rest(6))))
        }
    };

    let by = match r.authors.as_slice() {
        [] => String::new(),
        [a] => format!(" by {a}"),
        [a, ..] => format!(" by {a} and {} others", r.authors.len() - 1),
    };
    let commits = match r.commits {
        0 => by,
        1 => format!(", 1 commit{by}"),
        n => format!(", {n} commits{by}"),
    };
    writeln!(out, "{}  {}{}", bold("gmap review"), r.label, dim(&commits))?;
    writeln!(out)?;
    if r.files == 0 {
        return writeln!(out, "  {}", nothing(r));
    }
    writeln!(out, "  {}", summary(r))?;
    if r.new_files > 0 {
        writeln!(out, "  {}", dim(&format!("{} new {} with no history yet.", r.new_files, files_word(r.new_files))))?;
    }

    if r.too_broad {
        writeln!(out, "  {}", dim("Too broad a change to guess what it left out."))?;
    }
    if !r.missing.is_empty() {
        writeln!(out)?;
        writeln!(out, "  {}", paint((255, 170, 60), "usually changes with these"))?;
        for m in &r.missing {
            let why = format!("changed in {} of the {} commits that changed {}", m.shared, m.of, m.because);
            writeln!(out, "{}", item(&m.path, &why))?;
        }
    }

    writeln!(out)?;
    writeln!(out, "  {}", paint((255, 170, 60), "ask"))?;
    if r.reviewers.is_empty() {
        writeln!(out, "    {}", dim(no_reviewers(r)))?;
    }
    for p in &r.reviewers {
        writeln!(out, "    {}  {}", col(&p.name), dim(&format!("knows {} of the {} files", p.knows, r.files)))?;
    }

    let fam = familiarity(r);
    if !r.notes.is_empty() || fam.is_some() {
        writeln!(out)?;
        writeln!(out, "  {}", paint((255, 170, 60), "worth a second look"))?;
        for n in &r.notes {
            writeln!(out, "{}", item(&n.path, &n.text))?;
        }
        if r.more_notes > 0 {
            writeln!(out, "    {}", dim(&format!("and {} more", r.more_notes)))?;
        }
        if let Some(f) = fam {
            writeln!(out, "    {f}")?;
        }
    }

    writeln!(out)?;
    let level = r.level();
    let c = match level {
        "low" => (90, 200, 120),
        "medium" => (255, 170, 60),
        _ => (235, 100, 100),
    };
    let which = if r.signals.is_empty() { String::new() } else { format!(" ({})", r.signals.join(", ")) };
    writeln!(
        out,
        "  risk {}  {}",
        paint(c, &bold(level)),
        dim(&format!("{} of {SIGNALS} signals{which}", r.signals.len()))
    )
}

/// For a pull request comment. The first line marks it, so a bot can find and update its own comment.
pub fn markdown(r: &Review, mention: bool, out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "<!-- gmap-review -->")?;
    if r.files == 0 {
        writeln!(out, "**gmap review**: {}", nothing(r))?;
        return Ok(());
    }
    writeln!(out, "### gmap review: {} risk\n", r.level())?;
    writeln!(out, "{}", summary(r))?;
    if r.new_files > 0 {
        writeln!(out, "{} new {} with no history yet.", r.new_files, files_word(r.new_files))?;
    }
    if !r.missing.is_empty() {
        writeln!(out, "\n**Usually changes with these**\n")?;
        for m in &r.missing {
            writeln!(
                out,
                "- `{}` changed in {} of the {} commits that changed `{}`",
                m.path, m.shared, m.of, m.because
            )?;
        }
    }
    writeln!(out, "\n**Suggested reviewers**\n")?;
    if r.reviewers.is_empty() {
        writeln!(out, "{}", no_reviewers(r))?;
    }
    for p in &r.reviewers {
        let login = github_login(&p.email).map(|l| if mention { format!(" @{l}") } else { format!(" (`{l}`)") });
        writeln!(out, "- {}{}: knows {} of the {} files", p.name, login.unwrap_or_default(), p.knows, r.files)?;
    }
    let fam = familiarity(r);
    if !r.notes.is_empty() || fam.is_some() {
        writeln!(out, "\n**Worth a second look**\n")?;
        for n in &r.notes {
            writeln!(out, "- `{}`: {}", n.path, n.text)?;
        }
        if r.more_notes > 0 {
            writeln!(out, "- and {} more", r.more_notes)?;
        }
        if let Some(f) = fam {
            writeln!(out, "- {f}")?;
        }
    }
    let which = if r.signals.is_empty() { "none".to_string() } else { r.signals.join(", ") };
    writeln!(
        out,
        "\n<sub>{} of {SIGNALS} risk signals: {which}. From this repository's git history by [gmap](https://github.com/pimarawan/gmap).</sub>",
        r.signals.len()
    )
}

pub fn json(r: &Review, out: &mut impl Write) -> io::Result<()> {
    let v = json!({
        "label": r.label,
        "commits": r.commits,
        "authors": r.authors,
        "files": r.files,
        "added": r.added,
        "deleted": r.deleted,
        "folders": r.folders,
        "larger_than": (r.size_rank * 1000.0).round() / 1000.0,
        "wider_than": (r.spread_rank * 1000.0).round() / 1000.0,
        "new_files": r.new_files,
        "risk": r.level(),
        "signals": r.signals,
        "usually_changes_with_these": r.missing.iter().map(|m| json!({"path": m.path, "because": m.because, "shared_commits": m.shared, "of": m.of})).collect::<Vec<_>>(),
        "reviewers": r.reviewers.iter().map(|p| json!({"name": p.name, "email": p.email, "github": github_login(&p.email), "knows": p.knows})).collect::<Vec<_>>(),
        "notes": r.notes.iter().map(|n| json!({"path": n.path, "note": n.text})).collect::<Vec<_>>(),
        "unfamiliar_files": r.unfamiliar.0,
        "files_with_history": r.unfamiliar.1,
        "newcomer": r.newcomer,
    });
    serde_json::to_writer_pretty(&mut *out, &v)?;
    writeln!(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tune the guessing against real history:
    /// `GMAP_SNAP=../repo cargo test --release sweep -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn sweep() {
        let Ok(repo) = std::env::var("GMAP_SNAP") else { return };
        let h = history::load(
            Path::new(&repo),
            &history::LoadOptions { rev: None, cache: true, progress: false, threads: 8 },
        )
        .unwrap();
        let filter = PathFilter::new(true, &[], &h.attributes).unwrap();
        let s = Settings {
            since: None,
            until: None,
            author: None,
            prefix: None,
            bots: false,
            code_only: true,
            half_life: time::YEAR,
            inactive: time::YEAR,
            max_changeset: 30,
        };
        println!("conf shared recent top | found  spoke  right  precision");
        for confidence in [0.6, 0.7, 0.8, 0.9] {
            for min_shared in [3, 5] {
                for recent in [None, Some(2 * time::YEAR)] {
                    for top in [usize::MAX, 3, 1] {
                        let g = Guessing { confidence, min_shared, recent, top };
                        let b = backtest_with(&h, &filter, &s, 0.2, &g);
                        let pct = |x: usize, of: usize| if of == 0 { 0.0 } else { 100.0 * x as f64 / of as f64 };
                        println!(
                            "{confidence:.1}  {min_shared:>5}  {:>5}  {:>3} | {:>5.1}  {:>5.1}  {:>5.1}  {:>5.1}",
                            recent.map_or("all".to_string(), |r| format!("{}y", r / time::YEAR)),
                            if top == usize::MAX { "all".to_string() } else { top.to_string() },
                            pct(b.hits, b.queries),
                            pct(b.answered, b.queries),
                            pct(b.hits, b.answered),
                            pct(b.hits, b.suggestions)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn logins() {
        assert_eq!(github_login("49699333+dependabot[bot]@users.noreply.github.com"), Some("dependabot[bot]"));
        assert_eq!(github_login("pimarawan@users.noreply.github.com"), Some("pimarawan"));
        assert_eq!(github_login("ada@example.com"), None);
    }

    #[test]
    fn folder_counts() {
        assert_eq!(folders(["a/x.rs", "a/y.rs", "b/z.rs", "top.rs"].into_iter()), 3);
    }
}
