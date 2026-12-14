use super::*;
use crate::test_support::with_server;
use serde_json::json;

const LIST: &str = "/repos/x/y/labels?per_page=100";
const LABELS: &str = "/repos/x/y/labels";

#[test]
fn capture_excludes_target_identity_and_normalizes_empty_descriptions() {
    with_server(
        |method, path, _| {
            assert_eq!((method, path), ("GET", LIST));
            (
                200,
                json!([
                    {"id":7,"name":"Büg!","color":"AABbCC","description":null,"default":true,"archived_at":null},
                    {"name":"former","archived_at":"2024-03-01T12:00:00Z"}
                ]),
            )
        },
        |api| {
            let mut warnings = Vec::new();
            assert_eq!(
                capture(api, "x/y", &mut warnings).unwrap(),
                Some(json!({"Büg!":{"color":"aabbcc","description":""}}))
            );
            assert_eq!(
                warnings,
                ["archived GitHub label \"former\" omitted from capture"]
            );
        },
    );
}

#[test]
fn capture_of_only_archived_labels_omits_the_section_and_orders_safe_warnings() {
    with_server(
        |method, path, _| {
            assert_eq!((method, path), ("GET", LIST));
            (
                200,
                json!([
                    {"name":"z","archived_at":"2024-03-01T12:00:00Z"},
                    {"name":"a\n\"b","archived_at":"2024-03-02T12:00:00Z"}
                ]),
            )
        },
        |api| {
            let mut warnings = vec!["previous warning".to_string()];
            assert_eq!(capture(api, "x/y", &mut warnings).unwrap(), None);
            assert_eq!(
                warnings,
                [
                    "previous warning",
                    r#"archived GitHub label "a\n\"b" omitted from capture"#,
                    r#"archived GitHub label "z" omitted from capture"#
                ]
            );
        },
    );
}

#[test]
fn preserves_existing_spelling_and_only_patches_changed_properties() {
    const LABEL: &str = "/repos/x/y/labels/B%C3%9CG%2FAPI%3F%23";
    let label =
        json!({"id":9,"name":"BÜG/API?#","color":"AA00FE","description":"old","archived_at":null});
    let mut writes = Vec::new();
    with_server(
        |method, path, body| match (method, path) {
            ("GET", LIST) => (200, json!([label, {"name":"keep me","archived_at":null}])),
            ("GET", LABEL) => (200, label.clone()),
            ("PATCH", LABEL) => {
                writes.push(body);
                (200, Value::Null)
            }
            _ => panic!("unexpected request: {method} {path}"),
        },
        |api| {
            let (approved, rows) = plan(
                api,
                "x/y",
                &json!({"büg/api?#":{"color":"aa00fe", "description":""}}),
            )
            .unwrap();
            assert_eq!(
                rows,
                vec![
                    Row::new(
                        r#"labels["büg/api?#"].color"#,
                        json!("aa00fe"),
                        json!("aa00fe"),
                        Status::Compliant
                    ),
                    Row::new(
                        r#"labels["büg/api?#"].description"#,
                        json!("old"),
                        json!(""),
                        Status::Change
                    ),
                ]
            );
            apply(api, "x/y", &approved).unwrap();
        },
    );
    assert_eq!(writes, [json!({"description":""})]);
}

#[test]
fn creates_with_explicit_or_neutral_color_without_managing_existing_color() {
    let mut writes = Vec::new();
    with_server(
        |method, path, body| match (method, path) {
            ("GET", LIST) => (
                200,
                json!([{"name":"Exists","description":null,"color":"badbad","archived_at":null}]),
            ),
            ("GET", "/repos/x/y/labels/new" | "/repos/x/y/labels/custom") => (404, Value::Null),
            ("POST", LABELS) => {
                writes.push(body);
                (201, Value::Null)
            }
            _ => panic!("unexpected request: {method} {path}"),
        },
        |api| {
            let (approved, rows) = plan(
                api,
                "x/y",
                &json!({"exists":{}, "new":{}, "custom":{"color":"ff0000","description":"urgent"}}),
            )
            .unwrap();
            let existing = rows
                .iter()
                .find(|r| r.field == r#"labels["exists"]"#)
                .unwrap();
            assert_eq!(existing.status, Status::Compliant);
            let new = rows.iter().find(|r| r.field == r#"labels["new"]"#).unwrap();
            assert_eq!(new.desired, json!({"color":"ededed"}));
            assert!(new.note.as_deref().unwrap().contains("only on creation"));
            apply(api, "x/y", &approved).unwrap();
        },
    );
    assert_eq!(
        writes,
        [
            json!({"name":"custom","color":"ff0000","description":"urgent"}),
            json!({"name":"new","color":"ededed"}),
        ]
    );
}

#[test]
fn replacement_or_change_to_a_managed_precondition_blocks_update() {
    let old = json!({"id":5,"name":"bug","color":"c0ffee","description":"old","archived_at":null});
    for fresh in [
        json!({"id":6,"name":"bug","color":"c0ffee","description":"old","archived_at":null}),
        json!({"id":5,"name":"bug","color":"c0ffee","description":"recent edit","archived_at":null}),
        json!({"id":5,"name":"bug","color":"c0ffee","description":"old","archived_at":"2024-03-01T12:00:00Z"}),
    ] {
        with_server(
            |method, path, _| match (method, path) {
                ("GET", LIST) => (200, json!([old])),
                ("GET", "/repos/x/y/labels/bug") => (200, fresh.clone()),
                _ => panic!("unexpected request: {method} {path}"),
            },
            |api| {
                let (approved, _) = plan(
                    api,
                    "x/y",
                    &json!({"bug":{"color":"000000","description":"old"}}),
                )
                .unwrap();
                assert!(apply(api, "x/y", &approved)
                    .unwrap_err()
                    .to_string()
                    .contains("since approval"));
            },
        );
    }
}

#[test]
fn revalidates_each_write_without_blocking_on_unmanaged_edits() {
    let mut updated = false;
    with_server(
        |method, path, body| match (method, path) {
            ("GET", LIST) => (
                200,
                json!([{"id":2,"name":"bug","color":"000000","description":null,"archived_at":null}]),
            ),
            ("GET", "/repos/x/y/labels/bug") => (
                200,
                json!({"id":2,"name":"bug","color":"000000","description":"user edit","archived_at":null}),
            ),
            ("PATCH", "/repos/x/y/labels/bug") => {
                assert_eq!(body, json!({"color":"ffffff"}));
                updated = true;
                (200, Value::Null)
            }
            ("GET", "/repos/x/y/labels/new") if updated => {
                (200, json!({"id":3,"name":"New","archived_at":null}))
            }
            ("GET", "/repos/x/y/labels/new") => (404, Value::Null),
            _ => panic!("unexpected request: {method} {path}"),
        },
        |api| {
            let (approved, _) =
                plan(api, "x/y", &json!({"bug":{"color":"ffffff"},"new":{}})).unwrap();
            assert!(apply(api, "x/y", &approved)
                .unwrap_err()
                .to_string()
                .contains("appeared"));
        },
    );
    assert!(updated);
}

#[test]
fn archived_labels_block_presence_and_field_drift_without_writes() {
    with_server(
        |method, path, _| {
            assert_eq!((method, path), ("GET", LIST));
            (
                200,
                json!([
                    {"name":"old","archived_at":"2024-03-01T12:00:00Z"},
                    {"name":"old.color","color":"012345","archived_at":"2024-03-01T12:00:00Z"}
                ]),
            )
        },
        |api| {
            let (plan, rows) = plan(
                api,
                "x/y",
                &json!({"old":{}, "old.color":{"color":"ffffff"}}),
            )
            .unwrap();
            assert!(!plan.needs_write());
            assert_eq!(
                rows.iter().map(|r| r.field.as_str()).collect::<Vec<_>>(),
                [r#"labels["old"]"#, r#"labels["old.color"]"#]
            );
            assert!(rows
                .iter()
                .all(|r| r.status == Status::Blocked
                    && r.note.as_deref().unwrap().contains("archived")));
        },
    );
}

#[test]
fn unknown_archive_state_fails_capture_and_selected_plans_but_not_unrelated_plans() {
    for invalid in [
        json!({"name":"unknown"}),
        json!({"name":"unknown","archived_at":false}),
        json!({"name":"unknown","archived_at":""}),
    ] {
        with_server(
            |method, path, _| {
                assert_eq!((method, path), ("GET", LIST));
                (200, json!([invalid]))
            },
            |api| {
                assert!(capture(api, "x/y", &mut Vec::new())
                    .unwrap_err()
                    .to_string()
                    .contains("archived_at"));
                assert!(plan(api, "x/y", &json!({"unknown":{}}))
                    .unwrap_err()
                    .to_string()
                    .contains("archived_at"));
                let (approved, _) = plan(api, "x/y", &json!({"other":{}})).unwrap();
                assert!(approved.needs_write());
            },
        );
    }
}

#[test]
fn missing_fresh_archive_state_blocks_patch() {
    with_server(
        |method, path, _| match (method, path) {
            ("GET", LIST) => (
                200,
                json!([
                    {"id":1,"name":"bug","color":"abcdef","archived_at":null}
                ]),
            ),
            ("GET", "/repos/x/y/labels/bug") => {
                (200, json!({"id":1,"name":"bug","color":"abcdef"}))
            }
            _ => panic!("unexpected request: {method} {path}"),
        },
        |api| {
            let (approved, _) = plan(api, "x/y", &json!({"bug":{"color":"000000"}})).unwrap();
            assert!(apply(api, "x/y", &approved)
                .unwrap_err()
                .to_string()
                .contains("archived_at"));
        },
    );
}

#[test]
fn dot_segment_updates_cannot_escape_label_endpoint() {
    with_server(
        |method, path, _| {
            assert_eq!((method, path), ("GET", LIST));
            (
                200,
                json!([{"id":4,"name":"..","color":"123456","description":null,"archived_at":null}]),
            )
        },
        |api| {
            let err = plan(api, "x/y", &json!({"..":{"color":"abcdef"}})).unwrap_err();
            assert!(err.to_string().contains("cannot safely address"));
        },
    );
}
