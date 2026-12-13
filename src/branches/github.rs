use super::policy::Mutation;
use super::{flag, text, Branch};
use crate::api::{seg, Api};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

// REST's per-branch protection document does not identify its originating pattern.
// Updating that document could shadow a wildcard rule or replace unrelated restrictions.
const INVENTORY: &str = r#"query ClassicPatterns($owner:String!, $name:String!, $after:String) {
  repository(owner:$owner,name:$name) { branchProtectionRules(first:100,after:$after) {
    nodes { pattern } pageInfo { hasNextPage endCursor }
  } }
}"#;
const REF: &str = r#"query ClassicRef($owner:String!, $name:String!, $ref:String!) {
  repository(owner:$owner,name:$name) { id defaultBranchRef { name } ref(qualifiedName:$ref) { id
    branchProtectionRule { id pattern allowsDeletions allowsForcePushes bypassForcePushAllowances(first:1){totalCount}
      requiresApprovingReviews requiredApprovingReviewCount dismissesStaleReviews
      requiresStatusChecks requiresStrictStatusChecks requiredStatusCheckContexts requiredStatusChecks { context app { id } }
      isAdminEnforced restrictsPushes restrictsReviewDismissals requiresCodeOwnerReviews requireLastPushApproval
      requiresCommitSignatures requiresConversationResolution requiresDeployments requiresLinearHistory lockBranch blocksCreations
      bypassPullRequestAllowances(first:1){totalCount}
    }
  } }
}"#;
const CREATE: &str = r#"mutation CreateClassic($input:CreateBranchProtectionRuleInput!) {
  createBranchProtectionRule(input:$input){branchProtectionRule{id}}
}"#;
const UPDATE: &str = r#"mutation UpdateClassic($input:UpdateBranchProtectionRuleInput!) {
  updateBranchProtectionRule(input:$input){branchProtectionRule{id}}
}"#;

fn variables(repo: &str) -> Result<Value> {
    let (owner, name) = repo.split_once('/').context("expected owner/repo")?;
    Ok(json!({"owner":owner,"name":name}))
}
fn graphql(api: &Api, query: &str, variables: Value) -> Result<Value> {
    let mut response = api.send(
        "POST",
        "/graphql",
        &json!({"query":query,"variables":variables}),
    )?;
    if let Some(errors) = response.get("errors") {
        ensure!(
            errors.as_array().is_some_and(Vec::is_empty),
            "GitHub GraphQL: {errors}"
        );
    }
    ensure!(response["data"].is_object(), "missing GitHub GraphQL data");
    Ok(response["data"].take())
}
pub(super) fn patterns(api: &Api, repo: &str) -> Result<BTreeSet<String>> {
    let mut vars = variables(repo)?;
    let mut seen = BTreeSet::new();
    let mut result = BTreeSet::new();
    loop {
        let data = graphql(api, INVENTORY, vars.clone())?;
        let conn = &data["repository"]["branchProtectionRules"];
        for node in conn["nodes"]
            .as_array()
            .context("missing classic protection rule inventory")?
        {
            let pattern = text(node, "pattern")?;
            ensure!(
                result.insert(pattern.to_owned()),
                "ambiguous duplicate classic pattern {pattern}"
            );
        }
        let page = &conn["pageInfo"];
        if !flag(page, "hasNextPage")? {
            break;
        }
        let cursor = text(page, "endCursor")?;
        ensure!(
            seen.insert(cursor.to_owned()),
            "GitHub repeated a branch protection cursor"
        );
        vars["after"] = json!(cursor);
    }
    Ok(result)
}

impl Branch {
    pub(super) fn load(
        api: &Api,
        repo: &str,
        name: &str,
        default_selector: bool,
        protected: bool,
    ) -> Result<Self> {
        let mut vars = variables(repo)?;
        vars["ref"] = json!(format!("refs/heads/{name}"));
        let mut data = graphql(api, REF, vars)?;
        let repository = &mut data["repository"];
        let repo_id = text(repository, "id")?.to_owned();
        if default_selector {
            ensure!(
                text(&repository["defaultBranchRef"], "name")? == name,
                "default branch changed during read; re-plan"
            );
        }
        let ref_id = text(&repository["ref"], "id")?.to_owned();
        let rule = repository["ref"]
            .get_mut("branchProtectionRule")
            .with_context(|| format!("missing or inaccessible ref or classic rule for {name}"))?
            .take();
        ensure!(
            rule.is_null() || rule.is_object(),
            "malformed protection on {name}"
        );
        let path = format!("/repos/{repo}/rules/branches/{}", seg(name));
        let mut rulesets = BTreeMap::<String, BTreeSet<String>>::new();
        for item in api.pages(&path)? {
            let kind = text(&item, "type")?;
            let source = item["ruleset_source"].as_str().unwrap_or("unknown source");
            let id = item["ruleset_id"]
                .as_u64()
                .map(|id| format!(" #{id}"))
                .unwrap_or_default();
            rulesets
                .entry(kind.into())
                .or_default()
                .insert(format!("{source}{id}"));
        }
        ensure!(
            protected == (!rule.is_null() || !rulesets.is_empty()),
            "inconsistent protection reads on {name}: protected flag, classic rule and active rulesets disagree"
        );
        Ok(Self {
            repo_id,
            ref_id,
            rule,
            rulesets,
        })
    }
}

pub(super) fn read_branch(api: &Api, repo: &str, selector: &str, name: &str) -> Result<Branch> {
    let item = api
        .optional(&format!("/repos/{repo}/branches/{}", seg(name)))?
        .with_context(|| format!("branch {name} is missing or inaccessible"))?;
    ensure!(
        text(&item, "name")? == name,
        "branch {name} moved or was renamed"
    );
    Branch::load(
        api,
        repo,
        name,
        selector == "@default",
        flag(&item, "protected")?,
    )
}

pub(super) fn write(api: &Api, name: &str, input: &Mutation) -> Result<()> {
    let (query, field) = match input {
        Mutation::Create { .. } => (CREATE, "createBranchProtectionRule"),
        Mutation::Update { .. } => (UPDATE, "updateBranchProtectionRule"),
    };
    let data = graphql(api, query, json!({"input":input}))
        .with_context(|| format!("writing classic protection on {name}"))?;
    let id = text(&data[field]["branchProtectionRule"], "id")
        .with_context(|| format!("unconfirmed update for {name}"))?;
    if let Mutation::Update {
        branch_protection_rule_id,
        ..
    } = input
    {
        ensure!(
            branch_protection_rule_id == id,
            "GitHub returned a different protection rule for {name}"
        );
    }
    Ok(())
}
