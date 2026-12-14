#[cfg(test)]
mod tests;

use crate::{
    api::{seg, Api},
    policy::label_field,
    report::{Row, Status},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{Map, Value};
use std::collections::{hash_map::Entry, HashMap};

fn name(label: &Value) -> Result<&str> {
    label["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing or invalid GitHub label name")
}

fn id(label: &Value) -> Result<u64> {
    label["id"]
        .as_u64()
        .context("missing or invalid GitHub label id")
}

fn inventory(api: &Api, collection: &str) -> Result<HashMap<String, Value>> {
    let labels = api.pages(collection)?;
    let mut by_name = HashMap::with_capacity(labels.len());
    for label in labels {
        match by_name.entry(name(&label)?.to_lowercase()) {
            Entry::Occupied(entry) => bail!("ambiguous GitHub label name {:?}", entry.key()),
            Entry::Vacant(entry) => {
                entry.insert(label);
            }
        }
    }
    Ok(by_name)
}

fn archived(label: &Value) -> Result<bool> {
    match label.get("archived_at") {
        Some(Value::Null) => Ok(false),
        Some(Value::String(timestamp)) if !timestamp.is_empty() => Ok(true),
        _ => bail!(
            "missing or invalid archived_at for GitHub label {:?}",
            name(label)?
        ),
    }
}

fn property(label: &Value, key: &str) -> Result<Value> {
    match key {
        "color" => {
            let color = label[key]
                .as_str()
                .filter(|s| s.len() == 6 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                .context("missing or invalid six-digit label color")?;
            Ok(color.to_ascii_lowercase().into())
        }
        "description" => match label.get(key) {
            Some(Value::Null) => Ok("".into()),
            Some(v @ Value::String(_)) => Ok(v.clone()),
            _ => bail!("missing or invalid label description"),
        },
        _ => bail!("unsupported label property {key:?}"),
    }
}

pub fn capture(api: &Api, repo: &str, warnings: &mut Vec<String>) -> Result<Option<Value>> {
    let mut result = Map::new();
    let first_warning = warnings.len();
    for label in inventory(api, &format!("/repos/{repo}/labels"))?.into_values() {
        let name = name(&label)?;
        if archived(&label)? {
            warnings.push(format!(
                "archived GitHub label {name:?} omitted from capture"
            ));
            continue;
        }
        let fields = ["color", "description"]
            .into_iter()
            .map(|key| Ok((key.to_owned(), property(&label, key)?)))
            .collect::<Result<Map<_, _>>>()?;
        result.insert(name.to_owned(), fields.into());
    }
    warnings[first_warning..].sort_unstable();
    Ok((!result.is_empty()).then_some(result.into()))
}

#[derive(Debug, PartialEq)]
enum Change {
    Create {
        name: String,
        fields: Map<String, Value>,
    },
    Update {
        name: String,
        id: u64,
        // Include managed fields that already agreed: a concurrent edit to one
        // invalidates approval even though that field isn't in the PATCH body.
        observed: Map<String, Value>,
        patch: Value,
    },
}

#[derive(Debug, Default, PartialEq)]
pub struct Plan(Vec<Change>);

impl Plan {
    pub fn needs_write(&self) -> bool {
        !self.0.is_empty()
    }
}

fn addressable(name: &str) -> bool {
    // URL parsers resolve even percent-encoded dot segments before transmission.
    !matches!(name, "." | "..")
}

fn label_path(collection: &str, name: &str) -> String {
    debug_assert!(addressable(name));
    format!("{collection}/{}", seg(name))
}

pub fn plan(api: &Api, repo: &str, desired: &Value) -> Result<(Plan, Vec<Row>)> {
    let desired = desired.as_object().context("expected label mapping")?;
    let mut plan = Plan::default();
    let mut rows = Vec::new();
    if desired.is_empty() {
        return Ok((plan, rows));
    }
    let collection = format!("/repos/{repo}/labels");
    let inventory = inventory(api, &collection)?;
    for (selector, fields) in desired {
        let path = label_field(selector);
        let fields = fields.as_object().context("expected label properties")?;
        let Some(label) = inventory.get(&selector.to_lowercase()) else {
            let default_color = !fields.contains_key("color");
            let mut create = fields.clone();
            if default_color {
                create.insert("color".into(), "ededed".into());
            }
            let mut row = Row::new(
                path,
                Value::Null,
                Value::Object(create.clone()),
                Status::Change,
            );
            if default_color {
                row = row.note("Default color is used only on creation; color remains unmanaged");
            }
            rows.push(row);
            plan.0.push(Change::Create {
                name: selector.clone(),
                fields: create,
            });
            continue;
        };
        if archived(label)? {
            rows.push(Row::blocker(
                &path,
                "GitHub label is archived; unarchive it manually before managing it",
            ));
            continue;
        }
        if fields.is_empty() {
            rows.push(Row::new(
                path,
                Value::Object(Map::new()),
                Value::Object(Map::new()),
                Status::Compliant,
            ));
            continue;
        }
        let mut observed = Map::new();
        let mut patch = Map::new();
        for (key, want) in fields {
            let got = property(label, key).with_context(|| format!("reading {path}.{key}"))?;
            let equal = if key == "color" {
                got.as_str()
                    .zip(want.as_str())
                    .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
            } else {
                got == *want
            };
            let status = if equal {
                Status::Compliant
            } else {
                patch.insert(key.clone(), want.clone());
                Status::Change
            };
            rows.push(Row::new(
                format!("{path}.{key}"),
                got.clone(),
                want.clone(),
                status,
            ));
            observed.insert(key.clone(), got);
        }
        if !patch.is_empty() {
            let name = name(label)?;
            ensure!(
                addressable(name),
                "cannot safely address GitHub label {name:?} by URL"
            );
            plan.0.push(Change::Update {
                name: name.into(),
                id: id(label)?,
                observed,
                patch: patch.into(),
            });
        }
    }
    Ok((plan, rows))
}

pub fn apply(api: &Api, repo: &str, approved: &Plan) -> Result<()> {
    let collection = format!("/repos/{repo}/labels");
    for change in &approved.0 {
        match change {
            Change::Create { name, fields } => {
                let absent = if addressable(name) {
                    api.optional(&label_path(&collection, name))?.is_none()
                } else {
                    !inventory(api, &collection)?.contains_key(name)
                };
                ensure!(
                    absent,
                    "label {name:?} appeared since approval; re-plan before writing"
                );
                let mut body = fields.clone();
                body.insert("name".into(), name.clone().into());
                api.send("POST", &collection, &body.into())?;
            }
            Change::Update {
                name: original_name,
                id: approved_id,
                observed,
                patch,
            } => {
                let path = label_path(&collection, original_name);
                let fresh = api
                    .get(&path)
                    .with_context(|| format!("re-reading label {original_name:?}"))?;
                ensure!(id(&fresh)? == *approved_id && name(&fresh)?.to_lowercase() == original_name.to_lowercase(),
                    "label {original_name:?} identity changed since approval; re-plan before writing");
                ensure!(
                    !archived(&fresh)?,
                    "label {original_name:?} was archived since approval; re-plan before writing"
                );
                for (key, before) in observed {
                    ensure!(property(&fresh, key)? == *before,
                        "label {original_name:?} {key} changed since approval; re-plan before writing");
                }
                api.send("PATCH", &path, patch)?;
            }
        }
    }
    Ok(())
}
