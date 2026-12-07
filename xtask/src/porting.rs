//! `cargo xtask porting-check`: every in-scope upstream test has a PORTING.md row.

use std::path::Path;

use anyhow::{Result, bail};

use crate::git;

pub(crate) fn run(root: &Path, offline: bool) -> Result<()> {
    let file = git::load(root)?;
    let (cache, _) = git::sync_cache(root, &file.upstream, offline)?;
    let porting = std::fs::read_to_string(root.join("PORTING.md"))?;
    let pin = &file.upstream.commit;

    let mut missing = Vec::new();
    let mut total = 0;
    for path in
        file.scope.included.iter().filter(|p| {
            p.starts_with("tests/") && Path::new(p).extension().is_some_and(|e| e == "py")
        })
    {
        let source = git::git(Some(&cache), &["show", &format!("{pin}:{path}")])?;
        let name = path.trim_start_matches("tests/");
        for test in test_names(&source) {
            total += 1;
            let key = format!("{name}::{test}");
            if !porting.contains(&key) {
                missing.push(key);
            }
        }
    }
    if missing.is_empty() {
        println!("All {total} in-scope upstream tests have a row in PORTING.md.");
        return Ok(());
    }
    bail!(
        "{} of {total} in-scope upstream tests have no row in PORTING.md:\n  {}",
        missing.len(),
        missing.join("\n  ")
    )
}

/// Names of the pytest functions defined at the top level of a test module.
fn test_names(source: &str) -> Vec<&str> {
    source
        .lines()
        .filter_map(|line| {
            let rest = line
                .strip_prefix("async ")
                .unwrap_or(line)
                .strip_prefix("def ")?;
            let name = rest.split('(').next()?;
            name.starts_with("test_").then_some(name)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sync_and_async_top_level_tests() {
        let source = "def test_a(x):\n    def test_nested():\nasync def test_b():\ndef helper():\n";
        assert_eq!(test_names(source), vec!["test_a", "test_b"]);
    }
}
