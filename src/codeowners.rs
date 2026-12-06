use crate::analysis::Analysis;
use crate::history::History;
use crate::review::github_login;
use crate::treemap::Tree;
use std::collections::HashMap;
use std::io::{self, Write};

/// A CODEOWNERS file from who knows the code, not from who wrote a config
/// once. Bird et al., "Don't touch my code!" (FSE 2011), found files without a
/// clear owner carry more defects; this names one wherever history shows one.
///
/// Each folder gets the active people who own at least a quarter of its files,
/// at most three. A folder is only written out when its owners differ from
/// its parent's, since CODEOWNERS rules already apply to everything below them.
pub fn write(h: &History, a: &Analysis, tree: &Tree, depth: usize, out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "# Written by gmap {} from this repository's git history.", env!("CARGO_PKG_VERSION"))?;
    writeln!(out, "# Each folder names the active people who know most of its files. Check it before committing.")?;
    writeln!(out)?;
    let mut rules = Vec::new();
    walk(h, a, tree, 0, 0, depth, &[], &mut rules);
    let width = rules.iter().map(|(p, _)| p.len()).max().unwrap_or(1).min(48);
    for (path, owners) in rules {
        writeln!(out, "{path:<width$}  {}", owners.join(" "))?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn walk(
    h: &History,
    a: &Analysis,
    tree: &Tree,
    n: usize,
    level: usize,
    depth: usize,
    inherited: &[String],
    rules: &mut Vec<(String, Vec<String>)>,
) {
    let node = &tree.nodes[n];
    let mut owns: HashMap<u32, u32> = HashMap::new();
    let mut stack = vec![n];
    while let Some(k) = stack.pop() {
        let nd = &tree.nodes[k];
        if let Some(f) = nd.file {
            for &p in &a.files[f].owners {
                if a.person(p).is_some_and(|s| s.active) {
                    *owns.entry(p).or_default() += 1;
                }
            }
        }
        stack.extend(&nd.children);
    }
    let mut ranked: Vec<(u32, u32)> = owns.into_iter().filter(|&(_, k)| k * 4 >= node.files).collect();
    ranked.sort_by(|x, y| y.1.cmp(&x.1).then(x.0.cmp(&y.0)));
    let owners: Vec<String> = ranked.iter().take(3).map(|&(p, _)| handle(h, p)).collect();

    let mine = if owners.is_empty() { inherited.to_vec() } else { owners };
    if !mine.is_empty() && mine != inherited {
        let path = if n == 0 { "*".to_string() } else { format!("/{}/", node.path) };
        rules.push((path, mine.clone()));
    }
    if level >= depth {
        return;
    }
    let mut dirs: Vec<usize> = node.children.iter().copied().filter(|&c| tree.nodes[c].is_dir()).collect();
    dirs.sort_by(|&x, &y| tree.nodes[x].name.cmp(&tree.nodes[y].name));
    for c in dirs {
        walk(h, a, tree, c, level + 1, depth, &mine, rules);
    }
}

/// `@login` when the email gives it away, else the email, which GitHub also accepts.
fn handle(h: &History, p: u32) -> String {
    let email = &h.people[p as usize].email;
    match github_login(email) {
        Some(login) => format!("@{login}"),
        None => email.clone(),
    }
}
