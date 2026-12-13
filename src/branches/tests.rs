use super::*;
use crate::{report::Status, test_support::with_server};
use serde_json::json;
fn classic() -> Branch {
    Branch {
        repo_id: "R".into(),
        ref_id: "ref-id".into(),
        rulesets: BTreeMap::new(),
        rule: json!({
            "id":"rule-id","pattern":"main","requiresApprovingReviews":true,"requiredApprovingReviewCount":2,"dismissesStaleReviews":true,
            "requiresStatusChecks":true,"requiresStrictStatusChecks":true,"requiredStatusCheckContexts":["test","lint"],
            "requiredStatusChecks":[{"context":"test","app":{"id":"app-id"}},{"context":"lint","app":null}],
            "allowsForcePushes":false,"allowsDeletions":false,"bypassForcePushAllowances":{"totalCount":0},
            "isAdminEnforced":true,"restrictsPushes":true,"restrictsReviewDismissals":true,"requiresCodeOwnerReviews":true,"requireLastPushApproval":true,
            "requiresCommitSignatures":true,"requiresConversationResolution":false,"requiresDeployments":false,"requiresLinearHistory":true,
            "lockBranch":false,"blocksCreations":false,"bypassPullRequestAllowances":{"totalCount":1}
        }),
    }
}
#[test]
fn patch_preserves_bindings_and_omits_unmanaged_restrictions() -> Result<()> {
    let edit = reconcile(
        &classic(),
        "@default",
        "main",
        &json!({"requiredStatusChecks":{"contexts":["lint","new","test"]},"reviews":{"requiredApprovals":1}}),
    )?;
    assert_eq!(
        json!(edit.change.unwrap().input),
        json!({"branchProtectionRuleId":"rule-id","requiredStatusChecks":[{"context":"lint","appId":"any"},{"context":"new","appId":"any"},{"context":"test","appId":"app-id"}],"requiredApprovingReviewCount":1})
    );
    assert!(edit
        .rows
        .iter()
        .any(|r| r.field.ends_with("requiredApprovals")
            && r.note.as_deref() == Some("protection reduction")));
    Ok(())
}
#[test]
fn unordered_contexts_are_compliant_even_with_app_bindings() -> Result<()> {
    let edit = reconcile(
        &classic(),
        "main",
        "main",
        &json!({"requiredStatusChecks":{"contexts":["test","lint"]}}),
    )?;
    assert_eq!(edit.rows[0].status, Status::Compliant);
    Ok(())
}
#[test]
fn cannot_drop_bound_check_or_replace_force_push_actors() -> Result<()> {
    let mut branch = classic();
    branch.rule["bypassForcePushAllowances"]["totalCount"] = json!(3);
    let edit = reconcile(
        &branch,
        "main",
        "main",
        &json!({"requiredStatusChecks":{"contexts":["lint"]},"allowForcePushes":true}),
    )?;
    assert_eq!(
        edit.rows.iter().map(|r| r.status).collect::<Vec<_>>(),
        vec![Status::Blocked, Status::Blocked]
    );
    assert!(edit.blocked && edit.change.is_none());
    Ok(())
}
#[test]
fn ambiguous_and_incomplete_check_reads_fail_closed() {
    for checks in [
        json!([{"context":"test","app":null},{"context":"test","app":{"id":"A"}}]),
        json!([{"context":"test","app":null}]),
        json!([{"context":"test"},{"context":"lint","app":null}]),
    ] {
        let mut branch = classic();
        branch.rule["requiredStatusChecks"] = checks;
        assert!(reconcile(
            &branch,
            "main",
            "main",
            &json!({"requiredStatusChecks":{"contexts":[]}})
        )
        .is_err());
    }
}
#[test]
fn capture_omits_nonportable_fields_not_independent_settings() -> Result<()> {
    let mut branch = classic();
    branch.rule["bypassForcePushAllowances"]["totalCount"] = json!(2);
    let mut warnings = Vec::new();
    let captured = capture_rule(&branch, "main", &mut warnings)?;
    assert_eq!(
        captured,
        json!({"requiredStatusChecks":{"strict":true},"reviews":{"requiredApprovals":2,"dismissStale":true},"allowDeletions":false})
    );
    assert!(warnings.iter().any(|w| w.contains("app-bound")));
    Ok(())
}
#[test]
fn wildcard_and_ruleset_only_protection_never_become_local_rules() -> Result<()> {
    let mut branch = classic();
    branch.rule["pattern"] = json!("release/*");
    let desired = json!({"allowForcePushes":false});
    assert_eq!(
        reconcile(&branch, "release/a", "release/a", &desired)?.rows[0].status,
        Status::Blocked
    );
    assert_eq!(capture_rule(&branch, "release/a", &mut vec![])?, json!({}));
    branch.rule = Value::Null;
    branch
        .rulesets
        .insert("pull_request".into(), BTreeSet::from(["org #7".into()]));
    assert_eq!(
        reconcile(&branch, "release/a", "release/a", &desired)?.rows[0].status,
        Status::Blocked
    );
    Ok(())
}
#[test]
fn separate_review_ruleset_blocks_reviews_but_not_exact_deletion_change() -> Result<()> {
    let mut branch = classic();
    branch
        .rulesets
        .insert("pull_request".into(), BTreeSet::from(["org #7".into()]));
    let edit = reconcile(
        &branch,
        "main",
        "main",
        &json!({"reviews":{"requiredApprovals":1},"allowDeletions":true}),
    )?;
    assert_eq!(edit.rows[0].status, Status::Blocked);
    assert_eq!(edit.rows[1].status, Status::Change);
    assert!(edit.rows[1]
        .note
        .as_deref()
        .unwrap()
        .contains("protection reduction"));
    Ok(())
}
#[test]
fn new_rule_keeps_unmanaged_push_and_delete_permissions() -> Result<()> {
    let branch = Branch {
        repo_id: "R".into(),
        ref_id: "ref-id".into(),
        rule: Value::Null,
        rulesets: BTreeMap::new(),
    };
    let edit = reconcile(
        &branch,
        "@default",
        "trunk",
        &json!({"reviews":{"requiredApprovals":0}}),
    )?;
    assert_eq!(
        json!(edit.change.unwrap().input),
        json!({"repositoryId":"R","pattern":"trunk","requiresApprovingReviews":true,"requiredApprovingReviewCount":0,"allowsForcePushes":true,"allowsDeletions":true})
    );
    assert!(selectors(
        &json!({"default_branch":"trunk"}),
        &json!({"@default":{},"trunk":{}})
    )
    .is_err());
    Ok(())
}

fn ref_data(name: &str, rule: Value) -> Value {
    json!({"data":{"repository":{"id":"R","defaultBranchRef":{"name":name},"ref":{"id":format!("ref-{name}"), "branchProtectionRule":rule}}}})
}

fn updated(id: &str) -> Value {
    json!({"data":{"updateBranchProtectionRule":{"branchProtectionRule":{"id":id}}}})
}

#[test]
fn capture_source_default_and_update_different_target_default_over_http() -> Result<()> {
    let mut writes = Vec::new();
    let mut archive_page_read = false;
    with_server(
        |method, path, body| {
            let data = match (method, path) {
                ("POST", "/graphql")
                    if body["query"].as_str().unwrap().contains("ClassicPatterns") =>
                {
                    if body["variables"]["after"].is_null() {
                        archive_page_read = true;
                        json!({"data":{"repository":{"branchProtectionRules":{"nodes":[{"pattern":"archive/*"}],"pageInfo":{"hasNextPage":true,"endCursor":"p1"}}}}})
                    } else {
                        assert_eq!(body["variables"]["after"], "p1");
                        json!({"data":{"repository":{"branchProtectionRules":{"nodes":[{"pattern":"main"}],"pageInfo":{"hasNextPage":false}}}}})
                    }
                }
                ("GET", "/repos/o/source/branches?protected=true&per_page=100") => {
                    json!([{"name":"main","protected":true}])
                }
                ("GET", "/repos/o/target/branches/release%2Fv1") => {
                    json!({"name":"release/v1","protected":true})
                }
                (
                    "GET",
                    "/repos/o/source/rules/branches/main?per_page=100"
                    | "/repos/o/target/rules/branches/release%2Fv1?per_page=100",
                ) => json!([]),
                ("POST", "/graphql") if body["query"].as_str().unwrap().contains("ClassicRef") => {
                    let mut rule = classic().rule;
                    match body["variables"]["ref"].as_str().unwrap() {
                        "refs/heads/main" => ref_data("main", rule),
                        "refs/heads/release/v1" => {
                            rule["pattern"] = json!("release/v1");
                            rule["requiredApprovingReviewCount"] = json!(4);
                            ref_data("release/v1", rule)
                        }
                        name => panic!("unexpected ref {name}"),
                    }
                }
                ("POST", "/graphql")
                    if body["query"]
                        .as_str()
                        .unwrap()
                        .contains("mutation UpdateClassic") =>
                {
                    writes.push(body["variables"]["input"].clone());
                    updated("rule-id")
                }
                _ => panic!("unexpected {method} {path}"),
            };
            (200, data)
        },
        |api| {
            let captured = capture(
                api,
                "o/source",
                &json!({"default_branch":"main"}),
                &mut vec![],
            )?
            .context("expected classic default")?;
            let meta = json!({"default_branch":"release/v1"});
            let (approved, _) = plan(api, "o/target", &meta, &captured)?;
            apply(api, "o/target", &meta, &captured, &approved)
        },
    )?;
    assert!(archive_page_read);
    assert_eq!(
        writes,
        [json!({"branchProtectionRuleId":"rule-id","requiredApprovingReviewCount":2})]
    );
    Ok(())
}

#[test]
fn partial_graphql_ref_cannot_turn_into_create() -> Result<()> {
    let mut first = true;
    with_server(
        |method, path, body| {
            let data = match (method, path) {
                ("GET", "/repos/o/r/branches/main") => json!({"name":"main","protected":false}),
                ("POST", "/graphql") if body["query"].as_str().unwrap().contains("ClassicRef") => {
                    if std::mem::take(&mut first) {
                        ref_data("main", Value::Null)
                    } else {
                        json!({"data":{"repository":{"id":"R","ref":{"id":"ref-main","branchProtectionRule":null}}},"errors":[{"message":"access denied"}]})
                    }
                }
                ("GET", "/repos/o/r/rules/branches/main?per_page=100") => json!([]),
                _ => panic!("unexpected {method} {path}: {body}"),
            };
            (200, data)
        },
        |api| {
            let meta = json!({});
            let desired = json!({"main":{"allowForcePushes":false}});
            let (approved, _) = plan(api, "o/r", &meta, &desired)?;
            let err = apply(api, "o/r", &meta, &desired, &approved).unwrap_err();
            assert!(format!("{err:#}").contains("access denied"));
            Ok(())
        },
    )
}

#[test]
fn activating_disabled_groups_is_previewed_and_written_explicitly() -> Result<()> {
    let mut rule = classic().rule;
    rule["requiresApprovingReviews"] = json!(false);
    rule["requiresStatusChecks"] = json!(false);
    let mut writes = Vec::new();
    with_server(
        |method, path, body| {
            let data = match (method, path) {
                ("GET", "/repos/o/r/branches/main") => json!({"name":"main","protected":true}),
                ("GET", "/repos/o/r/rules/branches/main?per_page=100") => json!([]),
                ("POST", "/graphql") if body["query"].as_str().unwrap().contains("ClassicRef") => {
                    ref_data("main", rule.clone())
                }
                ("POST", "/graphql")
                    if body["query"]
                        .as_str()
                        .unwrap()
                        .contains("mutation UpdateClassic") =>
                {
                    writes.push(body["variables"]["input"].clone());
                    updated("rule-id")
                }
                _ => panic!("unexpected {method} {path}"),
            };
            (200, data)
        },
        |api| {
            let desired = json!({"main":{"reviews":{"dismissStale":false},"requiredStatusChecks":{"strict":false}}});
            let meta = json!({});
            let (approved, rows) = plan(api, "o/r", &meta, &desired)?;
            for section in ["reviews", "requiredStatusChecks"] {
                let field = format!("branches.main.{section}.enabled");
                let activation = rows
                    .iter()
                    .find(|r| r.field == field)
                    .expect("missing parent activation");
                assert_eq!(
                    (activation.status, &activation.current, &activation.desired),
                    (Status::Change, &json!(false), &json!(true))
                );
            }
            apply(api, "o/r", &meta, &desired, &approved)
        },
    )?;
    assert_eq!(
        writes,
        [
            json!({"branchProtectionRuleId":"rule-id","requiresApprovingReviews":true,"dismissesStaleReviews":false,"requiresStatusChecks":true,"requiresStrictStatusChecks":false})
        ]
    );
    Ok(())
}

#[test]
fn unprotected_permissions_do_not_require_a_classic_rule() -> Result<()> {
    let branch = Branch {
        rule: Value::Null,
        ..classic()
    };
    for desired in [
        json!({"allowDeletions":true}),
        json!({"allowForcePushes":true}),
        json!({"allowForcePushes":true,"allowDeletions":true}),
    ] {
        let edit = reconcile(&branch, "topic", "topic", &desired)?;
        assert!(edit.change.is_none());
        assert!(edit
            .rows
            .iter()
            .all(|row| row.status == Status::Compliant && row.current == true));
    }
    Ok(())
}

#[test]
fn a_write_on_one_branch_never_authorizes_drift_on_another_branch() -> Result<()> {
    // Once a is written, b changes to five approvals. If b was compliant, it
    // isn't a write target at all. If it was approved for a reduction, the wire
    // input is unchanged, but that larger reduction was never approved.
    for old_b in [2, 3] {
        let mut writes = Vec::new();
        with_server(
            |method, path, body| {
                let query = body["query"].as_str().unwrap_or("");
                let data = match (method, path) {
                    ("GET", path) if path.starts_with("/repos/o/r/branches/") => {
                        json!({"name":path.rsplit('/').next().unwrap(), "protected":true})
                    }
                    ("GET", path) if path.starts_with("/repos/o/r/rules/branches/") => json!([]),
                    ("POST", "/graphql") if query.contains("ClassicRef") => {
                        let name = body["variables"]["ref"]
                            .as_str()
                            .unwrap()
                            .strip_prefix("refs/heads/")
                            .unwrap();
                        let mut rule = classic().rule;
                        rule["id"] = json!(format!("rule-{name}"));
                        rule["pattern"] = json!(name);
                        rule["requiredApprovingReviewCount"] = json!(match name {
                            "a" => 3,
                            "b" if writes.is_empty() => old_b,
                            "b" => 5,
                            _ => panic!("unexpected ref {name}"),
                        });
                        ref_data(name, rule)
                    }
                    ("POST", "/graphql") if query.contains("mutation UpdateClassic") => {
                        let input = &body["variables"]["input"];
                        writes.push(input.clone());
                        updated(input["branchProtectionRuleId"].as_str().unwrap())
                    }
                    _ => panic!("unexpected {method} {path}"),
                };
                (200, data)
            },
            |api| -> Result<()> {
                let meta = json!({});
                let desired = json!({"a":{"reviews":{"requiredApprovals":2}}, "b":{"reviews":{"requiredApprovals":2}}});
                let (approved, _) = plan(api, "o/r", &meta, &desired)?;
                let (preflight, _) = plan(api, "o/r", &meta, &desired)?;
                assert_eq!(preflight, approved);
                let result = apply(api, "o/r", &meta, &desired, &approved);
                if old_b == 2 {
                    result?;
                } else {
                    assert!(result
                        .unwrap_err()
                        .to_string()
                        .contains("changed since approval"));
                }
                Ok(())
            },
        )?;
        assert_eq!(
            writes,
            [json!({"branchProtectionRuleId":"rule-a","requiredApprovingReviewCount":2})]
        );
    }
    Ok(())
}
