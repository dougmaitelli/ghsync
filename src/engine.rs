use crate::{
    api::Api,
    branches, funding, labels,
    policy::Policy,
    report::{Diff, RepoReport, Row, Status},
    settings,
};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::{Map, Value};

pub struct Target {
    repo: String,
    desired: Value,
    exemptions: Vec<Row>,
}

impl Target {
    pub fn resolve(policy: &Policy, cli: &[String]) -> Result<Vec<Self>> {
        policy
            .select(cli)?
            .into_iter()
            .map(|repo| {
                let (desired, exemptions) = policy.effective(&repo)?;
                Ok(Self {
                    repo,
                    desired,
                    exemptions,
                })
            })
            .collect()
    }
}

fn metadata(api: &Api, repo: &str) -> Result<Value> {
    let meta = api.get(&format!("/repos/{repo}"))?;
    ensure!(
        meta["full_name"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(repo)),
        "repository identity does not match {repo}"
    );
    ensure!(
        meta["id"].is_u64() && meta["archived"].is_boolean(),
        "incomplete repository metadata"
    );
    Ok(meta)
}

#[derive(Serialize)]
struct CapturedPolicy {
    version: u8,
    standard: Value,
    targets: Vec<String>,
}

pub fn capture(api: &Api, repo: &str) -> Result<(String, Vec<String>)> {
    let meta = metadata(api, repo)?;
    let mut standard = settings::capture(&meta)?;
    let mut warnings = Vec::new();
    if let Some(v) =
        labels::capture(api, repo, &mut warnings).context("capture repository labels")?
    {
        standard["labels"] = v;
    }
    if let Some(v) =
        branches::capture(api, repo, &meta, &mut warnings).context("capture branch protection")?
    {
        standard["branches"] = v;
    }
    if let Some(v) = funding::capture(api, repo, &meta, &mut warnings).context("capture funding")? {
        standard["funding"] = v;
    }
    let yaml = serde_yaml::to_string(&CapturedPolicy {
        version: 1,
        standard,
        targets: Vec::new(),
    })?;
    Policy::parse(&yaml).context("captured settings cannot be represented by policy version 1")?;
    Ok((yaml, warnings))
}

struct Inspection {
    meta: Value,
    patch: Map<String, Value>,
    branches: Option<branches::Plan>,
    labels: Option<labels::Plan>,
    funding: Option<funding::Plan>,
    report: RepoReport,
}

fn collect<P>(rows: &mut Vec<Row>, section: &str, result: Result<(P, Vec<Row>)>) -> Option<P> {
    match result {
        Ok((plan, mut diff)) => {
            rows.append(&mut diff);
            Some(plan)
        }
        Err(e) => {
            rows.push(Row::blocker(section, format!("{e:#}")));
            None
        }
    }
}

fn inspect_direct(api: &Api, target: &Target) -> Inspection {
    let repo = &target.repo;
    let mut rows = target.exemptions.clone();
    let mut patch = Map::new();
    let mut meta = Value::Null;
    let mut branches = None;
    let mut labels = None;
    match metadata(api, repo) {
        Err(e) => rows.push(Row::blocker("repository", format!("{e:#}"))),
        Ok(v) => {
            meta = v;
            if meta["archived"] == true {
                rows.push(Row::blocker(
                    "repository",
                    "archived repository; remove the target or unarchive it separately",
                ));
            }
            let (mut r, p) = settings::plan(&meta, &target.desired);
            rows.append(&mut r);
            patch = p;
            if patch.get("has_projects") == Some(&Value::Bool(true))
                && meta["owner"]["type"] == "Organization"
            {
                let owner = repo.split_once('/').expect("validated owner/repo").0;
                match api.get(&format!("/orgs/{owner}")) {
                    Ok(org) if org["has_repository_projects"] == true => (),
                    Ok(_) => rows.push(Row::blocker(
                        "features.projects",
                        "cannot confirm organization allows repository projects",
                    )),
                    Err(e) => rows.push(Row::blocker(
                        "features.projects",
                        format!("read organization project policy: {e:#}"),
                    )),
                }
            }
            if let Some(desired) = target.desired.get("labels") {
                labels = collect(&mut rows, "labels", labels::plan(api, repo, desired));
            }
            if let Some(desired) = target.desired.get("branches") {
                branches = collect(
                    &mut rows,
                    "branches",
                    branches::plan(api, repo, &meta, desired),
                );
            }
        }
    }
    rows.sort_by(|a, b| a.field.cmp(&b.field));
    Inspection {
        meta,
        patch,
        branches,
        labels,
        funding: None,
        report: RepoReport {
            repo: repo.clone(),
            rows: Diff {
                direct: rows,
                ..Diff::default()
            },
            execution: None,
            pull_request: None,
        },
    }
}

fn inspect(api: &Api, target: &Target) -> Inspection {
    let mut state = inspect_direct(api, target);
    if !state.meta.is_null()
        && let Some(desired) = target.desired.get("funding")
    {
        // Check PR availability under the approved *resulting* repository settings.
        if let Some(prs) = state.patch.get("has_pull_requests") {
            state.meta["has_pull_requests"] = prs.clone();
        }
        state.funding = collect(
            &mut state.report.rows.proposals,
            "funding",
            funding::plan(api, &target.repo, &state.meta, desired),
        );
        state.report.pull_request = state.funding.as_ref().and_then(|p| p.pr_url(&target.repo));
    }
    state
}

impl Inspection {
    fn direct_writes(&self) -> bool {
        !self.patch.is_empty()
            || self.labels.as_ref().is_some_and(labels::Plan::needs_write)
            || self
                .branches
                .as_ref()
                .is_some_and(branches::Plan::needs_write)
    }

    fn proposal(&self) -> Option<&funding::Plan> {
        self.funding.as_ref().filter(|p| p.needs_write())
    }

    fn same_repository(&self, meta: &Value) -> bool {
        self.meta["id"] == meta["id"] && self.meta["default_branch"] == meta["default_branch"]
    }

    fn replace_direct(&mut self, mut fresh: Self) {
        // Verification may discover new direct drift, but must never replace the
        // funding operation the user will be offered with a newly calculated one.
        fresh.report.rows.proposals = std::mem::take(&mut self.report.rows.proposals);
        fresh.report.pull_request = self.report.pull_request.take();
        fresh.funding = self.funding.take();
        *self = fresh;
    }

    fn fail(&mut self, section: &str, why: impl Into<String>) {
        self.report.rows.direct.push(Row::blocker(section, why));
        self.report.execution = Some("failed");
    }

    fn write_direct(&mut self, api: &Api, target: &Target) -> Result<()> {
        if !self.patch.is_empty() {
            let patch = Value::Object(std::mem::take(&mut self.patch));
            api.send("PATCH", &format!("/repos/{}", target.repo), &patch)
                .context("update repository settings")?;
        }
        if let Some(plan) = self.branches.as_ref().filter(|p| p.needs_write()) {
            branches::apply(
                api,
                &target.repo,
                &self.meta,
                &target.desired["branches"],
                plan,
            )
            .context("update branch protection")?;
        }
        if let Some(plan) = self.labels.as_ref().filter(|p| p.needs_write()) {
            labels::apply(api, &target.repo, plan).context("sync repository labels")?;
        }
        Ok(())
    }
}

pub struct Fleet(Vec<Inspection>);

impl Fleet {
    pub fn plan(api: &Api, targets: &[Target]) -> Self {
        Self(targets.iter().map(|t| inspect(api, t)).collect())
    }

    pub fn has(&self, status: Status) -> bool {
        self.0.iter().any(|i| i.report.has(status))
    }

    pub fn reports(&self) -> impl Iterator<Item = &RepoReport> {
        self.0.iter().map(|i| &i.report)
    }

    pub fn direct_previews(&self) -> impl Iterator<Item = (&str, &[Row])> {
        self.0
            .iter()
            .filter(|s| s.direct_writes())
            .map(|s| (s.report.repo.as_str(), s.report.rows.direct.as_slice()))
    }

    pub fn proposals(&self) -> impl Iterator<Item = (&str, &str, &[Row])> {
        self.0.iter().filter_map(|s| {
            Some((
                s.report.repo.as_str(),
                s.proposal()?.description()?,
                s.report.rows.proposals.as_slice(),
            ))
        })
    }

    pub fn apply_direct(&mut self, api: &Api, targets: &[Target]) {
        let mut stopped = self.has(Status::Blocked);
        for (state, target) in self.0.iter_mut().zip(targets) {
            if stopped {
                state.report.execution = Some("unattempted");
                continue;
            }
            if !state.direct_writes() {
                state.report.execution = Some(if state.proposal().is_some() {
                    "PR deferred"
                } else if state.report.has(Status::Pending) {
                    "pending PR"
                } else {
                    "unchanged"
                });
                continue;
            }

            let fresh = inspect_direct(api, target);
            if fresh.report.has(Status::Blocked)
                || !state.same_repository(&fresh.meta)
                || fresh.patch != state.patch
                || fresh.branches != state.branches
                || fresh.labels != state.labels
            {
                state.replace_direct(fresh);
                state.fail(
                    "preflight",
                    "repository changed after planning; rerun before applying",
                );
                stopped = true;
                continue;
            }

            let written = state.write_direct(api, target);
            let verified = inspect_direct(api, target);
            let drift = !state.same_repository(&verified.meta)
                || verified.direct_writes()
                || verified.report.has(Status::Blocked);
            state.replace_direct(verified);
            if let Err(e) = written {
                state.fail("apply", format!("{e:#}"));
                stopped = true;
            } else if drift {
                state.fail(
                    "verification",
                    "direct changes not fully reconciled; inspect before retrying",
                );
                stopped = true;
            } else {
                state.report.execution = Some(if state.proposal().is_some() {
                    "direct verified; PR deferred"
                } else if state.report.has(Status::Pending) {
                    "direct verified; pending PR"
                } else {
                    "verified"
                });
            }
        }
    }

    pub fn apply_proposals(&mut self, api: &Api, targets: &[Target]) {
        if self.has(Status::Blocked) {
            return;
        }
        for (state, target) in self.0.iter_mut().zip(targets) {
            let Some(approved) = state.proposal() else {
                continue;
            };
            let result = (|| {
                let meta = metadata(api, &target.repo)?;
                ensure!(
                    state.same_repository(&meta) && meta["archived"] == false,
                    "repository changed before PR approval; re-plan"
                );
                funding::apply(
                    api,
                    &target.repo,
                    &meta,
                    &target.desired["funding"],
                    approved,
                )
            })();
            let mut verified = inspect(api, target);
            let drift = !state.same_repository(&verified.meta)
                || verified.direct_writes()
                || verified.proposal().is_some()
                || verified.report.has(Status::Blocked);
            if let Ok(Some(url)) = &result {
                verified.report.pull_request = Some(url.clone());
            }
            *state = verified;
            match result {
                Err(e) => state.fail("pull request", format!("{e:#}")),
                Ok(_) if drift => state.fail(
                    "verification",
                    "PR change not verified; inspect before retrying",
                ),
                Ok(_) => {
                    state.report.execution = Some(if state.report.has(Status::Pending) {
                        "pending PR"
                    } else {
                        "verified"
                    });
                    continue;
                }
            }
            break;
        }
    }
}
