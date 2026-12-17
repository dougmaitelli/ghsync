use super::file::{parse_file, File};
use super::observe::{open_pr, owned_parent};
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::sync::atomic::{AtomicBool, Ordering};

fn fixture<T>(
    mut serve: impl FnMut(&str, &str, Value) -> Option<Value> + Send,
    run: impl FnOnce(&Api) -> T,
) -> T {
    crate::test_support::with_server(
        |method, path, body| match serve(method, path, body) {
            Some(value) => (200, value),
            None => (404, json!({"message":"Not Found"})),
        },
        run,
    )
}

const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BLOB: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const ROOT: &str = "cccccccccccccccccccccccccccccccccccccccc";
const DIR: &str = "dddddddddddddddddddddddddddddddddddddddd";
const FIRST: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const SECOND: &str = "ffffffffffffffffffffffffffffffffffffffff";

fn branch(name: &str, sha: &str) -> Value {
    json!({"ref":format!("refs/heads/{name}"), "object":{"type":"commit","sha":sha}})
}

fn content(yaml: &str) -> Value {
    json!({"type":"file","sha":BLOB,"encoding":"base64","content":STANDARD.encode(yaml)})
}

fn commit() -> Value {
    json!({"commit":{"message":message(DIR),"tree":{"sha":DIR}},"files":[{"filename":FILE,"status":"modified"}],"parents":[{"sha":BASE}]})
}

fn pr(head: &str) -> Value {
    json!({"number":7,"body":MARKER,"head":{"ref":BRANCH,"sha":head,"repo":{"full_name":"org/x"}},"base":{"ref":"main","repo":{"full_name":"org/x"}}})
}

#[test]
fn publishes_once_revises_same_pr_then_converges_after_merge() {
    let merged = AtomicBool::new(false);
    let mut head: Option<&str> = None;
    let mut proposed = String::new();
    let mut open = false;
    let base_yaml =
        "# Instructions for maintainers\ngithub: old # managed account\ncustom: 'https://keep.example/' # leave alone\npatreon:\nfuture_platform: preserve-me\n";
    let meta = json!({"default_branch":"main","has_pull_requests":true});
    fixture(
        |method, path, body| {
            let path = path.strip_prefix("/repos/org/x").unwrap();
            let merged = merged.load(Ordering::SeqCst);
            match (method, path.split('?').next().unwrap()) {
                ("GET", "") => Some(meta.clone()),
                ("GET", "/git/ref/heads/main") => {
                    Some(branch("main", if merged { SECOND } else { BASE }))
                }
                ("GET", "/git/ref/heads/ghsync-funding") => head.map(|s| branch(BRANCH, s)),
                ("GET", "/contents/.github/FUNDING.yml") => {
                    Some(content(if path.ends_with(BASE) {
                        base_yaml
                    } else {
                        &proposed
                    }))
                }
                ("GET", "/pulls") => Some(if open && !merged {
                    json!([pr(head.unwrap())])
                } else {
                    json!([])
                }),
                ("GET", p) if head.is_some_and(|h| p.strip_prefix("/commits/") == Some(h)) => {
                    Some(commit())
                }
                ("GET", p) if p == format!("/git/commits/{BASE}") => {
                    Some(json!({"tree":{"sha":ROOT}}))
                }
                ("GET", p) if p == format!("/git/trees/{ROOT}") => Some(
                    json!({"truncated":false,"tree":[{"path":".github","type":"tree","mode":"040000","sha":DIR}]}),
                ),
                ("GET", p) if p == format!("/git/trees/{DIR}") => Some(
                    json!({"truncated":false,"tree":[{"path":"FUNDING.yml","type":"blob","mode":"100644","sha":BLOB}]}),
                ),
                ("POST", "/git/trees") => {
                    assert_eq!(body["base_tree"], ROOT);
                    let entries = body["tree"].as_array().unwrap();
                    assert_eq!(entries.len(), 1);
                    assert_eq!(entries[0]["path"], FILE);
                    proposed = entries[0]["content"].as_str().unwrap().to_owned();
                    let file = parse_file(proposed.as_bytes()).unwrap();
                    assert_eq!(file["custom"], "https://keep.example/");
                    assert_eq!(file.get("patreon"), Some(&serde_yaml::Value::Null));
                    assert!(proposed.contains("# Instructions for maintainers"));
                    assert!(proposed.contains("# managed account"));
                    assert!(proposed.contains("custom: 'https://keep.example/' # leave alone"));
                    assert_eq!(file["future_platform"], "preserve-me");
                    Some(json!({"sha":DIR}))
                }
                ("POST", "/git/commits") => {
                    assert_eq!(body["message"], message(DIR));
                    assert_eq!(
                        body["parents"],
                        if open {
                            json!([BASE, FIRST])
                        } else {
                            json!([BASE])
                        }
                    );
                    Some(json!({"sha":if open {SECOND} else {FIRST}}))
                }
                ("POST", "/git/refs") => {
                    assert_eq!(body, json!({"ref":"refs/heads/ghsync-funding","sha":FIRST}));
                    assert!(head.replace(FIRST).is_none());
                    Some(json!({}))
                }
                ("PATCH", "/git/refs/heads/ghsync-funding") => {
                    assert_eq!(body, json!({"sha":SECOND,"force":false}));
                    assert_eq!(head.replace(SECOND), Some(FIRST));
                    Some(json!({}))
                }
                ("POST", "/pulls") => {
                    assert!(!open, "duplicate pull request");
                    assert_eq!(body["base"], "main");
                    assert_eq!(body["head"], BRANCH);
                    assert_eq!(body["title"], "chore: reconcile repository funding");
                    open = true;
                    Some(pr(head.unwrap()))
                }
                _ => panic!("unexpected {method} {path}"),
            }
        },
        |api| {
            let first = json!({"file":{"github":"first"}});
            let second = json!({"file":{"github":"second"}});
            let planned = |d| plan(api, "org/x", &meta, d).unwrap();
            let (create, rows) = planned(&first);
            assert_eq!(rows[0].status, Status::Change);
            assert_eq!(create.pr_url("org/x"), None);
            let link = Some("https://github.com/org/x/pull/7".to_owned());
            assert_eq!(apply(api, "org/x", &meta, &first, &create).unwrap(), link);
            let (pending, rows) = planned(&first);
            assert_eq!(rows[0].status, Status::Pending);
            assert_eq!(pending.pr_url("org/x"), link);
            assert_eq!(apply(api, "org/x", &meta, &first, &pending).unwrap(), None);
            let (update, rows) = planned(&second);
            assert_eq!(rows[0].status, Status::Change);
            assert_eq!(update.pr_url("org/x"), link);
            assert!(apply(api, "org/x", &meta, &second, &pending).is_err());
            assert_eq!(apply(api, "org/x", &meta, &second, &update).unwrap(), link);
            assert_eq!(planned(&second).1[0].status, Status::Pending);
            merged.store(true, Ordering::SeqCst);
            let (clean, rows) = planned(&second);
            assert_eq!(rows[0].status, Status::Compliant);
            assert_eq!(clean.pr_url("org/x"), None);
        },
    );
}

#[test]
fn existing_generated_branch_is_not_a_pr_until_github_returns_its_number() {
    let meta = json!({"default_branch":"main","has_pull_requests":true});
    let desired = json!({"file":{"github":"new"}});
    let reply = AtomicBool::new(false);
    fixture(
        |method, path, _| match (method, path.split('?').next().unwrap()) {
            ("GET", "/repos/org/x") => Some(meta.clone()),
            ("GET", "/repos/org/x/git/ref/heads/main") => Some(branch("main", BASE)),
            ("GET", "/repos/org/x/git/ref/heads/ghsync-funding") => Some(branch(BRANCH, FIRST)),
            ("GET", "/repos/org/x/contents/.github/FUNDING.yml") => {
                Some(content(if path.ends_with(FIRST) {
                    "github: new\n"
                } else {
                    "github: old\n"
                }))
            }
            ("GET", "/repos/org/x/pulls") => Some(json!([])),
            ("GET", p) if p == format!("/repos/org/x/commits/{FIRST}") => Some(commit()),
            ("POST", "/repos/org/x/pulls") => Some(if reply.load(Ordering::SeqCst) {
                json!({"number":92})
            } else {
                json!({})
            }),
            _ => panic!("unexpected {method} {path}"),
        },
        |api| {
            let (approved, _) = plan(api, "org/x", &meta, &desired).unwrap();
            assert_eq!(approved.pr_url("org/x"), None);
            assert!(apply(api, "org/x", &meta, &desired, &approved)
                .unwrap_err()
                .to_string()
                .contains("number"));
            reply.store(true, Ordering::SeqCst);
            assert_eq!(
                apply(api, "org/x", &meta, &desired, &approved)
                    .unwrap()
                    .as_deref(),
                Some("https://github.com/org/x/pull/92")
            );
        },
    );
}

#[test]
fn inherited_equivalence_and_disabled_pr_drift() {
    let meta = json!({"default_branch":"main","has_pull_requests":false});
    fixture(
        |method, path, _| {
            assert_eq!(method, "GET");
            match path.split('?').next().unwrap() {
                "/repos/org/x/git/ref/heads/main" => Some(branch("main", BASE)),
                "/repos/org/x/contents/.github/FUNDING.yml" => None,
                "/repos/org/.github" => Some(json!({"visibility":"public"})),
                "/repos/org/.github/contents/.github/FUNDING.yml" => Some(content(
                    "# account defaults\ngithub: alice\ncustom: 'https://keep.example/'\n",
                )),
                _ => panic!("unexpected {path}"),
            }
        },
        |api| {
            let mut warnings = Vec::new();
            assert!(capture(api, "org/x", &meta, &mut warnings)
                .unwrap()
                .is_none());
            assert!(warnings.iter().any(|w| w.contains("inherited")));
            let equivalent = json!({"file":{"github":["alice"]}});
            let row = plan(api, "org/x", &meta, &equivalent).unwrap().1.remove(0);
            assert_eq!(row.status, Status::Compliant);
            assert!(row.note.unwrap().contains("inherited"));
            let drift = json!({"file":{"github":"bob"}});
            let (blocked, rows) = plan(api, "org/x", &meta, &drift).unwrap();
            assert_eq!(rows[0].status, Status::Blocked);
            assert!(apply(api, "org/x", &meta, &drift, &blocked).is_err());
        },
    );
}

#[test]
fn refuses_colliding_branches_and_unmarked_prs() {
    let mut tampered = commit();
    tampered["files"]
        .as_array_mut()
        .unwrap()
        .push(json!({"filename":"other.rs","status":"added"}));
    assert!(owned_parent(&tampered).is_err());
    let mut manual = commit();
    manual["commit"]["message"] = json!("personal change");
    assert!(owned_parent(&manual).is_err());
    let mut legacy = commit();
    legacy["commit"]["message"] =
        json!("Reconcile .github/FUNDING.yml\n\nManaged-by: ghsync/funding/v1");
    assert!(owned_parent(&legacy).is_err());
    fixture(
        |method, path, _| {
            assert_eq!(method, "GET");
            assert!(path.starts_with("/repos/org/x/pulls?"));
            let mut human = pr(FIRST);
            human["body"] = json!("Not managed by ghsync");
            Some(json!([human]))
        },
        |api| assert!(open_pr(api, "org/x", "main").is_err()),
    );
}

#[test]
fn closes_only_the_obsolete_owned_proposal_when_policy_returns_to_base() {
    let meta = json!({"default_branch":"main","has_pull_requests":true});
    let desired = json!({"file":{"github":"old"}});
    let closed = AtomicBool::new(false);
    fixture(
        |method, path, body| match (method, path.split('?').next().unwrap()) {
            ("GET", "/repos/org/x") => Some(meta.clone()),
            ("GET", "/repos/org/x/git/ref/heads/main") => Some(branch("main", BASE)),
            ("GET", "/repos/org/x/git/ref/heads/ghsync-funding") => Some(branch(BRANCH, FIRST)),
            ("GET", "/repos/org/x/contents/.github/FUNDING.yml") => Some(content("github: old\n")),
            ("GET", "/repos/org/x/pulls") => Some(if closed.load(Ordering::SeqCst) {
                json!([])
            } else {
                json!([pr(FIRST)])
            }),
            ("GET", p) if p == format!("/repos/org/x/commits/{FIRST}") => Some(commit()),
            ("PATCH", "/repos/org/x/pulls/7") => {
                assert_eq!(body, json!({"state":"closed"}));
                closed.store(true, Ordering::SeqCst);
                Some(json!({"number":7,"state":"closed"}))
            }
            _ => panic!("unexpected {method} {path}"),
        },
        |api| {
            let (close, rows) = plan(api, "org/x", &meta, &desired).unwrap();
            assert!(rows.iter().any(|r| r.status == Status::Change));
            assert_eq!(
                apply(api, "org/x", &meta, &desired, &close)
                    .unwrap()
                    .as_deref(),
                Some("https://github.com/org/x/pull/7")
            );
            assert!(closed.load(Ordering::SeqCst));
            assert!(plan(api, "org/x", &meta, &desired)
                .unwrap()
                .1
                .iter()
                .all(|r| r.status == Status::Compliant));
        },
    );
}

#[test]
fn capture_omits_blank_template_and_unsupported_providers() {
    let file = File::new(
        BLOB.to_owned(),
        b"ko_fi:\ngithub: alice\nfuture: keep\npatreon: [one, two]\ncustom: {invalid: shape}\n"
            .to_vec(),
    )
    .unwrap();
    let mut warnings = Vec::new();
    assert_eq!(
        file.capture(&mut warnings),
        Some(json!({"file":{"github":"alice"}}))
    );
    assert!(warnings.iter().any(|w| w.contains("future")));
    assert!(warnings.iter().any(|w| w.contains("patreon")));
    assert!(warnings.iter().any(|w| w.contains("custom")));
}

#[test]
fn duplicate_provider_keys_are_not_silently_overwritten() {
    assert!(parse_file(b"github: alice\ngithub: bob").is_err());
}

#[test]
fn replacing_a_commented_sequence_preserves_displaced_notes_and_unmanaged_data() {
    let file = File::new(
        BLOB.to_owned(),
        b"github:\n  - alice # primary\n  - bob # backup\nfuture: {complex: ['preserve me', 1]}\n"
            .to_vec(),
    )
    .unwrap();
    let desired = json!({"github":["true","123"]});
    let written = render(Some(&file), desired.as_object().unwrap()).unwrap();
    assert!(written.contains("# primary"));
    assert!(written.contains("# backup"));
    assert!(written.contains("future: {complex: ['preserve me', 1]}"));
    assert_eq!(
        parse_file(written.as_bytes()).unwrap()["github"],
        serde_yaml::to_value(&desired["github"]).unwrap()
    );
}

#[test]
fn refuses_amended_proposals_even_with_the_original_message_and_filename() {
    let meta = json!({"default_branch":"main","has_pull_requests":true});
    fixture(
        |method, path, _| {
            assert_eq!(method, "GET");
            match path.split('?').next().unwrap() {
                "/repos/org/x/git/ref/heads/main" => Some(branch("main", BASE)),
                "/repos/org/x/git/ref/heads/ghsync-funding" => Some(branch(BRANCH, SECOND)),
                "/repos/org/x/contents/.github/FUNDING.yml" => Some(content("github: old\n")),
                "/repos/org/x/pulls" => Some(json!([pr(SECOND)])),
                p if p == format!("/repos/org/x/commits/{SECOND}") => {
                    let mut amended = commit();
                    amended["commit"]["tree"]["sha"] = json!(ROOT);
                    Some(amended)
                }
                _ => panic!("unexpected {path}"),
            }
        },
        |api| {
            for account in ["new", "old"] {
                // neither replace nor close it
                let error =
                    plan(api, "org/x", &meta, &json!({"file":{"github":account}})).unwrap_err();
                assert!(error.to_string().contains("amended"));
            }
        },
    );
}

#[test]
fn does_not_close_a_pr_whose_head_changed_after_final_inspection() {
    let meta = json!({"default_branch":"main","has_pull_requests":true});
    let applying = AtomicBool::new(false);
    let mut head = FIRST;
    fixture(
        |method, path, _| {
            assert_eq!(method, "GET", "must not close changed proposal");
            match path.split('?').next().unwrap() {
                "/repos/org/x" => Some(meta.clone()),
                "/repos/org/x/git/ref/heads/main" => Some(branch("main", BASE)),
                "/repos/org/x/git/ref/heads/ghsync-funding" => Some(branch(BRANCH, head)),
                "/repos/org/x/contents/.github/FUNDING.yml" => Some(content("github: old\n")),
                "/repos/org/x/pulls" => Some(json!([pr(head)])),
                p if p == format!("/repos/org/x/commits/{FIRST}") => {
                    if applying.load(Ordering::SeqCst) {
                        head = SECOND
                    }
                    Some(commit())
                }
                _ => panic!("unexpected {path}"),
            }
        },
        |api| {
            let desired = json!({"file":{"github":"old"}});
            let approved = plan(api, "org/x", &meta, &desired).unwrap().0;
            applying.store(true, Ordering::SeqCst);
            assert!(apply(api, "org/x", &meta, &desired, &approved)
                .unwrap_err()
                .to_string()
                .contains("changed"));
        },
    );
}
