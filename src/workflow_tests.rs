use super::*;
use crate::{api::Api, test_support::HttpServer};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const BLOB: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ROOT: &str = "1111111111111111111111111111111111111111";
const DIRECTORY: &str = "2222222222222222222222222222222222222222";
const PROPOSAL: &str = "3333333333333333333333333333333333333333";
const TREE: &str = "4444444444444444444444444444444444444444";
const PROPOSED_BLOB: &str = "5555555555555555555555555555555555555555";

// Keep the default branch unchanged. The proposed file, commit, ref, and PR
// become readable only as the client creates each of them through the API.
#[derive(Default)]
struct Funding {
    tree: Value,
    commit: Value,
    branch: Value,
    pull: Option<Value>,
}

impl Funding {
    fn request(
        &mut self,
        repo: &str,
        method: &str,
        path: &str,
        query: &str,
        body: Value,
    ) -> (u16, Value) {
        match (method, path) {
            ("GET", "git/ref/heads/main") => (
                200,
                json!({"ref":"refs/heads/main","object":{"type":"commit","sha":BASE}}),
            ),
            ("GET", "contents/.github/FUNDING.yml") => {
                let (sha, content) = match query.strip_prefix("ref=") {
                    None | Some(BASE) => (BLOB, "github: [acme]\n"),
                    Some(PROPOSAL) if !self.commit.is_null() => (
                        PROPOSED_BLOB,
                        self.tree["tree"][0]["content"].as_str().unwrap(),
                    ),
                    _ => return (404, json!({})),
                };
                (
                    200,
                    json!({"type":"file","sha":sha,"encoding":"base64","content":STANDARD.encode(content)}),
                )
            }
            ("GET", "pulls") => (200, json!(self.pull.as_slice())),
            ("GET", "git/ref/heads/ghsync-funding") if !self.branch.is_null() => (
                200,
                json!({"ref":self.branch["ref"],"object":{"type":"commit","sha":self.branch["sha"]}}),
            ),
            ("GET", p) if p.strip_prefix("git/commits/") == Some(BASE) => {
                (200, json!({"tree":{"sha":ROOT}}))
            }
            ("GET", p) if p.strip_prefix("git/trees/") == Some(ROOT) => (
                200,
                json!({"truncated":false,"tree":[{"path":".github","type":"tree","mode":"040000","sha":DIRECTORY}]}),
            ),
            ("GET", p) if p.strip_prefix("git/trees/") == Some(DIRECTORY) => (
                200,
                json!({"truncated":false,"tree":[{"path":"FUNDING.yml","type":"blob","mode":"100644","sha":BLOB}]}),
            ),
            ("POST", "git/trees") => {
                self.tree = body;
                (201, json!({"sha":TREE}))
            }
            ("POST", "git/commits") => {
                self.commit = body;
                (201, json!({"sha":PROPOSAL}))
            }
            ("POST", "git/refs") if self.branch.is_null() => {
                self.branch = body;
                (201, self.branch.clone())
            }
            ("GET", p)
                if p.strip_prefix("commits/") == Some(PROPOSAL) && !self.commit.is_null() =>
            {
                (
                    200,
                    json!({"sha":PROPOSAL,"parents":[{"sha":self.commit["parents"][0]}],
                    "commit":{"message":self.commit["message"],"tree":{"sha":self.commit["tree"]}},
                    "files":[{"filename":self.tree["tree"][0]["path"],"status":"modified"}]}),
                )
            }
            ("POST", "pulls") if self.pull.is_none() => {
                let pr = json!({"number":17,"state":"open","html_url":format!("https://github.com/{repo}/pull/17"),
                    "head":{"ref":body["head"],"sha":self.branch["sha"],"repo":{"full_name":repo}},
                    "base":{"ref":body["base"],"sha":BASE,"repo":{"full_name":repo}},
                    "body":body["body"]});
                self.pull = Some(pr.clone());
                (201, pr)
            }
            _ => (
                404,
                json!({"message":format!("unknown fixture resource: {method} {path}")}),
            ),
        }
    }
}

struct Data {
    repos: BTreeMap<String, Value>,
    writes: Vec<(String, Value)>,
    funding: BTreeMap<String, Funding>,
    labels: BTreeMap<String, Vec<Value>>,
    resource_writes: Vec<String>,
    fail: Option<String>,
}

impl Data {
    fn request(&mut self, method: &str, url: &str, payload: Value) -> (u16, Value) {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        if method == "GET" && path == "/orgs/acme" {
            return (200, json!({"has_repository_projects":false}));
        }
        if path == "/graphql"
            && payload["query"]
                .as_str()
                .is_some_and(|s| s.contains("branchProtectionRules") && !s.contains("mutation"))
        {
            return (
                200,
                json!({"data":{"repository":{"id":"R_1","branchProtectionRules":{"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}),
            );
        }
        let Some(rest) = path.strip_prefix("/repos/") else {
            return (404, json!({}));
        };
        if let Some(meta) = self.repos.get_mut(rest) {
            return match method {
                "GET" => (200, meta.clone()),
                "PATCH" => {
                    self.writes.push((rest.into(), payload.clone()));
                    if self.fail.as_deref() == Some(rest) {
                        (403, json!({"message":"forbidden by policy"}))
                    } else {
                        meta.as_object_mut()
                            .unwrap()
                            .extend(payload.as_object().unwrap().clone());
                        (200, meta.clone())
                    }
                }
                _ => (405, json!({})),
            };
        }
        if method != "GET" {
            self.resource_writes.push(format!("{method} {path}"));
        }
        let Some((repo, resource)) = rest
            .match_indices('/')
            .nth(1)
            .map(|(i, _)| (&rest[..i], &rest[i + 1..]))
        else {
            return (404, json!({}));
        };
        if !self.repos.contains_key(repo) {
            return (404, json!({}));
        }
        if method == "GET" && resource == "branches" {
            return (200, json!([]));
        }
        if resource == "labels" || resource.starts_with("labels/") {
            let labels = self.labels.entry(repo.to_owned()).or_default();
            return match (method, resource.strip_prefix("labels/")) {
                ("GET", None) => (200, json!(labels)),
                ("GET", Some(name)) => labels
                    .iter()
                    .find(|v| v["name"] == name)
                    .map_or((404, json!({})), |v| (200, v.clone())),
                ("POST", None) => {
                    if !payload["color"].is_string() {
                        return (422, json!({"message":"color required"}));
                    }
                    let mut v =
                        json!({"id":labels.len()+1, "description":null, "archived_at":null});
                    v.as_object_mut()
                        .unwrap()
                        .extend(payload.as_object().unwrap().clone());
                    labels.push(v.clone());
                    (201, v)
                }
                _ => (405, json!({})),
            };
        }
        self.funding
            .entry(repo.into())
            .or_default()
            .request(repo, method, resource, query, payload)
    }
}

// A loopback GitHub boundary: tests exercise real request serialization, not a fake planner.
struct Server {
    http: HttpServer,
    data: Arc<Mutex<Data>>,
}
impl Server {
    fn start(names: &[&str]) -> Self {
        let repos = names.iter().enumerate().map(|(i, n)| (n.to_string(),json!({
            "id":i as u64+1,"full_name":n,"archived":false,"default_branch":"main","has_pull_requests":true,
            "pull_request_creation_policy":"all","has_issues":false,"has_projects":false,"has_wiki":false,"has_discussions":false,
            "allow_rebase_merge":true,"allow_merge_commit":false,"allow_squash_merge":true,"delete_branch_on_merge":false
        }))).collect();
        let data = Arc::new(Mutex::new(Data {
            repos,
            writes: vec![],
            funding: BTreeMap::new(),
            labels: BTreeMap::new(),
            resource_writes: vec![],
            fail: None,
        }));
        let state = Arc::clone(&data);
        let http = HttpServer::start(move |method, path, body| {
            state.lock().unwrap().request(method, path, body)
        });
        Self { http, data }
    }
    fn api(&self) -> Api {
        self.http.api()
    }

    fn command(
        &self,
        command: &str,
        file: &Path,
        args: &[&str],
        interactive: bool,
        ask: impl FnMut(&str) -> Result<bool>,
    ) -> Result<u8> {
        let cli = Cli::try_parse_from(
            ["ghsync", command, "--file", file.to_str().unwrap()]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        run(cli, || Ok(self.api()), interactive, ask)
    }
}

const POLICY: &str = "version: 1\ntargets: [acme/one, acme/two]\nstandard:\n  features: {issues: true, wiki: true}\n  merge: {rebase: false}\nexceptions:\n  acme/two:\n    reason: Maintainers use rebase and no wiki\n    set: {merge.rebase: true}\n    ignore: [features.wiki]\n";

// Keep one loopback fleet alive across the commands typed by VHS.
#[test]
#[ignore = "interactive recording; run ./generateDemo.sh"]
fn demo() -> Result<()> {
    let server = Server::start(&["acme/reference", "acme/api", "acme/sdk"]);
    let mut data = server.data.lock().unwrap();
    let reference = data.repos.get_mut("acme/reference").unwrap();
    reference["has_issues"] = json!(true);
    reference["delete_branch_on_merge"] = json!(true);
    data.repos.get_mut("acme/sdk").unwrap()["has_issues"] = json!(true);
    drop(data);

    print!("\x1b[2J\x1b[H");
    let mut line = String::new();
    loop {
        print!("\x1b[35m>\x1b[0m ");
        io::stdout().flush()?;
        line.clear();
        if io::stdin().read_line(&mut line)? == 0 {
            return Ok(());
        }
        let cli = Cli::try_parse_from(line.split_whitespace())?;
        assert_eq!(run(cli, || Ok(server.api()), true, confirm)?, 0);
    }
}

#[test]
fn two_repo_apply_preserves_unmanaged_and_second_apply_is_read_only() {
    let server = Server::start(&["acme/one", "acme/two"]);
    let api = server.api();
    let ts = Target::resolve(&Policy::parse(POLICY).unwrap(), &[]).unwrap();
    let mut fleet = Fleet::plan(&api, &ts);
    assert!(fleet.has(Status::Change));
    assert!(server.data.lock().unwrap().writes.is_empty());
    fleet.apply_direct(&api, &ts);
    assert!(fleet.reports().all(|r| r.execution == Some("verified")));
    assert_eq!(
        server.data.lock().unwrap().writes,
        vec![
            (
                "acme/one".into(),
                json!({"has_issues":true,"has_wiki":true,"allow_rebase_merge":false})
            ),
            ("acme/two".into(), json!({"has_issues":true}))
        ]
    );
    let mut again = Fleet::plan(&api, &ts);
    again.apply_direct(&api, &ts);
    assert!(!again.has(Status::Change));
    assert!(again.has(Status::Exempt));
    assert_eq!(server.data.lock().unwrap().writes.len(), 2);
}

#[test]
fn blockers_prevent_fleet_writes_and_failed_write_stops_later_targets() {
    let server = Server::start(&["acme/one", "acme/two"]);
    let api = server.api();
    let ts = Target::resolve(&Policy::parse(POLICY).unwrap(), &[]).unwrap();
    server
        .data
        .lock()
        .unwrap()
        .repos
        .get_mut("acme/two")
        .unwrap()["archived"] = json!(true);
    let mut fleet = Fleet::plan(&api, &ts);
    fleet.apply_direct(&api, &ts);
    assert!(fleet.has(Status::Blocked));
    assert!(server.data.lock().unwrap().writes.is_empty());
    {
        let mut d = server.data.lock().unwrap();
        d.repos.get_mut("acme/two").unwrap()["archived"] = json!(false);
        d.fail = Some("acme/one".into());
    }
    let mut fleet = Fleet::plan(&api, &ts);
    fleet.apply_direct(&api, &ts);
    assert!(fleet.has(Status::Blocked));
    assert_eq!(server.data.lock().unwrap().writes.len(), 1);
    assert_eq!(
        fleet
            .reports()
            .map(|r| r.execution.unwrap())
            .collect::<Vec<_>>(),
        ["failed", "unattempted"]
    );
}

#[test]
fn stale_preflight_and_unreadable_values_never_write() {
    let server = Server::start(&["acme/one"]);
    let api = server.api();
    let ts = Target::resolve(&Policy::parse(POLICY).unwrap(), &["acme/one".to_owned()]).unwrap();
    let mut fleet = Fleet::plan(&api, &ts);
    server
        .data
        .lock()
        .unwrap()
        .repos
        .get_mut("acme/one")
        .unwrap()["default_branch"] = json!("trunk");
    fleet.apply_direct(&api, &ts);
    assert!(fleet.has(Status::Blocked));
    server
        .data
        .lock()
        .unwrap()
        .repos
        .get_mut("acme/one")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("has_issues");
    let mut fleet = Fleet::plan(&api, &ts);
    fleet.apply_direct(&api, &ts);
    assert!(fleet.has(Status::Blocked));
    assert!(server.data.lock().unwrap().writes.is_empty());
}

#[test]
fn rejects_effective_disabled_merge_methods() {
    let (_, patch) = settings::plan(
        &json!({"allow_rebase_merge":true,"allow_merge_commit":false,"allow_squash_merge":false}),
        &json!({"merge":{"rebase":false}}),
    );
    assert_eq!(patch.len(), 1);
    let server = Server::start(&["acme/one"]);
    server
        .data
        .lock()
        .unwrap()
        .repos
        .get_mut("acme/one")
        .unwrap()["allow_squash_merge"] = json!(false);
    let ts = Target::resolve(&Policy::parse(POLICY).unwrap(), &["acme/one".into()]).unwrap();
    let api = server.api();
    let mut fleet = Fleet::plan(&api, &ts);
    fleet.apply_direct(&api, &ts);
    assert!(fleet.has(Status::Blocked));
    assert!(server.data.lock().unwrap().writes.is_empty());
}

#[test]
fn organization_project_restriction_blocks_earlier_targets() {
    let server = Server::start(&["acme/one", "acme/two"]);
    server
        .data
        .lock()
        .unwrap()
        .repos
        .get_mut("acme/two")
        .unwrap()["owner"] = json!({"type":"Organization"});
    let policy = Policy::parse(
        "version: 1\nstandard: {features: {projects: true}}\ntargets: [acme/one, acme/two]",
    )
    .unwrap();
    let targets = Target::resolve(&policy, &[]).unwrap();
    let api = server.api();
    let mut fleet = Fleet::plan(&api, &targets);
    fleet.apply_direct(&api, &targets);
    assert!(fleet.has(Status::Blocked));
    assert!(server.data.lock().unwrap().writes.is_empty());
}

#[test]
fn save_targets_requires_separate_consent_after_success() -> Result<()> {
    let server = Server::start(&["acme/new", "acme/other"]);
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("custom.yaml");
    let original = "version: 1\nstandard: {features: {issues: true}}\ntargets: [ACME/other]\n";
    fs::write(&file, original)?;
    let execute = |command: &str, args: &[&str], answers: &[bool]| -> Result<u8> {
        let mut answers = answers.iter();
        let result = server.command(command, &file, args, true, |message| {
            if message.starts_with("Add ") {
                assert!(message.contains("acme/new"));
                assert!(!message.contains("acme/other"));
                assert!(message.contains("custom.yaml"));
            }
            Ok(*answers.next().expect("unexpected prompt"))
        });
        assert!(answers.next().is_none(), "expected another prompt");
        result
    };
    assert_eq!(execute("plan", &["acme/new"], &[])?, 0);
    assert!(execute("apply", &["acme/new"], &[false]).is_err());
    assert_eq!(execute("apply", &["acme/missing"], &[])?, 1);
    assert_eq!(
        execute("apply", &["acme/new", "acme/other"], &[true, false])?,
        0
    );
    assert_eq!(execute("apply", &["acme/new", "--yes"], &[])?, 0);
    assert_eq!(fs::read_to_string(&file)?, original);
    // A clean apply can still add a new target. Keep the original spelling of saved names.
    assert_eq!(execute("apply", &["acme/new", "acme/other"], &[true])?, 0);
    assert_eq!(load(&file)?.1.select(&[])?, ["ACME/other", "acme/new"]);
    assert_eq!(execute("apply", &["acme/new"], &[])?, 0);
    Ok(())
}

fn funding_fleet() -> Result<(Server, tempfile::NamedTempFile)> {
    let file = tempfile::NamedTempFile::new()?;
    fs::write(
        file.path(),
        "\
version: 1
targets: [acme/one, acme/two]
standard:
  features: {issues: true}
  funding: {file: {github: sponsors}}
exceptions:
  acme/two:
    reason: Keep the existing sponsors
    ignore: [funding]
",
    )?;
    Ok((Server::start(&["acme/one", "acme/two"]), file))
}

fn unexpected_prompt(message: &str) -> Result<bool> {
    panic!("unexpected prompt: {message}")
}

#[test]
fn direct_fleet_finishes_before_funding_approval() -> Result<()> {
    let (server, file) = funding_fleet()?;
    let mut prompts = 0;
    let code = server.command("apply", file.path(), &[], true, |question| {
        let data = server.data.lock().unwrap();
        assert!(data.resource_writes.is_empty(), "PR write before approval");
        match prompts {
            0 => {
                assert!(question.contains("direct"));
                assert!(data.writes.is_empty(), "direct write before approval");
            }
            1 => {
                assert!(question.contains("pull request"));
                for repo in ["acme/one", "acme/two"] {
                    assert_eq!(data.repos[repo]["has_issues"], true, "{repo} not applied");
                }
            }
            _ => panic!("unexpected extra prompt: {question}"),
        }
        prompts += 1;
        Ok(true)
    })?;
    assert_eq!((code, prompts), (0, 2));

    let prior_writes = server.data.lock().unwrap().resource_writes.clone();
    assert_eq!(
        prior_writes
            .iter()
            .filter(|s| s.as_str() == "POST /repos/acme/one/pulls")
            .count(),
        1
    );
    // A second apply while the proposal is open must not offer it again or
    // rebuild its objects; a pending PR still counts as drift for plan --check.
    assert_eq!(
        server.command("apply", file.path(), &[], true, unexpected_prompt)?,
        0
    );
    assert_eq!(
        server.command("plan", file.path(), &["--check"], false, unexpected_prompt)?,
        2
    );
    assert_eq!(server.data.lock().unwrap().resource_writes, prior_writes);
    let targets = Target::resolve(&load(file.path())?.1, &[])?;
    let pending = Fleet::plan(&server.api(), &targets);
    let report = pending.reports().find(|r| r.repo == "acme/one").unwrap();
    assert!(report.has(Status::Pending));
    assert_eq!(
        report.pull_request.as_deref(),
        Some("https://github.com/acme/one/pull/17")
    );
    Ok(())
}

#[test]
fn skipping_funding_keeps_drift_without_any_pr_writes() -> Result<()> {
    // --yes skips only the direct prompt in a terminal. Outside a terminal it
    // never silently approves PRs and never tries to ask.
    for (interactive, yes) in [(true, false), (true, true), (false, true)] {
        let (server, file) = funding_fleet()?;
        let mut prompts = Vec::new();
        let code = server.command(
            "apply",
            file.path(),
            if yes { &["--yes"] } else { &[] },
            interactive,
            |question| {
                let direct = question.contains("direct");
                assert!(direct || question.contains("pull request"));
                prompts.push(if direct { "direct" } else { "PR" });
                Ok(direct)
            },
        )?;
        let expected: &[&str] = match (interactive, yes) {
            (true, false) => &["direct", "PR"],
            (true, true) => &["PR"],
            _ => &[],
        };
        assert_eq!(prompts, expected);
        assert_eq!(code, 0);
        {
            let data = server.data.lock().unwrap();
            assert!(data.resource_writes.is_empty());
            assert!(data.repos.values().all(|r| r["has_issues"] == true));
        }
        assert_eq!(
            server.command("plan", file.path(), &["--check"], false, unexpected_prompt)?,
            2
        );
    }
    Ok(())
}

#[test]
fn explicit_automation_approval_cannot_bypass_a_failed_direct_change() -> Result<()> {
    for fail_last in [false, true] {
        let (server, file) = funding_fleet()?;
        if fail_last {
            server.data.lock().unwrap().fail = Some("acme/two".into());
        }
        let code = server.command(
            "apply",
            file.path(),
            &["--yes", "--approve-prs"],
            false,
            unexpected_prompt,
        )?;
        let data = server.data.lock().unwrap();
        assert_eq!(data.repos["acme/one"]["has_issues"], true);
        if fail_last {
            assert_eq!(code, 1);
            assert_eq!(data.repos["acme/two"]["has_issues"], false);
            assert!(data.resource_writes.is_empty());
        } else {
            assert_eq!(code, 0);
            assert_eq!(data.repos["acme/two"]["has_issues"], true);
            assert_eq!(
                data.resource_writes
                    .iter()
                    .filter(|s| s.ends_with("/pulls"))
                    .count(),
                1
            );
        }
    }
    Ok(())
}

#[test]
fn labels_apply_requires_direct_approval_and_preserves_other_labels() -> Result<()> {
    let server = Server::start(&["acme/one", "acme/two"]);
    let local = json!({"id":1,"name":"local","color":"abcdef","description":"Maintainer-owned","archived_at":null});
    server
        .data
        .lock()
        .unwrap()
        .labels
        .insert("acme/one".into(), vec![local.clone()]);
    let policy = tempfile::NamedTempFile::new()?;
    fs::write(policy.path(), "version: 1\nstandard: {labels: {triage: {}}}\ntargets: [acme/one, acme/two]\nexceptions:\n  acme/two: {reason: Local workflow, ignore: [labels.triage]}\n")?;
    assert_eq!(
        server.command("plan", policy.path(), &["--check"], false, |_| panic!(
            "plan prompted"
        ))?,
        2
    );
    assert!(server
        .command("apply", policy.path(), &[], true, |_| Ok(false))
        .is_err());
    assert!(server.data.lock().unwrap().resource_writes.is_empty());
    let mut prompts = Vec::new();
    assert_eq!(
        server.command("apply", policy.path(), &[], true, |q| {
            prompts.push(q.to_owned());
            Ok(true)
        })?,
        0
    );
    assert_eq!(prompts, ["Apply these direct changes?"]);
    assert_eq!(
        server.command("plan", policy.path(), &["--check"], false, |_| panic!(
            "plan prompted"
        ))?,
        0
    );
    assert_eq!(
        server.command("apply", policy.path(), &[], true, |_| panic!(
            "converged apply prompted"
        ))?,
        0
    );
    let data = server.data.lock().unwrap();
    assert_eq!(data.resource_writes, ["POST /repos/acme/one/labels"]);
    assert_eq!(data.labels["acme/one"][0], local);
    assert_eq!(data.labels["acme/one"][1]["name"], "triage");
    Ok(())
}

#[test]
fn archived_label_on_last_target_blocks_all_direct_changes() -> Result<()> {
    let server = Server::start(&["acme/one", "acme/two"]);
    server.data.lock().unwrap().labels.insert(
        "acme/two".into(),
        vec![json!({"id":3,"name":"TriAge","archived_at":"2025-11-04T12:00:00Z"})],
    );
    let file = tempfile::NamedTempFile::new()?;
    fs::write(file.path(), "version: 1\nstandard: {features: {issues: true}, labels: {triage: {}}}\ntargets: [acme/one, acme/two]\n")?;
    for (cmd, flag) in [("plan", "--check"), ("apply", "--yes")] {
        assert_eq!(
            server.command(cmd, file.path(), &[flag], false, |_| panic!(
                "unexpected prompt"
            ))?,
            1
        );
    }
    let data = server.data.lock().unwrap();
    assert!(data.writes.is_empty());
    assert!(data.resource_writes.is_empty());
    Ok(())
}

#[test]
fn capture_is_portable_and_canary_converges() {
    let server = Server::start(&["acme/source", "acme/two"]);
    server.data.lock().unwrap().labels.insert(
        "acme/source".into(),
        vec![
            json!({"id":17,"name":"good first issue","color":"7057ff","description":null,"archived_at":null}),
            json!({"id":18,"name":"retired","color":"cccccc","description":null,"archived_at":"2025-11-04T12:00:00Z"}),
        ],
    );
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("captured.yaml");
    let path = output.to_str().unwrap();
    let invoke = |args: &[&str]| {
        run(
            Cli::try_parse_from(args).unwrap(),
            || Ok(server.api()),
            false,
            |_| panic!("unexpected prompt"),
        )
    };
    assert_eq!(
        invoke(&["ghsync", "capture", "acme/source", "--out", path]).unwrap(),
        0
    );
    let before = fs::read(&output).unwrap();
    assert!(before.starts_with(b"version: 1\n"));
    let captured: Value = serde_yaml::from_slice(&before).unwrap();
    assert!(captured.get("source").is_none());
    assert_eq!(
        captured["standard"]["labels"],
        json!({"good first issue":{"color":"7057ff","description":""}})
    );
    assert!(Cli::try_parse_from(["ghsync", "capture", "--out", path]).is_err());
    assert!(invoke(&["ghsync", "capture", "acme/source", "--out", path]).is_err());
    assert_eq!(fs::read(&output).unwrap(), before);
    let (_, p) = load(&output).unwrap();
    assert!(Target::resolve(&p, &[]).is_err());
    assert_eq!(
        invoke(&[
            "ghsync",
            "plan",
            "--file",
            path,
            "acme/source",
            "--check",
            "--format",
            "json"
        ])
        .unwrap(),
        0
    );
    fs::write(&output, POLICY).unwrap();
    let args = ["ghsync", "plan", "--check", "--file", path, "acme/two"];
    assert_eq!(invoke(&args).unwrap(), 2);
    assert_eq!(
        invoke(&["ghsync", "apply", "--yes", "--file", path, "acme/two"]).unwrap(),
        0
    );
    assert_eq!(invoke(&args).unwrap(), 0);
    assert_eq!(
        server.data.lock().unwrap().writes,
        [("acme/two".to_string(), json!({"has_issues":true}))]
    );
    // The file includes an unavailable target. Both commands must use only
    // the supplied repositories when present, and the file's list otherwise.
    let selected = ["acme/source", "acme/two"];
    for (cmd, flag, drift_code) in [("plan", "--check", 2), ("apply", "--yes", 0)] {
        let base = ["ghsync", cmd, flag, "--file", path];
        assert_eq!(invoke(&base).unwrap(), 1);
        assert_eq!(
            invoke(&[&base[..], &selected].concat()).unwrap(),
            drift_code
        );
    }
    assert_eq!(
        invoke(&[
            "ghsync",
            "plan",
            "acme/source",
            "acme/two",
            "--file",
            path,
            "--check"
        ])
        .unwrap(),
        0
    );
}
