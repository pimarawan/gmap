# gmap

Git history knows things the code doesn't say: which files keep breaking,
which files secretly depend on each other, and which code only one person
understands. gmap reads the history and shows you.

![gmap on tokio](doc/map.svg)

    cargo install gmap

    gmap                      the map
    gmap review               check your branch before you open the pull request
    gmap hotspots             files to worry about first
    gmap coupling --across    files that change together, in different folders
    gmap owners               who knows the code; the truck factor
    gmap codeowners           a CODEOWNERS file from who actually knows the code
    gmap activity             when commits happen

Every command takes `--since 6m`, `--author name`, a path to narrow to, and
`--json`.

## Review

A list of risky files is interesting once. Google found that out: when they
showed engineers a ranking of bug-prone files, nobody changed what they did
(Lewis et al., ICSE 2013). What history knows only helps at the moment you
act on it, so `gmap review` brings it to the change you are about to land:

    $ gmap review f95ad189~1..f95ad189      # a 2020 commit in tokio
    gmap review  f95ad189~1..f95ad189, 1 commit by Alice Ryhl

      4 files, +101 -11, in 2 folders. Larger than 70% of past commits.

      usually changes with these
        tokio/src/net/unix/listener.rs         changed in 20 of the 33 commits that changed tokio/src/net/unix/stream.rs
        tokio/src/net/unix/datagram/socket.rs  changed in 20 of the 33 commits that changed tokio/src/net/unix/stream.rs

      ask
        Carl Lerche                            knows 4 of the 4 files

      worth a second look
        tokio/src/net/tcp/stream.rs            hotspot #1 of 457; 4 bug fixes in the last year
        tokio/src/net/unix/stream.rs           hotspot #14 of 457; 2 bug fixes in the last year

      risk medium  3 of 7 signals (co-change, hotspot, bug-prone)

- **Usually changes with these**: files that changed alongside the ones you
  touched in most past commits, but not in yours (Zimmermann et al., "Mining
  version histories to guide software changes", ICSE 2004).
- **Ask**: the active people who know the touched files best, by degree of
  authorship, leaving out the authors.
- **Worth a second look**: top hotspots, files with repeated bug fixes, and
  files whose owners have all left.
- **Risk** counts seven signals Kamei et al. found predict defects in a change
  ("just-in-time quality assurance", TSE 2013), each measured against this
  repository's own history: the change is larger or more spread out than 90%
  of past commits, it skips files that usually come along, it touches a
  hotspot, a bug-prone file or an orphaned one, or its authors haven't changed
  most of these files before. It is a count, not a probability.

With no argument, it reviews the commits on your branch since it left the
default branch. `gmap review main` or `gmap review a..b` picks the range.
`--staged` reviews what you are about to commit; as a pre-commit hook it
only prints, it never blocks:

    printf '#!/bin/sh\ngmap review --staged\n' > .git/hooks/pre-commit
    chmod +x .git/hooks/pre-commit

### On every pull request

    # .github/workflows/gmap.yml
    name: gmap
    on: pull_request
    permissions:
      contents: read
      issues: write
      pull-requests: write
    jobs:
      review:
        runs-on: ubuntu-latest
        steps:
          - uses: actions/checkout@v4
            with:
              fetch-depth: 0
          - uses: pimarawan/gmap@v0.6.0

It posts one comment and updates it on every push. Reviewers are named, not
@-mentioned, unless you set `mention: true`.

### Does it work?

`gmap review --backtest` measures it on your repository. It learns from the
older 80% of history, then takes each newer commit of 2 to 15 files, hides
one changed file at a time, and checks whether gmap names it from the rest:

| repository | its suggestions that were the hidden file | hidden files it found |
| ---------- | ----------------------------------------: | --------------------: |
| git        |                                       48% |                    7% |
| tokio      |                                       20% |                   10% |
| ripgrep    |                                       17% |                    4% |

It speaks up rarely and is right often enough to read. The first column is a
lower bound: a named file that the commit didn't change may be exactly the
one that was forgotten. The settings (5 shared commits, confidence 60%, the
3 strongest guesses) were picked by running this on these three repositories.

## The map

Every source file is a rectangle. Area is lines of code. Color is how much it
changed lately: dark is quiet, yellow is where the work is. Folders open in
place, so you see the shape of the whole project at once. Arrows move, enter
goes into a folder, backspace comes out. The panel on the right says what the
selected file or folder is, who knows it and what it changes with. `?` lists
the keys.

## Hotspots

A file that is complicated and changes all the time is where bugs collect
(Tornhill, _Your Code as a Crime Scene_).

    score = Σ over changes of 2^(-age / half-life)  ×  ln(1 + complexity)

Complexity is indentation: leading whitespace in steps of four, summed over
lines. It needs no parser, works for any language, and tracks real complexity
metrics closely. The half-life is a year by default (`--half-life`), so a file
that was busy in 2017 and quiet since is not a hotspot now.

`--by fixes` counts only commits that fix bugs, found by their messages
("fix", "bug", "crash", "closes #12"; Mockus and Votta, ICSM 2000). Recent fix
counts predict defects about as well as anything more elaborate (Rahman et
al., FSE 2011). In tokio it lifts the new io_uring driver to #2: 17 changes,
6 of them fixes.

![hotspots in tokio](doc/hotspots.svg)

## Coupling

Two files that keep changing in the same commits depend on each other,
whether the code says so or not. Within a folder that's usually expected.
Across folders (`--across`) it's usually copy-paste: in tokio,
`net/tcp/split_owned.rs` and `net/unix/split_owned.rs` change together 70% of
the time.

Plenty of pairs overlap by chance, so each pair is tested. If two files
changed `a` and `b` times in `N` commits independently, their overlap follows
a hypergeometric distribution. A pair is shown only when its overlap would
happen by chance less than 1 time in 20 across all pairs tested (Bonferroni).
Commits touching more than 30 files and files created in the same commit
don't count.

## Owners

Who knows a file is estimated by degree of authorship, with the weights Fritz
et al. measured by asking developers what they knew (TOSEM 2014):

    DOA = 3.293 + 1.098·created + 0.164·your commits − 0.321·ln(1 + others' commits)

The truck factor is how many top owners can leave before more than half the
files have nobody left who knows them (Avelino et al. 2016). ripgrep's is 1,
tokio's is 6. gmap also lists files whose owners have all stopped committing.

`gmap codeowners > .github/CODEOWNERS` writes the same knowledge as a
CODEOWNERS file: each folder gets the active people who own a quarter or more
of its files. Files without a clear owner have more defects (Bird et al.,
"Don't touch my code!", FSE 2011), and this gives every folder one that
history agrees with. Read it before committing it.

## What it skips

- Anything that isn't source code. `--all` keeps docs, config and data.
- Lockfiles, `vendor/`, `node_modules/`, minified and generated files, and
  whatever `.gitattributes` marks `linguist-generated`, `linguist-vendored`,
  `-diff` or `binary`. `--exclude` adds more.
- Bots (dependabot, renovate, `[bot]`). `--bots` counts them.
- Merge commits, whose changes are already in the commits they merge.
- Commits in `.git-blame-ignore-revs`: mass reformatting says nothing.

Renames are followed, so a file keeps its history under its current name.
`.mailmap` is read, and one full name with several emails is one person.
Ages count back from the newest commit, not from today, so a finished project
still has a recent past.

## Speed

Every commit is diffed against its parent on all cores. Results are cached in
`.git/gmap/cache`, so the next run only reads new commits. Fastest of three
runs, Ryzen 5 5600G, Windows 11:

| repository | commits | gmap 0.5 | cached | `git log --numstat` |           gmap 0.4 |
| ---------- | ------: | -------: | -----: | ------------------: | -----------------: |
| ripgrep    |   2,303 |   0.44 s | 0.18 s |              0.85 s |              2.1 s |
| tokio      |   4,873 |   0.88 s | 0.21 s |               2.5 s |              5.2 s |
| git        |  82,725 |    7.3 s | 0.91 s |                34 s | crashed after 53 s |

Line counts match `git log --numstat --diff-algorithm=histogram`; there is a
test for it.

## Build

    cargo build --release
    cargo test

## License

MIT
