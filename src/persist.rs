use anyhow::{ensure, Context, Result};
use serde_yaml::Value;
use std::{fs, io::Write, path::Path};
use yaml_edit::{Sequence, YamlFile};

pub fn append(path: &Path, original: &str, additions: &[&str]) -> Result<()> {
    let file = original.parse::<YamlFile>()?;
    let root = file
        .document()
        .and_then(|doc| doc.as_mapping())
        .context("expected a policy mapping")?;
    let mut expected: Value = serde_yaml::from_str(original)?;
    let targets = &mut expected["targets"];
    if targets.is_null() {
        *targets = Value::Sequence(Vec::new());
    }
    let targets = targets
        .as_sequence_mut()
        .context("expected a targets list")?;
    targets.extend(additions.iter().map(|s| Value::String((*s).to_owned())));
    if let Some(seq) = root.get_sequence("targets") {
        for repo in additions {
            seq.push(*repo);
        }
    } else {
        let seq = Sequence::new_flow();
        for repo in targets {
            seq.push(repo.as_str().context("expected repository name")?);
        }
        root.set("targets", seq);
    }
    let updated = file.to_string();
    ensure!(
        serde_yaml::from_str::<Value>(&updated)? == expected,
        "cannot safely edit just the targets list"
    );
    // Follow a policy symlink rather than replacing it with a new file.
    let path = path.canonicalize()?;
    let perms = path.metadata()?.permissions();
    ensure!(!perms.readonly(), "policy is read-only");
    let mut staged =
        tempfile::NamedTempFile::new_in(path.parent().context("missing policy directory")?)?;
    staged.write_all(updated.as_bytes())?;
    staged.as_file().set_permissions(perms)?;
    ensure!(
        fs::read_to_string(&path)? == original,
        "policy changed during apply; refusing to overwrite it"
    );
    staged.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_comments_existing_targets_and_other_policy_fields() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("policy.yaml");
        for (targets, expected) in [
            ("", vec!["org/new"]),
            ("targets: []\n", vec!["org/new"]),
            ("targets: [org/old]\n", vec!["org/old", "org/new"]),
            (
                "targets:\n  - org/old # canary\n",
                vec!["org/old", "org/new"],
            ),
        ] {
            let source = format!(
                "# team policy\nversion: 1\n{targets}standard: {{features: {{issues: true}}}} # owned\n"
            );
            fs::write(&path, &source)?;
            append(&path, &source, &["org/new"])?;
            let output = fs::read_to_string(&path)?;
            for comment in ["# team policy", "# owned", "# canary"] {
                if source.contains(comment) {
                    assert!(output.contains(comment));
                }
            }
            assert_eq!(
                crate::policy::Policy::parse(&output)?.select(&[])?,
                expected
            );
        }
        Ok(())
    }
    #[test]
    fn refuses_concurrent_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("policy.yaml");
        let original = "version: 1\nstandard: {}\n";
        let revised = format!("{original}# changed\n");
        fs::write(&path, &revised)?;
        assert!(append(&path, original, &["org/new"]).is_err());
        assert_eq!(fs::read_to_string(path)?, revised);
        Ok(())
    }
}
