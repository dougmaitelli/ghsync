use anyhow::{bail, ensure, Result};
use serde_json::json;

use crate::api::Api;

use super::observe::{number, oid, open_pr, ref_sha, text};
use super::{message, url, Action, Plan, BRANCH, FILE, MARKER};

// GitHub has no atomic conditional PR close/create. Re-read the named refs
// and marked PR immediately before each visible mutation; never adopt a PR
// that appeared between approval and publication.
fn check_refs(
    api: &Api,
    repo: &str,
    plan: &Plan,
    head: Option<&str>,
    number: Option<u64>,
) -> Result<Option<u64>> {
    let meta = api.get(&format!("/repos/{repo}"))?;
    ensure!(
        text(&meta, "/default_branch")? == plan.base
            && plan.base != BRANCH
            && meta["has_pull_requests"].as_bool() == Some(true),
        "funding default branch or PR availability changed; re-plan"
    );
    let pr = open_pr(api, repo, &plan.base)?;
    ensure!(
        pr.as_ref().map(|p| p.number) == number
            && pr.as_ref().is_none_or(|p| Some(p.head.as_str()) == head)
            && ref_sha(api, repo, &plan.base)?.as_deref() == Some(plan.sha.as_str())
            && ref_sha(api, repo, BRANCH)?.as_deref() == head,
        "funding branches or PR changed during apply; re-plan"
    );
    Ok(pr.map(|p| p.number))
}

pub(super) fn execute(api: &Api, repo: &str, plan: &Plan) -> Result<Option<String>> {
    let root = format!("/repos/{repo}");
    let proposal_head = match &plan.action {
        Action::Clean | Action::Pending(_) => return Ok(None),
        Action::Blocked(reason) => bail!("{reason}"),
        Action::Close(pr) => {
            check_refs(api, repo, plan, Some(&pr.head), Some(pr.number))?;
            let closed = api.send(
                "PATCH",
                &format!("{root}/pulls/{}", pr.number),
                &json!({"state":"closed"}),
            )?;
            let n = number(&closed)?;
            ensure!(
                n == pr.number && closed["state"] == "closed",
                "GitHub did not confirm closing funding PR #{}",
                pr.number
            );
            return Ok(Some(url(repo, n)));
        }
        Action::Open { head } => head.clone(),
        Action::Publish {
            head,
            pr,
            tree,
            mode,
            content,
        } => {
            let created = api.send("POST", &format!("{root}/git/trees"), &json!({"base_tree":tree,"tree":[{"path":FILE,"mode":mode,"type":"blob","content":content}]}))?;
            let tree_sha = oid(&created, "/sha")?;
            let mut parents = vec![plan.sha.as_str()];
            if let Some(old) = head.as_deref()
                && old != plan.sha
            {
                parents.push(old);
            }
            let commit = api.send(
                "POST",
                &format!("{root}/git/commits"),
                &json!({"message":message(tree_sha),"tree":tree_sha,"parents":parents}),
            )?;
            let sha = oid(&commit, "/sha")?;
            check_refs(api, repo, plan, head.as_deref(), *pr)?;
            if head.is_some() {
                api.send(
                    "PATCH",
                    &format!("{root}/git/refs/heads/{BRANCH}"),
                    &json!({"sha":sha,"force":false}),
                )?;
            } else {
                api.send(
                    "POST",
                    &format!("{root}/git/refs"),
                    &json!({"ref":format!("refs/heads/{BRANCH}"),"sha":sha}),
                )?;
            }
            if pr.is_some() {
                let updated = check_refs(api, repo, plan, Some(sha), *pr)?;
                return Ok(updated.map(|n| url(repo, n)));
            }
            sha.to_owned()
        }
    };
    check_refs(api, repo, plan, Some(&proposal_head), None)?;
    let created = api.send("POST", &format!("{root}/pulls"), &json!({"head":BRANCH,"base":plan.base,"title":"chore: reconcile repository funding","body":format!("{MARKER}\nUpdate `{FILE}` to the managed funding policy.")}))?;
    Ok(Some(url(repo, number(&created)?)))
}
