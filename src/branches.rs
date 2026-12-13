mod github;
mod policy;
#[cfg(test)]
mod tests;

use crate::{
    api::{seg, Api},
    report::Row,
};
use anyhow::{ensure, Context, Result};
use github::{patterns, read_branch};
use policy::{capture_rule, reconcile, BranchChange};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing or invalid GitHub {key}"))
}
fn flag(value: &Value, key: &str) -> Result<bool> {
    value[key]
        .as_bool()
        .with_context(|| format!("missing or invalid GitHub {key}"))
}
fn count(value: &Value, key: &str) -> Result<u64> {
    value[key]["totalCount"]
        .as_u64()
        .with_context(|| format!("missing or invalid {key}.totalCount"))
}
struct Branch {
    repo_id: String,
    ref_id: String,
    rule: Value, // Explicit GraphQL null means no classic rule. Missing is an error.
    rulesets: BTreeMap<String, BTreeSet<String>>,
}
pub fn capture(
    api: &Api,
    repo: &str,
    meta: &Value,
    warnings: &mut Vec<String>,
) -> Result<Option<Value>> {
    let default = text(meta, "default_branch")?;
    let mut patterns = patterns(api, repo)?;
    let branches = api.pages(&format!("/repos/{repo}/branches?protected=true"))?;
    let mut seen = BTreeSet::new();
    let mut result = Map::new();
    for item in branches {
        let name = text(&item, "name")?;
        ensure!(
            seen.insert(name.to_owned()) && flag(&item, "protected")?,
            "inconsistent protected branch listing for {name}"
        );
        let branch = Branch::load(api, repo, name, name == default, true)?;
        if !branch.rule.is_null() {
            let pattern = text(&branch.rule, "pattern")?;
            // A wildcard can have more than one matching ref.
            if pattern == name {
                ensure!(
                    patterns.remove(name),
                    "effective rule for {name} missing from classic inventory"
                );
            } else {
                ensure!(
                    patterns.contains(pattern),
                    "effective wildcard {pattern} missing from classic inventory"
                );
            }
        } else {
            ensure!(
                !patterns.contains(name),
                "exact rule for {name} missing from ref read"
            );
        }
        let value = capture_rule(&branch, name, warnings)?;
        if value.as_object().is_some_and(|v| !v.is_empty()) {
            if name == "@default" && name != default {
                warnings.push(
                    "literal branch @default conflicts with the portable selector; omitted".into(),
                );
            } else {
                result.insert(
                    if name == default { "@default" } else { name }.into(),
                    value,
                );
            }
        }
    }
    for pattern in patterns {
        // A literal rule is allowed to outlive its branch. Distinguish that from a
        // live branch missing in the protected=true result rather than silently
        // losing an exact protection on capture.
        if !pattern.contains(['*', '?', '[', '\\']) {
            let path = format!("/repos/{repo}/branches/{}", seg(&pattern));
            ensure!(
                api.optional(&path)?.is_none(),
                "existing branch {pattern} with an exact rule was missing from the protected branch inventory"
            );
        }
        warnings.push(format!(
            "classic pattern {pattern:?} not captured: wildcard or no matching protected branch"
        ));
    }
    Ok((!result.is_empty()).then_some(Value::Object(result)))
}

fn selectors<'a>(
    meta: &'a Value,
    desired: &'a Value,
) -> Result<Vec<(&'a str, &'a str, &'a Value)>> {
    let mut names = BTreeSet::new();
    desired
        .as_object()
        .context("expected branch selectors")?
        .iter()
        .map(|(selector, value)| {
            let name = if selector == "@default" {
                text(meta, "default_branch")?
            } else {
                selector
            };
            ensure!(
                names.insert(name),
                "multiple selectors resolve to branch {name}"
            );
            Ok((selector.as_str(), name, value))
        })
        .collect()
}

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    changes: Vec<BranchChange>,
    blocked: bool,
}

impl Plan {
    pub fn needs_write(&self) -> bool {
        !self.changes.is_empty()
    }
}

pub fn plan(api: &Api, repo: &str, meta: &Value, desired: &Value) -> Result<(Plan, Vec<Row>)> {
    let mut plan = Plan::default();
    let mut rows = Vec::new();
    for (selector, name, value) in selectors(meta, desired)? {
        let branch = read_branch(api, repo, selector, name)
            .with_context(|| format!("reading branch {name}"))?;
        let edit = reconcile(&branch, selector, name, value)
            .with_context(|| format!("planning branch {name}"))?;
        plan.changes.extend(edit.change);
        plan.blocked |= edit.blocked;
        rows.extend(edit.rows);
    }
    Ok((plan, rows))
}

pub fn apply(api: &Api, repo: &str, meta: &Value, desired: &Value, approved: &Plan) -> Result<()> {
    ensure!(!approved.blocked, "branch plan contains blocked settings");
    for change in &approved.changes {
        let name = &change.name;
        let selector = &change.selector;
        if selector == "@default" {
            ensure!(
                text(meta, "default_branch")? == name,
                "default branch changed since approval; re-plan"
            );
        }
        let value = desired
            .get(selector)
            .with_context(|| format!("missing approved branch selector {selector}"))?;
        let branch = read_branch(api, repo, selector, name)
            .with_context(|| format!("re-reading branch {name}"))?;
        let fresh = reconcile(&branch, selector, name, value)?;
        ensure!(fresh.change.as_ref() == Some(change), "branch {name} ({selector}): protection or branch identity changed since approval; re-plan before writing");
        github::write(api, name, &change.input)?;
    }
    Ok(())
}
