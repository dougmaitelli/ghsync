mod file;
mod observe;
mod publish;
#[cfg(test)]
mod tests;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};

use crate::api::Api;
use crate::report::{Row, Status};
use file::{equivalent, matches_overlay, render};
use observe::{
    load_file, oid, open_pr, owned_parent, ref_sha, source, text, writable_tree, Pull, Source,
};

const FILE: &str = ".github/FUNDING.yml";
const BRANCH: &str = "ghsync-funding";
const MARKER: &str = "<!-- ghsync:funding:v1 -->";
type Providers = Map<String, Value>;

// Bind the provenance marker to the complete generated tree. An ordinary amend
// retains the message but changes the tree, and must never authorize a rewrite.
fn message(tree: &str) -> String {
    format!("Reconcile {FILE}\n\nManaged-by: ghsync/funding/v2\nGenerated-tree: {tree}")
}

fn url(repo: &str, number: u64) -> String {
    format!("https://github.com/{repo}/pull/{number}")
}

pub fn capture(
    api: &Api,
    repo: &str,
    meta: &Value,
    warnings: &mut Vec<String>,
) -> Result<Option<Value>> {
    Ok(
        match source(api, repo, text(meta, "/default_branch")?, None)? {
            Source::Local(file) => file.capture(warnings),
            Source::Inherited(_) => {
                warnings.push(format!("{FILE} is inherited from the account's public .github repository; omitted rather than creating local copies"));
                None
            }
            Source::Missing => None,
        },
    )
}

#[derive(Debug, PartialEq)]
enum Action {
    Clean,
    Blocked(&'static str),
    Pending(Pull),
    Close(Pull),
    Open {
        head: String,
    },
    Publish {
        head: Option<String>,
        pr: Option<u64>,
        tree: String,
        mode: String,
        content: String,
    },
}

#[derive(Debug, PartialEq)]
pub struct Plan {
    base: String,
    sha: String,
    action: Action,
}

impl Plan {
    pub fn needs_write(&self) -> bool {
        self.description().is_some()
    }

    pub fn description(&self) -> Option<&'static str> {
        match self.action {
            Action::Open { .. } | Action::Publish { pr: None, .. } => Some("create funding PR"),
            Action::Publish { pr: Some(_), .. } => Some("update funding PR"),
            Action::Close(_) => Some("close funding PR"),
            _ => None,
        }
    }

    pub fn pr_url(&self, repo: &str) -> Option<String> {
        let number = match &self.action {
            Action::Close(pr) | Action::Pending(pr) => pr.number,
            Action::Publish { pr: Some(n), .. } => *n,
            _ => return None,
        };
        Some(url(repo, number))
    }
}

fn action(
    api: &Api,
    repo: &str,
    base: &str,
    sha: &str,
    observed: &Source,
    desired: &Providers,
    enabled: Option<bool>,
) -> Result<Action> {
    let file = observed.file();
    let drift = desired
        .iter()
        .any(|(k, v)| !equivalent(k, file.and_then(|f| f.providers.get(k.as_str())), v));
    if enabled != Some(true) {
        return Ok(if !drift {
            Action::Clean
        } else if enabled == Some(false) {
            Action::Blocked("funding change requires pull requests, but they are disabled")
        } else {
            Action::Blocked(
                "funding change requires pull requests, but their availability is unknown",
            )
        });
    }
    let pr = open_pr(api, repo, base)?;
    if !drift && pr.is_none() {
        return Ok(Action::Clean);
    }
    ensure!(
        base != BRANCH,
        "funding PR branch {BRANCH} is the default branch"
    );
    let head = ref_sha(api, repo, BRANCH)?;
    ensure!(
        pr.as_ref().is_none_or(|p| head.as_ref() == Some(&p.head)),
        "funding PR head differs from its branch; re-plan"
    );
    if let Some(h) = &head {
        let commit = api.get(&format!("/repos/{repo}/commits/{h}"))?;
        let parent = owned_parent(&commit)?;
        if parent != sha {
            let diff = api.get(&format!(
                "/repos/{repo}/compare/{parent}...{sha}?per_page=1"
            ))?;
            ensure!(
                oid(&diff, "/merge_base_commit/sha")? == parent,
                "funding branch has diverged from rewritten default history; refusing to reuse it"
            );
        }
        if !drift && let Some(pr) = pr {
            return Ok(Action::Close(pr));
        }
        // An unrelated advance on the default branch doesn't obsolete an open
        // proposal. Without a PR, an old proposal may have been merged/reverted.
        if (parent == sha
            || (pr.is_some()
                && load_file(api, repo, Some(parent))?
                    .as_ref()
                    .map(|f| f.sha.as_str())
                    == observed.local_sha()))
            && matches_overlay(
                &load_file(api, repo, Some(h))?
                    .context("funding proposal is missing its file")?
                    .providers,
                file,
                desired,
            )
        {
            return Ok(match pr {
                Some(pr) => Action::Pending(pr),
                None => Action::Open { head: h.clone() },
            });
        }
    }
    let (tree, mode) = writable_tree(api, repo, sha, observed.local_sha())?;
    Ok(Action::Publish {
        head,
        pr: pr.map(|p| p.number),
        tree,
        mode,
        content: render(file, desired)?,
    })
}

fn rows(plan: &Plan, observed: &Source, desired: &Providers) -> Result<Vec<Row>> {
    let mut rows = Vec::with_capacity(desired.len());
    for (name, wanted) in desired {
        let current = observed.file().and_then(|f| f.providers.get(name.as_str()));
        let (status, note) = if equivalent(name, current, wanted) {
            (Status::Compliant, observed.label().to_owned())
        } else {
            match &plan.action {
                Action::Pending(pr) => (
                    Status::Pending,
                    format!("{}; pending PR #{}", observed.label(), pr.number),
                ),
                Action::Blocked(why) => (Status::Blocked, (*why).into()),
                _ => (
                    Status::Change,
                    format!(
                        "{}; {}",
                        observed.label(),
                        plan.description().context("missing funding action")?
                    ),
                ),
            }
        };
        rows.push(
            Row::new(
                format!("funding.file.{name}"),
                serde_json::to_value(current)?,
                wanted.clone(),
                status,
            )
            .note(note),
        );
    }
    if let Action::Close(pr) = &plan.action {
        rows.push(
            Row::new(
                "funding.pullRequest",
                json!(pr.number),
                Value::Null,
                Status::Change,
            )
            .note("close obsolete ghsync proposal; default already satisfies policy"),
        );
    }
    Ok(rows)
}

fn inspect(api: &Api, repo: &str, meta: &Value, desired: &Providers) -> Result<(Plan, Source)> {
    let base = text(meta, "/default_branch")?;
    let sha = ref_sha(api, repo, base)?.context("default branch does not exist")?;
    let observed = source(api, repo, base, Some(&sha))?;
    let action = action(
        api,
        repo,
        base,
        &sha,
        &observed,
        desired,
        meta["has_pull_requests"].as_bool(),
    )?;
    Ok((
        Plan {
            base: base.to_owned(),
            sha,
            action,
        },
        observed,
    ))
}

fn managed(desired: &Value) -> Result<&Providers> {
    desired["file"]
        .as_object()
        .filter(|p| !p.is_empty())
        .context("funding.file must contain managed providers")
}

pub fn plan(api: &Api, repo: &str, meta: &Value, desired: &Value) -> Result<(Plan, Vec<Row>)> {
    let desired = managed(desired)?;
    let (plan, observed) = inspect(api, repo, meta, desired)?;
    let rows = rows(&plan, &observed, desired)?;
    Ok((plan, rows))
}

pub fn apply(
    api: &Api,
    repo: &str,
    meta: &Value,
    desired: &Value,
    approved: &Plan,
) -> Result<Option<String>> {
    let (fresh, _) = inspect(api, repo, meta, managed(desired)?)?;
    ensure!(
        &fresh == approved,
        "funding action changed since approval; re-plan"
    );
    publish::execute(api, repo, approved)
}
