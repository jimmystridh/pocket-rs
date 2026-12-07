//! A cached bare clone of upstream, and the few git queries the tasks need.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub(crate) struct UpstreamFile {
    pub(crate) upstream: Upstream,
    pub(crate) scope: Scope,
    #[serde(default)]
    pub(crate) map: std::collections::BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Upstream {
    pub(crate) name: String,
    pub(crate) repo: String,
    pub(crate) commit: String,
    #[serde(rename = "ref")]
    pub(crate) reference: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Scope {
    #[serde(rename = "in")]
    pub(crate) included: Vec<String>,
    #[serde(rename = "out")]
    pub(crate) excluded: Vec<String>,
}

pub(crate) fn load(root: &Path) -> Result<UpstreamFile> {
    let path = root.join("upstream.toml");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

/// The bare clone under `.upstream-cache/`, created or fetched as needed.
/// Returns its path and the branch upstream's `ref` resolves to.
pub(crate) fn sync_cache(
    root: &Path,
    upstream: &Upstream,
    offline: bool,
) -> Result<(PathBuf, String)> {
    let cache = root
        .join(".upstream-cache")
        .join(format!("{}.git", upstream.name));
    let branch = if offline {
        read_cached_branch(&cache)?
    } else {
        let branch = resolve_branch(&upstream.repo, &upstream.reference)?;
        if cache.exists() {
            git(
                Some(&cache),
                &[
                    "fetch",
                    "--quiet",
                    "--prune",
                    "origin",
                    "+refs/heads/*:refs/heads/*",
                ],
            )?;
        } else {
            std::fs::create_dir_all(cache.parent().unwrap_or(root))?;
            git(
                None,
                &[
                    "clone",
                    "--quiet",
                    "--bare",
                    &upstream.repo,
                    &cache.to_string_lossy(),
                ],
            )?;
        }
        std::fs::write(cache.join("resolved-branch"), &branch)?;
        branch
    };
    Ok((cache, branch))
}

fn read_cached_branch(cache: &Path) -> Result<String> {
    std::fs::read_to_string(cache.join("resolved-branch"))
        .map(|s| s.trim().to_owned())
        .context("no cached clone yet; run once without --offline")
}

/// The branch a ref names on the remote; `HEAD` is the remote's default branch.
fn resolve_branch(repo: &str, reference: &str) -> Result<String> {
    if reference != "HEAD" {
        return Ok(reference.to_owned());
    }
    let out = git(None, &["ls-remote", "--symref", repo, "HEAD"])?;
    out.lines()
        .find_map(|line| line.strip_prefix("ref: refs/heads/"))
        .and_then(|rest| rest.split('\t').next())
        .map(str::to_owned)
        .context("the remote did not report its default branch")
}

pub(crate) fn git(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    if let Some(dir) = dir {
        command.arg("-C").arg(dir);
    }
    let output = command.args(args).output().context("running git")?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
