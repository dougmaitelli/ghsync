use super::{count, flag, text, Branch};
use crate::report::{Row, Status};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

impl Branch {
    fn rule_notes(&self) -> String {
        self.rulesets
            .iter()
            .map(|(kind, sources)| {
                format!(
                    "{kind} ({})",
                    sources.iter().cloned().collect::<Vec<_>>().join(", ")
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
    fn overlaps(&self, field: &str) -> bool {
        self.rulesets.keys().any(|kind| match kind.as_str() {
            "pull_request" => field.starts_with("reviews."),
            "required_status_checks" => field.starts_with("requiredStatusChecks."),
            "deletion" => field == "allowDeletions",
            "non_fast_forward" => field == "allowForcePushes",
            "required_signatures"
            | "required_linear_history"
            | "required_deployments"
            | "creation" => false,
            _ => true, // Unknown interactions must not be reported compliant.
        })
    }
}

// A context name alone does not encode its producing integration. Keep the ID in
// target-local memory, never in portable policy. Reject inconsistent/partial lists.
fn bindings(rule: &Value) -> Result<BTreeMap<&str, Option<&str>>> {
    let mut result = BTreeMap::new();
    let checks = rule
        .get("requiredStatusChecks")
        .context("missing required status check bindings")?;
    let names = rule
        .get("requiredStatusCheckContexts")
        .context("missing required status check contexts")?;
    if checks.is_null() && names.is_null() && !flag(rule, "requiresStatusChecks")? {
        return Ok(result);
    }
    for check in checks
        .as_array()
        .context("invalid required status check bindings")?
    {
        let name = text(check, "context")?;
        let app = check.get("app").context("missing check app binding")?;
        let id = if app.is_null() {
            None
        } else {
            Some(text(app, "id")?)
        };
        ensure!(
            result.insert(name, id).is_none(),
            "ambiguous status check context {name}"
        );
    }
    let names = names
        .as_array()
        .context("invalid required status check contexts")?
        .iter()
        .map(|v| v.as_str().context("invalid check context"))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        names.len() == result.len()
            && names
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .eq(result.keys().copied()),
        "status check names and app bindings disagree"
    );
    Ok(result)
}

const FIELDS: [(&str, &str); 6] = [
    ("reviews.requiredApprovals", "requiredApprovingReviewCount"),
    ("reviews.dismissStale", "dismissesStaleReviews"),
    ("requiredStatusChecks.strict", "requiresStrictStatusChecks"),
    ("requiredStatusChecks.contexts", "requiredStatusChecks"),
    ("allowForcePushes", "allowsForcePushes"),
    ("allowDeletions", "allowsDeletions"),
];
fn group(field: &str) -> Option<&'static str> {
    if field.starts_with("reviews.") {
        Some("requiresApprovingReviews")
    } else if field.starts_with("requiredStatusChecks.") {
        Some("requiresStatusChecks")
    } else {
        None
    }
}
fn observed(rule: &Value, field: &str, key: &str) -> Result<Value> {
    if rule.is_null() || group(field).map(|g| flag(rule, g)).transpose()? == Some(false) {
        return Ok(Value::Null);
    }
    match key {
        "requiredStatusChecks" => Ok(json!(bindings(rule)?.keys().collect::<Vec<_>>())),
        "requiredApprovingReviewCount" => Ok(json!(rule[key]
            .as_u64()
            .filter(|n| *n <= 6)
            .context("invalid required approval count")?)),
        _ => Ok(json!(flag(rule, key)?)),
    }
}
fn set_field(obj: &mut Value, field: &str, value: Value) {
    if let Some((section, key)) = field.split_once('.') {
        obj[section][key] = value;
    } else {
        obj[field] = value;
    }
}
fn field_value<'a>(obj: &'a Value, field: &str) -> Option<&'a Value> {
    if let Some((section, key)) = field.split_once('.') {
        obj.get(section)?.get(key)
    } else {
        obj.get(field)
    }
}
pub(super) fn capture_rule(
    branch: &Branch,
    name: &str,
    warnings: &mut Vec<String>,
) -> Result<Value> {
    let rule = &branch.rule;
    let mut out = json!({});
    if !branch.rulesets.is_empty() {
        warnings.push(format!(
            "{name}: active rulesets are unmanaged: {}",
            branch.rule_notes()
        ));
    }
    if rule.is_null() {
        return Ok(out);
    }
    let pattern = text(rule, "pattern")?;
    if pattern != name {
        warnings.push(format!(
            "{name}: classic pattern {pattern:?} is not an exact rule; not captured"
        ));
        return Ok(out);
    }
    for key in [
        "isAdminEnforced",
        "restrictsPushes",
        "restrictsReviewDismissals",
        "requiresCodeOwnerReviews",
        "requireLastPushApproval",
        "requiresCommitSignatures",
        "requiresConversationResolution",
        "requiresDeployments",
        "requiresLinearHistory",
        "lockBranch",
        "blocksCreations",
    ] {
        if flag(rule, key)? {
            warnings.push(format!(
                "{name}: {key} is not portable and was not captured"
            ));
        }
    }
    if count(rule, "bypassPullRequestAllowances")? > 0 {
        warnings.push(format!("{name}: PR bypass actors were not captured"));
    }
    for (field, key) in FIELDS {
        let value = observed(rule, field, key)?;
        if value.is_null() || branch.overlaps(field) {
            continue;
        }
        if field == "allowForcePushes" && count(rule, "bypassForcePushAllowances")? != 0 {
            warnings.push(format!(
                "{name}: actor-specific force pushes are not representable; omitted {field}"
            ));
        } else if key == "requiredStatusChecks" && bindings(rule)?.values().any(Option::is_some) {
            warnings.push(format!(
                "{name}: app-bound status checks are not portable; omitted {field}"
            ));
        } else {
            set_field(&mut out, field, value);
        }
    }
    Ok(out)
}

fn context_names(value: &Value) -> Result<BTreeSet<&str>> {
    value
        .as_array()
        .context("expected context list")?
        .iter()
        .map(|v| v.as_str().context("invalid context name"))
        .collect()
}
fn reduction(key: &str, current: &Value, desired: &Value) -> Result<bool> {
    if current.is_null() {
        return Ok(false);
    }
    Ok(match key {
        "allowsForcePushes" | "allowsDeletions" => current == false && desired == true,
        "dismissesStaleReviews" | "requiresStrictStatusChecks" => {
            current == true && desired == false
        }
        "requiredApprovingReviewCount" => desired.as_u64() < current.as_u64(),
        "requiredStatusChecks" => !context_names(current)?.is_subset(&context_names(desired)?),
        _ => false,
    })
}
#[derive(Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    requires_approving_reviews: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required_approving_review_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dismisses_stale_reviews: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requires_status_checks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requires_strict_status_checks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required_status_checks: Option<Vec<Check>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allows_force_pushes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allows_deletions: Option<bool>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Check {
    context: String,
    app_id: String,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub(super) enum Mutation {
    Create {
        repository_id: String,
        pattern: String,
        #[serde(flatten)]
        settings: Settings,
    },
    Update {
        branch_protection_rule_id: String,
        #[serde(flatten)]
        settings: Settings,
    },
}

#[derive(Debug, PartialEq)]
pub(super) struct BranchChange {
    pub(super) selector: String,
    pub(super) name: String,
    repo_id: String,
    ref_id: String,
    before: BTreeMap<&'static str, Value>,
    pub(super) input: Mutation,
}

pub(super) struct Edit {
    pub(super) rows: Vec<Row>,
    pub(super) change: Option<BranchChange>,
    pub(super) blocked: bool,
}

// Compare what the approved operation was based on, not just its wire input:
// lowering three approvals to one is not the same operation as lowering two to one.
// Activating a parent can also make dormant settings effective.
fn baseline(
    rule: &Value,
    desired: &Value,
    settings: &Settings,
) -> Result<BTreeMap<&'static str, Value>> {
    let mut before = BTreeMap::new();
    if rule.is_null() {
        return Ok(before);
    }
    for (field, key) in FIELDS {
        let parent = group(field);
        let activating = match parent {
            Some("requiresApprovingReviews") => settings.requires_approving_reviews.is_some(),
            Some("requiresStatusChecks") => settings.requires_status_checks.is_some(),
            _ => false,
        };
        if !activating && field_value(desired, field).is_none() {
            continue;
        }
        if let Some(g) = parent {
            before.insert(g, json!(flag(rule, g)?));
        }
        let value = if key == "requiredStatusChecks" {
            json!(bindings(rule)?)
        } else {
            rule.get(key)
                .with_context(|| format!("missing GitHub {key}"))?
                .clone()
        };
        before.insert(key, value);
    }
    if settings.requires_approving_reviews.is_some() {
        for key in [
            "restrictsReviewDismissals",
            "requiresCodeOwnerReviews",
            "requireLastPushApproval",
        ] {
            before.insert(key, json!(flag(rule, key)?));
        }
        before.insert(
            "bypassPullRequestAllowances",
            json!(count(rule, "bypassPullRequestAllowances")?),
        );
    }
    Ok(before)
}

pub(super) fn reconcile(
    branch: &Branch,
    selector: &str,
    name: &str,
    desired: &Value,
) -> Result<Edit> {
    let rule = &branch.rule;
    let create = rule.is_null();
    if !create {
        text(rule, "id")?;
    }
    let mut rows = Vec::new();
    let mut settings = Settings::default();
    let mut blocked = false;
    let blocker = if !create && text(rule, "pattern")? != name {
        Some(format!(
            "protected by classic pattern {}; will not shadow or edit a wildcard",
            rule["pattern"]
        ))
    } else if create && !branch.rulesets.is_empty() {
        Some(format!(
            "ruleset-only protection; will not create a local substitute: {}",
            branch.rule_notes()
        ))
    } else {
        None
    };
    for (field, key) in FIELDS {
        let Some(wanted) = field_value(desired, field) else {
            continue;
        };
        let path = format!("branches.{selector}.{field}");
        let reason = if blocker.is_some() {
            blocker.clone()
        } else if branch.overlaps(field) {
            Some(format!(
                "active ruleset also governs this setting: {}",
                branch.rule_notes()
            ))
        } else if !create
            && field == "allowForcePushes"
            && count(rule, "bypassForcePushAllowances")? != 0
        {
            Some("actor-specific force-push allowances cannot be expressed as a boolean".into())
        } else {
            None
        };
        if let Some(reason) = reason {
            blocked = true;
            rows.push(Row::new(path, Value::Null, wanted.clone(), Status::Blocked).note(reason));
            continue;
        }
        let current = if create && matches!(key, "allowsForcePushes" | "allowsDeletions") {
            // On an unprotected branch these permissions are already granted.
            Value::Bool(true)
        } else {
            observed(rule, field, key)?
        };
        let normalized;
        let wanted = if key == "requiredStatusChecks" {
            normalized = json!(context_names(wanted)?);
            &normalized
        } else {
            wanted
        };
        let status = if &current == wanted {
            Status::Compliant
        } else {
            Status::Change
        };
        let mut notes = Vec::new();
        if !branch.rulesets.is_empty() {
            notes.push(format!(
                "separate active rulesets not managed: {}",
                branch.rule_notes()
            ));
        }
        if status == Status::Change {
            if reduction(key, &current, wanted)? {
                notes.push("protection reduction".into());
            }
            let boolean = || {
                wanted
                    .as_bool()
                    .with_context(|| format!("expected boolean {field}"))
            };
            match key {
                "requiredStatusChecks" => {
                    let old = if create {
                        BTreeMap::new()
                    } else {
                        bindings(rule)?
                    };
                    let names = context_names(wanted)?;
                    if let Some((bound, _)) = old
                        .iter()
                        .find(|(context, app)| app.is_some() && !names.contains(**context))
                    {
                        blocked = true;
                        rows.push(
                            Row::new(path, current, wanted.clone(), Status::Blocked).note(format!(
                            "removing {bound:?} would discard its unmanaged GitHub App restriction"
                        )),
                        );
                        continue;
                    }
                    settings.required_status_checks = Some(
                        names
                            .into_iter()
                            .map(|context| Check {
                                context: context.into(),
                                // Omission infers the last reporting app. Portable contexts are any-source.
                                app_id: old.get(context).copied().flatten().unwrap_or("any").into(),
                            })
                            .collect(),
                    );
                }
                "requiredApprovingReviewCount" => {
                    settings.required_approving_review_count =
                        Some(wanted.as_u64().context("expected approval count")?)
                }
                "dismissesStaleReviews" => settings.dismisses_stale_reviews = Some(boolean()?),
                "requiresStrictStatusChecks" => {
                    settings.requires_strict_status_checks = Some(boolean()?)
                }
                "allowsForcePushes" => settings.allows_force_pushes = Some(boolean()?),
                "allowsDeletions" => settings.allows_deletions = Some(boolean()?),
                _ => unreachable!("unknown branch setting"),
            }
            if let Some(g) = group(field)
                && (create || !flag(rule, g)?)
            {
                let (enabled, section, note) = if g == "requiresApprovingReviews" {
                    (
                        &mut settings.requires_approving_reviews,
                        "reviews",
                        "require pull request reviews before merging",
                    )
                } else {
                    (
                        &mut settings.requires_status_checks,
                        "requiredStatusChecks",
                        "require status checks before merging",
                    )
                };
                if enabled.is_none() {
                    *enabled = Some(true);
                    rows.push(
                        Row::new(
                            format!("branches.{selector}.{section}.enabled"),
                            json!(false),
                            json!(true),
                            Status::Change,
                        )
                        .note(note),
                    );
                }
            }
        }
        let row = Row::new(path, current, wanted.clone(), status);
        rows.push(if notes.is_empty() {
            row
        } else {
            row.note(notes.join("; "))
        });
    }
    let change = if blocked || settings == Settings::default() {
        None
    } else {
        let before = baseline(rule, desired, &settings)?;
        let input = if create {
            // Preserve existing permissions when another setting needs a new rule.
            settings.allows_force_pushes.get_or_insert(true);
            settings.allows_deletions.get_or_insert(true);
            Mutation::Create {
                repository_id: branch.repo_id.clone(),
                pattern: name.into(),
                settings,
            }
        } else {
            Mutation::Update {
                branch_protection_rule_id: text(rule, "id")?.into(),
                settings,
            }
        };
        Some(BranchChange {
            selector: selector.into(),
            name: name.into(),
            repo_id: branch.repo_id.clone(),
            ref_id: branch.ref_id.clone(),
            before,
            input,
        })
    };
    Ok(Edit {
        rows,
        change,
        blocked,
    })
}
