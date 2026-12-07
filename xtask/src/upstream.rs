//! `cargo xtask upstream`: what changed upstream since the pinned commit.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};

use crate::git::{self, UpstreamFile};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relevance {
    InScope,
    OutOfScope,
    Unknown,
}

struct Classifier {
    included: GlobSet,
    excluded: GlobSet,
}

impl Classifier {
    fn new(file: &UpstreamFile) -> Result<Self> {
        Ok(Self {
            included: glob_set(&file.scope.included)?,
            excluded: glob_set(&file.scope.excluded)?,
        })
    }

    fn classify(&self, path: &str) -> Relevance {
        if self.included.is_match(path) {
            Relevance::InScope
        } else if self.excluded.is_match(path) {
            Relevance::OutOfScope
        } else {
            Relevance::Unknown
        }
    }
}

fn glob_set(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(Glob::new(pattern).with_context(|| format!("bad glob {pattern}"))?);
    }
    Ok(builder.build()?)
}

struct Commit {
    short: String,
    date: String,
    subject: String,
    files: Vec<String>,
}

pub(crate) fn run(root: &Path, diff: bool, bump: Option<String>, offline: bool) -> Result<()> {
    let file = git::load(root)?;
    let (cache, branch) = git::sync_cache(root, &file.upstream, offline)?;
    let pin = &file.upstream.commit;
    let head = git::git(Some(&cache), &["rev-parse", &branch])?
        .trim()
        .to_owned();
    let classifier = Classifier::new(&file)?;

    let commits = commits_since(&cache, pin, &branch)?;
    let mut report = String::new();
    writeln!(
        report,
        "{} {} (default branch: {branch}) is at {}; pinned at {}.",
        file.upstream.name,
        file.upstream.repo,
        short(&head),
        short(pin)
    )?;
    if commits.is_empty() {
        writeln!(report, "Nothing new upstream.")?;
    }

    let mut unknown_paths = Vec::new();
    for commit in &commits {
        let relevance: Vec<_> = commit
            .files
            .iter()
            .map(|f| (f, classifier.classify(f)))
            .collect();
        let in_scope: Vec<_> = relevance
            .iter()
            .filter(|(_, r)| *r == Relevance::InScope)
            .map(|(f, _)| f.as_str())
            .collect();
        let marker = if in_scope.is_empty() { " " } else { "*" };
        writeln!(
            report,
            "\n{marker} {} {} {}",
            commit.short, commit.date, commit.subject
        )?;
        for (path, relevance) in &relevance {
            let label = match relevance {
                Relevance::InScope => "in scope ",
                Relevance::OutOfScope => "out      ",
                Relevance::Unknown => "UNKNOWN  ",
            };
            write!(report, "    {label} {path}")?;
            if let Some(targets) = file.map.get(path.as_str()) {
                write!(report, "  ->  {}", targets.join(", "))?;
            }
            writeln!(report)?;
            if *relevance == Relevance::Unknown {
                unknown_paths.push((*path).clone());
            }
        }
    }

    let relevant = commits
        .iter()
        .filter(|c| {
            c.files
                .iter()
                .any(|f| classifier.classify(f) == Relevance::InScope)
        })
        .count();
    writeln!(
        report,
        "\n{} commit(s) since the pin, {relevant} touching in-scope files (marked *).",
        commits.len()
    )?;
    if !unknown_paths.is_empty() {
        unknown_paths.sort();
        unknown_paths.dedup();
        writeln!(
            report,
            "New paths matched by neither scope list; add them to upstream.toml:\n  {}",
            unknown_paths.join("\n  ")
        )?;
    }
    print!("{report}");

    if diff && !commits.is_empty() {
        let mut args = vec![
            "diff".to_owned(),
            format!("{pin}..{branch}"),
            "--".to_owned(),
        ];
        args.extend(file.scope.included.iter().map(|g| format!(":(glob){g}")));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        print!("\n{}", git::git(Some(&cache), &args)?);
    }

    if let Some(target) = bump {
        let target = if target.is_empty() {
            head.clone()
        } else {
            target
        };
        let full = git::git(
            Some(&cache),
            &["rev-parse", &format!("{target}^{{commit}}")],
        )?
        .trim()
        .to_owned();
        set_pin(root, &full)?;
        println!(
            "\nPinned to {}. Update PORTING.md (rows and the 'Last reviewed' line) and run \
             `cargo xtask porting-check` before committing.",
            short(&full)
        );
    }
    Ok(())
}

fn commits_since(cache: &Path, pin: &str, branch: &str) -> Result<Vec<Commit>> {
    let range = format!("{pin}..{branch}");
    let log = git::git(
        Some(cache),
        &[
            "log",
            "--reverse",
            "--name-only",
            "--date=short",
            "--format=@@%h%x09%ad%x09%s",
            &range,
        ],
    )?;
    let mut commits = Vec::new();
    for line in log.lines() {
        if let Some(header) = line.strip_prefix("@@") {
            let mut parts = header.splitn(3, '\t');
            commits.push(Commit {
                short: parts.next().unwrap_or_default().to_owned(),
                date: parts.next().unwrap_or_default().to_owned(),
                subject: parts.next().unwrap_or_default().to_owned(),
                files: Vec::new(),
            });
        } else if !line.trim().is_empty()
            && let Some(commit) = commits.last_mut()
        {
            commit.files.push(line.trim().to_owned());
        }
    }
    Ok(commits)
}

fn set_pin(root: &Path, commit: &str) -> Result<()> {
    let path = root.join("upstream.toml");
    let mut document: toml_edit::DocumentMut = std::fs::read_to_string(&path)?.parse()?;
    document["upstream"]["commit"] = toml_edit::value(commit);
    std::fs::write(&path, document.to_string())?;
    Ok(())
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{Scope, Upstream};

    fn file() -> UpstreamFile {
        UpstreamFile {
            upstream: Upstream {
                name: "x".into(),
                repo: "x".into(),
                commit: "x".into(),
                reference: "HEAD".into(),
            },
            scope: Scope {
                included: vec!["src/pocket_libre/wifi.py".into(), "tests/test_*.py".into()],
                excluded: vec!["src/pocket_libre/web/**".into(), "tests/test_web.py".into()],
            },
            map: std::collections::BTreeMap::default(),
        }
    }

    #[test]
    fn in_scope_wins_over_out_of_scope() {
        let classifier = Classifier::new(&file()).unwrap();
        assert_eq!(
            classifier.classify("src/pocket_libre/wifi.py"),
            Relevance::InScope
        );
        assert_eq!(
            classifier.classify("src/pocket_libre/web/app.py"),
            Relevance::OutOfScope
        );
        assert_eq!(classifier.classify("tests/test_web.py"), Relevance::InScope);
        assert_eq!(
            classifier.classify("src/pocket_libre/new.py"),
            Relevance::Unknown
        );
    }
}
