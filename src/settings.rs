use crate::report::{Row, Status};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};

// Policy paths are portable; REST names are deliberately confined to this adapter.
const SETTINGS: &[(&str, &str, &str)] = &[
    ("features", "pullRequests", "has_pull_requests"),
    (
        "features",
        "pullRequestCreationPolicy",
        "pull_request_creation_policy",
    ),
    ("features", "issues", "has_issues"),
    ("features", "projects", "has_projects"),
    ("features", "wiki", "has_wiki"),
    ("features", "discussions", "has_discussions"),
    ("merge", "squash", "allow_squash_merge"),
    ("merge", "rebase", "allow_rebase_merge"),
    ("merge", "mergeCommit", "allow_merge_commit"),
    ("merge", "deleteBranchAfterMerge", "delete_branch_on_merge"),
];

fn current<'a>(meta: &'a Value, key: &str) -> Result<&'a Value> {
    let value = meta.get(key).with_context(|| {
        format!("GitHub did not return {key}; check credentials and feature availability")
    })?;
    ensure!(
        if key == "pull_request_creation_policy" {
            matches!(value.as_str(), Some("all" | "collaborators_only"))
        } else {
            value.is_boolean()
        },
        "unsupported value for {key}: {value}"
    );
    Ok(value)
}

pub fn capture(meta: &Value) -> Result<Value> {
    let mut standard = json!({});
    for &(section, field, api) in SETTINGS {
        standard[section][field] = current(meta, api)?.clone();
    }
    Ok(standard)
}

pub fn plan(meta: &Value, desired: &Value) -> (Vec<Row>, Map<String, Value>) {
    let mut rows = Vec::new();
    let mut patch = Map::new();
    let mut manages_merge_method = false;
    for &(section, key, api) in SETTINGS {
        let Some(want) = desired[section].get(key) else {
            continue;
        };
        let path = format!("{section}.{key}");
        manages_merge_method |= section == "merge" && key != "deleteBranchAfterMerge";
        match current(meta, api) {
            Err(err) => rows.push(
                Row::new(path, Value::Null, want.clone(), Status::Blocked).note(err.to_string()),
            ),
            Ok(got) => {
                let status = if got == want {
                    Status::Compliant
                } else {
                    patch.insert(api.to_owned(), want.clone());
                    Status::Change
                };
                rows.push(Row::new(path, got.clone(), want.clone(), status));
            }
        }
    }
    if manages_merge_method {
        let effective = [
            "allow_squash_merge",
            "allow_rebase_merge",
            "allow_merge_commit",
        ]
        .map(|k| {
            patch
                .get(k)
                .or_else(|| meta.get(k))
                .and_then(Value::as_bool)
        });
        if !effective.contains(&Some(true)) {
            rows.push(Row::blocker(
                "merge",
                "cannot confirm at least one merge method will remain enabled",
            ));
        }
    }
    (rows, patch)
}
