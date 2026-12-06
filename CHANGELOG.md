# Changelog

## 0.6.1

Fixed, from running `gmap review` on gmap itself:

- "Worth a second look" no longer lists files the change deletes, and they
  no longer count toward the hotspot, bug-prone and orphaned signals.
- A change bigger than every earlier commit says "Larger than any past
  commit" instead of "Larger than 100% of past commits".
- `review --backtest` on a young repository says there is not enough history
  to measure, instead of printing a table of 0.0%.
- `review --help` says "what usually changes with it", matching the output.

## 0.6.0

gmap now brings what it knows to the moment you act on it.

New:

- `gmap review`: checks a branch, a range or `--staged` changes before they
  land. Lists files that usually change with the ones you touched but
  weren't, who should review it, and the touched files worth a second look,
  and counts seven risk signals against the repository's own history.
  `--markdown` for pull request comments, `--json` for anything else.
- `gmap review --backtest`: measures how well those suggestions would have
  worked on your repository's own history.
- A GitHub Action (`uses: pimarawan/gmap@v0.6.0`) that posts the review on
  every pull request and keeps one comment up to date.
- Bug-fix commits are recognized by their messages. `hotspots --by fixes`
  ranks by them; the TUI shows them and `f` switches the ranking.
- `gmap codeowners` writes a CODEOWNERS file from degree of authorship.

Changed:

- Someone with no recent commits is "inactive", not "gone", and gmap says
  when they last committed instead of saying they left.
- In narrow terminals the Hotspots list drops its trend and owner columns
  before it cuts file names, and `review` puts each explanation under its
  file instead of cutting it off.
- `COLUMNS` and `CLICOLOR_FORCE` are honored when output goes to a pipe.
- A count of zero lines prints as `0`, not `-0`.

Fixed:

- An error while reading a commit now names the commit.

## 0.5.0

Rewritten from scratch. gmap now answers three questions: which files need
attention, which files secretly depend on each other, and who knows the code.

New:

- `gmap` with no command opens the map: every source file as a rectangle,
  area by lines, color by recent changes. Folders open in place.
- `hotspots`: change frequency, weighted by age, times indentation complexity.
- `coupling`: files changed in the same commits, kept only when a
  hypergeometric test says it is not chance. `--across` for pairs in
  different folders.
- `owners`: degree of authorship per file, the truck factor, and files whose
  owners have all left.
- `activity` (was `heat`): calendar, weekday by hour in the authors' own time
  zones, commits per month.
- Renames are followed. `.mailmap` and `.git-blame-ignore-revs` are read. One
  person with several emails and the same full name is one person.
- Only source code by default. Lockfiles, vendored and generated files are
  skipped, including anything `.gitattributes` marks `linguist-generated`,
  `linguist-vendored`, `-diff` or `binary`. `--all` keeps everything.
- Bots are skipped unless `--bots`.

Fixed:

- Crash on any repository whose history has a submodule ("An object with id
  ... could not be found"). git's own repository was one of them.
- The cache was written to `.gmap/` in the working tree. It now lives in
  `.git/gmap/cache` and never shows in `git status`.
- `heat --monthly` labelled its buckets "week".

Faster: history is diffed on every core. On git/git (82,725 commits), a cold
run takes 7.3 s, where 0.4 failed after 53 s and `git log --numstat` alone
takes 34 s.

Removed: the SQLite cache, `--tui` (the map is the default), the clipboard
dependency (`y` copies through the terminal with OSC 52).

## 0.4.0

- Diff accuracy: line-based diff via the `similar` crate.
- Merges are opt-in with `--include-merges`.
- Monthly heatmap buckets with `--monthly`.
- `--author` and `--author-email` filters.
- `--exclude` patterns and `.gitignore` support.
