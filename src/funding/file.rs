use std::{collections::HashMap, str::FromStr};

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use serde_yaml::{Mapping, Value as Yaml};
use yaml_edit::{Document, YamlFile};

use super::{Providers, FILE};
use crate::policy::validate_provider;

pub(super) struct File {
    pub sha: String,
    pub providers: Mapping,
    yaml: String,
}

pub(super) fn parse_file(yaml: &[u8]) -> Result<Mapping> {
    // Deserializing through YAML Value rejects duplicate keys rather than silently
    // taking the last one. Keep even unknown/tagged values in their native form.
    match serde_yaml::from_slice(yaml)? {
        Yaml::Mapping(mapping) => Ok(mapping),
        _ => bail!("{FILE} must be a provider mapping"),
    }
}

impl File {
    pub fn new(sha: String, bytes: Vec<u8>) -> Result<Self> {
        let yaml = String::from_utf8(bytes)?;
        Ok(Self {
            sha,
            providers: parse_file(yaml.as_bytes())?,
            yaml,
        })
    }

    pub fn capture(self, warnings: &mut Vec<String>) -> Option<Value> {
        let mut managed = Providers::new();
        for (key, value) in self.providers {
            let Some(name) = key.as_str() else {
                warnings.push(format!("{FILE}: non-string provider key is unmanaged"));
                continue;
            };
            if value.is_null() {
                continue; // GitHub's template has blank entries.
            }
            let checked = serde_json::to_value(value)
                .map_err(anyhow::Error::from)
                .and_then(|v| {
                    validate_provider(name, &v)?;
                    Ok(v)
                });
            match checked {
                Ok(v) => {
                    managed.insert(name.to_owned(), v);
                }
                Err(e) => warnings.push(format!("{FILE}: {name} is unmanaged: {e}")),
            }
        }
        (!managed.is_empty()).then(|| serde_json::json!({"file":managed}))
    }
}

pub(super) fn equivalent(name: &str, actual: Option<&Yaml>, desired: &Value) -> bool {
    let Some(actual) = actual else { return false };
    match (actual, desired) {
        (Yaml::String(a), Value::String(b)) => a == b,
        (Yaml::Sequence(a), Value::Array(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| matches!(a, Yaml::String(s) if Some(s.as_str()) == b.as_str()))
        }
        (Yaml::String(a), Value::Array(b)) if matches!(name, "github" | "custom") => {
            b.len() == 1 && b[0].as_str() == Some(a.as_str())
        }
        (Yaml::Sequence(a), Value::String(b)) if matches!(name, "github" | "custom") => {
            a.len() == 1 && matches!(&a[0], Yaml::String(s) if s == b)
        }
        _ => false,
    }
}

// A proposal must implement every managed entry, and preserve every unmanaged
// entry in both directions (no deletions, additions, or changes).
pub(super) fn matches_overlay(
    actual: &Mapping,
    source: Option<&File>,
    desired: &Providers,
) -> bool {
    let old = source.map(|f| &f.providers);
    desired
        .iter()
        .all(|(k, v)| equivalent(k, actual.get(k.as_str()), v))
        && actual.iter().all(|(k, v)| {
            k.as_str().is_some_and(|k| desired.contains_key(k))
                || old.and_then(|m| m.get(k)) == Some(v)
        })
        && old.is_none_or(|m| m.keys().all(|k| actual.contains_key(k)))
}

// A replaced list may have comments on elements which no longer exist. Keep
// such notes just above the provider instead of dropping them with the element.
fn displaced_comments(before: Vec<yaml_edit::Comment>, document: &YamlFile) -> String {
    let remaining: Vec<_> = document.comments().collect();
    if before.len() == remaining.len() {
        return String::new();
    }
    let mut counts = HashMap::<_, usize>::new();
    for comment in &remaining {
        *counts.entry(comment.text()).or_default() += 1;
    }
    let mut displaced = String::new();
    for comment in before {
        if let Some(n) = counts.get_mut(comment.text())
            && *n > 0
        {
            *n -= 1;
        } else {
            displaced.push_str(comment.text());
            displaced.push('\n');
        }
    }
    displaced
}

pub(super) fn render(source: Option<&File>, desired: &Providers) -> Result<String> {
    let document = if let Some(file) = source {
        YamlFile::from_str(&file.yaml).with_context(|| format!("cannot edit {FILE} losslessly"))?
    } else {
        YamlFile::new()
    };
    let mut notes = Vec::new();
    for (name, value) in desired {
        if equivalent(
            name,
            source.and_then(|f| f.providers.get(name.as_str())),
            value,
        ) {
            continue;
        }
        // JSON literals are valid quoted YAML scalars/flow lists. Use a parsed
        // value so account names such as "true" cannot become booleans.
        let fragment = Document::from_str(&format!("value: {value}\n"))?;
        let replacement = fragment
            .get("value")
            .context("missing generated YAML value")?;
        let comments: Vec<_> = document.comments().collect();
        ensure!(
            document.set(name.as_str(), replacement),
            "cannot edit {FILE} as a mapping"
        );
        if !comments.is_empty() {
            let displaced = displaced_comments(comments, &document);
            if !displaced.is_empty() {
                notes.push((name, displaced));
            }
        }
    }
    let mut yaml = document.to_string();
    if !notes.is_empty() {
        let map = document
            .document()
            .and_then(|d| d.as_mapping())
            .context("missing edited funding mapping")?;
        let mut insertions = Vec::with_capacity(notes.len());
        for (name, comments) in notes {
            let entry = map
                .find_entry_by_key(name.as_str())
                .context("missing edited funding entry")?;
            let prefix = &yaml[..entry.byte_range().start as usize];
            let line = prefix
                .rfind('\n')
                .map_or_else(|| usize::from(yaml.starts_with('\u{feff}')) * 3, |n| n + 1);
            insertions.push((line, comments));
        }
        insertions.sort_by_key(|(line, _)| *line);
        for (line, comments) in insertions.into_iter().rev() {
            yaml.insert_str(line, &comments);
        }
    }
    ensure!(
        matches_overlay(&parse_file(yaml.as_bytes())?, source, desired),
        "editing {FILE} would change unrelated values or misrepresent a managed provider"
    );
    Ok(yaml)
}
