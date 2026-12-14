use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};

use crate::report::{Row, Status};

type Path = Vec<String>;

pub struct Policy {
    standard: Value,
    targets: Vec<String>,
    exceptions: BTreeMap<String, Exception>,
}

struct Exception {
    reason: String,
    set: Vec<(Path, Value)>,
    ignore: Vec<Path>,
}

pub fn validate_repo(repo: &str) -> Result<()> {
    let valid = repo.split_once('/').is_some_and(|(owner, name)| {
        !owner.is_empty()
            && owner.len() <= 39
            && !name.is_empty()
            && name.len() <= 100
            && name != "."
            && name != ".."
            && owner
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    });
    ensure!(valid, "invalid repository {repo:?}: expected owner/name");
    Ok(())
}

// Deserialize to YAML Value first: its mapping visitor rejects duplicate keys,
// unlike serde_json::Value's last-key-wins visitor. Never coerce YAML keys.
fn decode(value: serde_yaml::Value) -> Result<Value> {
    use serde_yaml::Value as Y;
    match value {
        Y::Null => bail!("null is not a policy value; omit unmanaged fields"),
        Y::Tagged(_) => bail!("YAML tags are not supported"),
        Y::Mapping(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                let Y::String(key) = key else {
                    bail!("expected a string mapping key")
                };
                let value = decode(value).with_context(|| format!("invalid {key}"))?;
                out.insert(key, value);
            }
            Ok(Value::Object(out))
        }
        Y::Sequence(items) => Ok(Value::Array(
            items.into_iter().map(decode).collect::<Result<_>>()?,
        )),
        other => Ok(serde_json::to_value(other)?),
    }
}

fn object<'a>(v: &'a Value, path: &str) -> Result<&'a Map<String, Value>> {
    v.as_object()
        .with_context(|| format!("{path} must be a mapping"))
}

fn known<'a>(v: &'a Value, path: &str, keys: &[&str]) -> Result<&'a Map<String, Value>> {
    let m = object(v, path)?;
    for key in m.keys() {
        ensure!(keys.contains(&key.as_str()), "unknown field {path}.{key}");
    }
    Ok(m)
}

fn text<'a>(v: &'a Value, path: &str) -> Result<&'a str> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("{path} must be a nonempty string"))
}

fn strings<'a>(v: &'a Value, path: &str) -> Result<Vec<&'a str>> {
    v.as_array()
        .with_context(|| format!("{path} must be a list"))?
        .iter()
        .map(|s| text(s, path))
        .collect()
}

const FEATURES: &[&str] = &[
    "pullRequests",
    "issues",
    "projects",
    "wiki",
    "discussions",
    "pullRequestCreationPolicy",
];
const LABEL_FIELDS: &[&str] = &["color", "description"];
const METHODS: &[&str] = &["squash", "rebase", "mergeCommit"];
const MERGE: &[&str] = &["squash", "rebase", "mergeCommit", "deleteBranchAfterMerge"];
const BRANCH: &[&str] = &[
    "reviews",
    "requiredStatusChecks",
    "allowForcePushes",
    "allowDeletions",
];
const PROVIDERS: &[&str] = &[
    "github",
    "patreon",
    "open_collective",
    "ko_fi",
    "tidelift",
    "community_bridge",
    "liberapay",
    "issuehunt",
    "lfx_crowdfunding",
    "polar",
    "buy_me_a_coffee",
    "thanks_dev",
    "custom",
];

pub(crate) fn validate_provider(name: &str, v: &Value) -> Result<()> {
    ensure!(PROVIDERS.contains(&name), "unknown funding provider {name}");
    let entries = if let Some(entries) = v.as_array() {
        let max = match name {
            // One organization and up to four developers; roles aren't known offline.
            "github" => 5,
            "custom" => 4,
            _ => bail!("funding.file.{name} must be a single account or project identifier"),
        };
        ensure!(
            (1..=max).contains(&entries.len()),
            "funding.file.{name} must have between 1 and {max} entries"
        );
        entries.as_slice()
    } else {
        std::slice::from_ref(v)
    };
    for (i, entry) in entries.iter().enumerate() {
        let s = entry
            .as_str()
            .filter(|s| !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || c.is_control()))
            .with_context(|| {
                format!("funding.file.{name} requires nonempty strings without whitespace")
            })?;
        if name == "custom" {
            // URL parsers accept and repair missing authority delimiters and backslashes.
            ensure!(
                s.split_once("://").is_some_and(|(scheme, rest)| {
                    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
                        && !rest.is_empty()
                        && !rest.starts_with(['/', '?', '#'])
                }) && !s.contains('\\')
                    && reqwest::Url::parse(s).is_ok_and(|url| url.has_host()),
                "funding.file.custom requires absolute HTTP(S) URLs"
            );
        } else if name == "github" {
            ensure!(
                s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
                "funding.file.github requires account names, not URLs or paths"
            );
            ensure!(
                !entries[..i].iter().any(|previous| {
                    previous.as_str().is_some_and(|p| p.eq_ignore_ascii_case(s))
                }),
                "duplicate funding.file.github account {s}"
            );
        } else {
            ensure!(
                !s.contains("://"),
                "funding.file.{name} requires an account or project identifier, not a URL"
            );
        }
    }
    Ok(())
}

fn valid_selector(s: &str) -> bool {
    s == "@default"
        || (!s.is_empty()
            && s != "@"
            && s != "HEAD"
            && !s.starts_with('-')
            && !s.contains("..")
            && !s.contains("@{")
            && !s.ends_with('.')
            && s.split('/')
                .all(|c| !c.is_empty() && !c.starts_with('.') && !c.ends_with(".lock"))
            && s.bytes()
                .all(|c| c > 32 && c != 127 && !b"~^:?*[\\".contains(&c)))
}

pub(crate) fn label_field(name: &str) -> String {
    format!(
        "labels[{}]",
        serde_json::to_string(name).expect("a string is always JSON serializable")
    )
}

fn display_path<S: Borrow<str>>(path: &[S]) -> String {
    if let [section, label, tail @ ..] = path
        && section.borrow() == "labels"
    {
        let mut field = label_field(label.borrow());
        for key in tail {
            field.push('.');
            field.push_str(key.borrow());
        }
        field
    } else {
        path.join(".")
    }
}

fn validate_label_name(label: &str) -> Result<()> {
    ensure!(
        !label.trim().is_empty()
            && label.chars().count() <= 50
            && !label.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
        "label name {label:?} must be nonblank, at most 50 characters, and contain no control characters or line separators"
    );
    Ok(())
}

fn schema(path: &[&str], v: &Value) -> Result<()> {
    let name = || display_path(path);
    let keys: &[&str] = match path {
        [] => &["features", "merge", "branches", "funding", "labels"],
        ["labels"] => {
            for (label, fields) in object(v, "labels")? {
                validate_label_name(label)?;
                schema(&["labels", label], fields)?;
            }
            return Ok(());
        }
        ["labels", _] => LABEL_FIELDS,
        ["labels", _, "color"] => {
            ensure!(
                v.as_str()
                    .is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit())),
                "{} must be six hexadecimal digits without #",
                name()
            );
            return Ok(());
        }
        ["labels", _, "description"] => {
            ensure!(
                v.as_str().is_some_and(|s| s.chars().count() <= 100),
                "{} must be a string of at most 100 characters",
                name()
            );
            return Ok(());
        }
        ["features"] => FEATURES,
        ["merge"] => MERGE,
        ["branches"] => {
            for (selector, branch) in object(v, "branches")? {
                ensure!(
                    valid_selector(selector),
                    "invalid branch selector {selector:?}"
                );
                schema(&["branches", selector], branch)?;
            }
            return Ok(());
        }
        ["branches", _] => BRANCH,
        ["branches", _, "reviews"] => &["requiredApprovals", "dismissStale"],
        ["branches", _, "requiredStatusChecks"] => &["strict", "contexts"],
        ["funding"] => &["file"],
        ["funding", "file"] => {
            for (provider, value) in object(v, "funding.file")? {
                validate_provider(provider, value)?;
            }
            return Ok(());
        }
        ["features", "pullRequestCreationPolicy"] => {
            ensure!(
                matches!(v.as_str(), Some("all" | "collaborators_only")),
                "{} must be all or collaborators_only",
                name()
            );
            return Ok(());
        }
        ["branches", _, "reviews", "requiredApprovals"] => {
            ensure!(
                v.as_u64().is_some_and(|n| n <= 6),
                "{} must be an integer from 0 to 6",
                name()
            );
            return Ok(());
        }
        ["branches", _, "requiredStatusChecks", "contexts"] => {
            let mut seen = BTreeSet::new();
            for context in strings(v, &name())? {
                ensure!(seen.insert(context), "duplicate status check {context}");
            }
            return Ok(());
        }
        _ => {
            ensure!(v.is_boolean(), "{} must be boolean", name());
            return Ok(());
        }
    };
    for (key, child) in known(v, &name(), keys)? {
        let mut nested = path.to_vec();
        nested.push(key);
        schema(&nested, child)?;
    }
    Ok(())
}

fn combination(v: &Value) -> Result<()> {
    if let Some(labels) = v["labels"].as_object() {
        let mut seen = BTreeSet::new();
        for label in labels.keys() {
            ensure!(
                seen.insert(label.to_lowercase()),
                "duplicate label {label:?}"
            );
        }
    }
    ensure!(
        !METHODS.iter().all(|k| v["merge"][*k] == false),
        "at least one merge method must be enabled"
    );
    Ok(())
}

// Sections and leaves use dotted paths. Branch selectors are literal names,
// not dotted object hierarchies. Prefer an existing selector (longest first).
fn field_path(raw: &str, standard: &Value) -> Result<Path> {
    if let Some(rest) = raw.strip_prefix("labels[") {
        ensure!(
            rest.starts_with('"'),
            "expected JSON-quoted label in {raw:?}"
        );
        let mut tokens = serde_json::Deserializer::from_str(rest).into_iter::<String>();
        let label = tokens
            .next()
            .context("missing label")?
            .context("invalid JSON label name")?;
        validate_label_name(&label)?;
        let mut path = vec!["labels".into(), label];
        let suffix = rest[tokens.byte_offset()..]
            .strip_prefix(']')
            .with_context(|| format!("expected ] after label name in {raw:?}"))?;
        if !suffix.is_empty() {
            let field = suffix
                .strip_prefix('.')
                .filter(|f| LABEL_FIELDS.contains(f))
                .with_context(|| format!("unknown label field in {raw:?}"))?;
            path.push(field.into());
        }
        return Ok(path);
    }
    if let Some(rest) = raw.strip_prefix("labels.") {
        let (label, field) = rest
            .rsplit_once('.')
            .filter(|(_, f)| LABEL_FIELDS.contains(f))
            .map_or((rest, None), |(name, f)| (name, Some(f)));
        validate_label_name(label)?;
        let mut path = vec!["labels".into(), label.into()];
        if let Some(field) = field {
            path.push(field.into());
        }
        return Ok(path);
    }
    let Some(rest) = raw.strip_prefix("branches.") else {
        return Ok(raw.split('.').map(str::to_owned).collect());
    };
    let (selector, tail) = if let Some(s) = standard["branches"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .filter(|s| {
            rest == s.as_str()
                || rest
                    .strip_prefix(s.as_str())
                    .is_some_and(|r| r.starts_with('.'))
        })
        .filter(|s| {
            let r = &rest[s.len()..];
            r.is_empty() || BRANCH.contains(&r[1..].split('.').next().unwrap_or(""))
        })
        .max_by_key(|s| s.len())
    {
        (s.as_str(), rest.get(s.len() + 1..))
    } else {
        let mut split = None;
        for (i, _) in rest.match_indices('.') {
            let r = &rest[i + 1..];
            if BRANCH.contains(&r.split('.').next().unwrap_or("")) {
                split = Some((&rest[..i], Some(r)));
            }
        }
        split.unwrap_or((rest, None))
    };
    ensure!(valid_selector(selector), "invalid branch selector in {raw}");
    let mut path = vec!["branches".into(), selector.into()];
    if let Some(r) = tail {
        path.extend(r.split('.').map(str::to_owned));
    }
    Ok(path)
}

// Resolve legacy paths only when no literal label could change their meaning.
// Include names introduced by sibling sets, independent of declaration order.
fn validate_legacy_label_path(
    raw: &str,
    path: &[String],
    labels: &Value,
    set_names: &BTreeSet<&str>,
) -> Result<()> {
    let Some(rest) = raw.strip_prefix("labels.") else {
        return Ok(());
    };
    let known = |s: &str| labels.get(s).is_some() || set_names.contains(s);
    if path.len() == 3 {
        ensure!(
            !known(rest),
            "ambiguous label path {raw:?}: use {} or {}",
            label_field(rest),
            display_path(path)
        );
    } else {
        // A misspelt attribute of a known label must not create a new label.
        ensure!(
            labels.get(rest).is_some() || !rest.match_indices('.').any(|(i, _)| known(&rest[..i])),
            "unknown label field in {raw:?}; use {} for a literal label",
            label_field(rest)
        );
    }
    Ok(())
}

fn get<'a>(mut v: &'a Value, path: &[String]) -> Option<&'a Value> {
    for key in path {
        v = v.get(key)?;
    }
    Some(v)
}

fn put(mut v: &mut Value, path: &[String], value: Value) {
    for key in path {
        v = &mut v[key];
    }
    *v = value;
}

fn remove(v: &mut Value, path: &[String]) {
    if let Some((first, rest)) = path.split_first()
        && let Some(m) = v.as_object_mut()
    {
        if rest.is_empty() {
            m.remove(first);
        } else if let Some(child) = m.get_mut(first) {
            remove(child, rest);
        }
    }
}

fn prune(v: &mut Value) {
    if let Some(m) = v.as_object_mut() {
        m.retain(|_, child| {
            prune(child);
            !child.as_object().is_some_and(Map::is_empty)
        });
    }
}

impl Policy {
    pub fn parse(s: &str) -> Result<Self> {
        let doc = decode(serde_yaml::from_str(s)?)?;
        let top = known(
            &doc,
            "policy",
            &["version", "standard", "targets", "exceptions"],
        )?;
        ensure!(
            doc["version"].as_u64() == Some(1),
            "expected policy version: 1"
        );
        let standard = top.get("standard").context("missing standard")?;
        schema(&[], standard)?;
        combination(standard)?;
        let targets = if let Some(v) = top.get("targets") {
            strings(v, "targets")?
                .into_iter()
                .map(String::from)
                .collect()
        } else {
            vec![]
        };
        repositories(&targets)?;
        let mut exceptions = BTreeMap::new();
        if let Some(v) = top.get("exceptions") {
            for (repo, entry) in object(v, "exceptions")? {
                validate_repo(repo)?;
                let m = known(entry, repo, &["reason", "set", "ignore"])?;
                let mut ex = Exception {
                    reason: text(&entry["reason"], "exception reason")?.to_owned(),
                    set: vec![],
                    ignore: vec![],
                };
                let set = m.get("set").map(|v| object(v, "set")).transpose()?;
                if let Some(set) = set {
                    for (raw, value) in set {
                        ex.set.push((field_path(raw, standard)?, value.clone()));
                    }
                }
                let set_names: BTreeSet<_> = ex
                    .set
                    .iter()
                    .filter_map(|(p, _)| match p.as_slice() {
                        [section, name, ..] if section == "labels" => Some(name.as_str()),
                        _ => None,
                    })
                    .collect();
                for (raw, (path, value)) in set.into_iter().flat_map(|m| m.keys()).zip(&ex.set) {
                    validate_legacy_label_path(raw, path, &standard["labels"], &set_names)?;
                    // Validate an isolated patch before inserting it into a real tree.
                    let mut patch = json!({});
                    put(&mut patch, path, value.clone());
                    schema(&[], &patch).with_context(|| {
                        format!("invalid set {} for {repo}", display_path(path))
                    })?;
                }
                if let Some(v) = m.get("ignore") {
                    for raw in strings(v, "ignore")? {
                        let path = field_path(raw, standard)?;
                        validate_legacy_label_path(raw, &path, &standard["labels"], &set_names)?;
                        ensure!(
                            get(standard, &path).is_some(),
                            "ignored path {} not managed in standard",
                            display_path(&path)
                        );
                        ex.ignore.push(path);
                    }
                }
                let mut paths: Vec<_> = ex
                    .set
                    .iter()
                    .map(|(p, _)| p)
                    .chain(ex.ignore.iter())
                    .collect();
                ensure!(!paths.is_empty(), "empty exception for {repo}");
                paths.sort_unstable();
                for pair in paths.windows(2) {
                    ensure!(
                        !pair[1].starts_with(pair[0]),
                        "overlapping exception paths for {repo}: {} and {}",
                        display_path(pair[0]),
                        display_path(pair[1])
                    );
                }
                ensure!(
                    exceptions.insert(repo.to_ascii_lowercase(), ex).is_none(),
                    "duplicate exception repository {repo}"
                );
            }
        }
        let policy = Self {
            standard: standard.clone(),
            targets,
            exceptions,
        };
        for repo in policy.exceptions.keys() {
            policy
                .effective(repo)
                .with_context(|| format!("invalid effective policy for {repo}"))?;
        }
        Ok(policy)
    }

    pub fn new_targets<'a>(&self, requested: &'a [String]) -> Vec<&'a str> {
        requested
            .iter()
            .filter(|repo| {
                !self
                    .targets
                    .iter()
                    .any(|saved| saved.eq_ignore_ascii_case(repo))
            })
            .map(String::as_str)
            .collect()
    }

    pub fn select(&self, cli: &[String]) -> Result<Vec<String>> {
        let repos = if cli.is_empty() { &self.targets } else { cli };
        ensure!(
            !repos.is_empty(),
            "no targets: add targets to the policy or pass OWNER/REPO arguments"
        );
        repositories(repos)?;
        Ok(repos.to_vec())
    }

    pub fn effective(&self, repo: &str) -> Result<(Value, Vec<Row>)> {
        validate_repo(repo)?;
        let mut v = self.standard.clone();
        let mut rows = Vec::new();
        if let Some(ex) = self.exceptions.get(&repo.to_ascii_lowercase()) {
            for (p, value) in &ex.set {
                put(&mut v, p, value.clone());
            }
            for p in &ex.ignore {
                rows.push(
                    Row::new(
                        display_path(p),
                        Value::Null,
                        get(&v, p).cloned().unwrap_or_default(),
                        Status::Exempt,
                    )
                    .note(&ex.reason),
                );
                remove(&mut v, p);
            }
        }
        // A label's empty mapping manages its existence, unlike other empty sections.
        v.as_object_mut().unwrap().retain(|section, value| {
            if section != "labels" {
                prune(value);
            }
            !value.as_object().is_some_and(Map::is_empty)
        });
        combination(&v)?;
        Ok((v, rows))
    }
}

fn repositories(repos: &[String]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for repo in repos {
        validate_repo(repo)?;
        ensure!(
            seen.insert(repo.to_ascii_lowercase()),
            "duplicate repository {repo}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(standard: &str, extra: &str) -> Result<Policy> {
        Policy::parse(&format!("version: 1\nstandard: {standard}\n{extra}"))
    }

    #[test]
    fn distinguishes_false_from_unmanaged_and_resolves_dotted_branch_paths() -> Result<()> {
        let policy = parse(
            "{branches: {release/v1.2: {reviews: {requiredApprovals: 2, dismissStale: true}}}, features: {wiki: true}}",
            "exceptions:\n  Acme/SDK:\n    reason: Legacy releases\n    set: {branches.release/v1.2.reviews.requiredApprovals: 3, features.wiki: false}\n    ignore: [branches.release/v1.2.reviews.dismissStale]",
        )?;
        let (v, exempt) = policy.effective("ACME/sdk")?;
        assert_eq!(
            v,
            json!({"branches":{"release/v1.2":{"reviews":{"requiredApprovals":3}}},"features":{"wiki":false}})
        );
        assert_eq!(exempt.len(), 1);
        let (v, exempt) = policy.effective("acme/sdk-old")?;
        assert_eq!(v["features"]["wiki"], true);
        assert!(exempt.is_empty());
        Ok(())
    }

    #[test]
    fn rejects_nested_duplicates_nulls_unknowns_and_invalid_types() {
        for standard in [
            "{features: {wiki: false, wiki: true}}",
            "{features: {wiki: null}}",
            "{features: {issue: true}}",
            "{features: {wiki: 'true'}}",
            "{features: {42: true}}",
            "{branches: {main: {reviews: {requiredApprovals: 7}}}}",
            "{funding: {file: {custom: [null]}}}",
            "{funding: {file: {typo: foo}}}",
        ] {
            assert!(parse(standard, "").is_err(), "{standard}");
        }
        assert!(parse("{}", "targets: []\n---\nversion: 1").is_err());
    }

    #[test]
    fn funding_accepts_project_identifiers_and_documented_limits() -> Result<()> {
        for (provider, value) in [
            ("tidelift", json!("npm/@scope/project")),
            ("thanks_dev", json!("u/gh/owner")),
            ("github", json!("owner")),
            ("github", json!(["org", "a", "b", "c", "d"])),
            ("custom", json!("https://example.org/donate?project=sdk")),
            (
                "custom",
                json!([
                    "http://a.org",
                    "https://b.org",
                    "https://c.org",
                    "https://d.org"
                ]),
            ),
        ] {
            let desired = json!({"funding": {"file": {(provider): value}}});
            let policy = parse(&desired.to_string(), "")?;
            assert_eq!(policy.effective("acme/sdk")?.0, desired);
        }
        Ok(())
    }

    #[test]
    fn funding_rejects_invalid_values_in_standards_and_exceptions() {
        for (provider, value) in [
            ("unknown", json!("owner")),
            ("patreon", json!(["owner"])),
            ("ko_fi", json!(" ")),
            ("patreon", json!("https://patreon.com/owner")),
            ("github", json!("org/account")),
            ("github", json!([])),
            ("github", json!(["a", "b", "c", "d", "e", "f"])),
            ("github", json!(["Octocat", "octocat"])),
            ("github", json!(["owner", false])),
            ("custom", json!([])),
            ("custom", json!(vec!["http://a.org"; 5])),
            ("custom", json!(["https://example.org", "relative/path"])),
            ("custom", json!("ftp://example.org")),
            ("custom", json!("https:///missing-host")),
            ("custom", json!("https://bad host")),
            ("custom", json!("https://example.org:bad")),
        ] {
            let standard = json!({"funding": {"file": {(provider): value}}});
            assert!(parse(&standard.to_string(), "").is_err(), "{standard}");
            let extra = format!(
                "exceptions:\n  acme/sdk:\n    reason: Alternative funding\n    set:\n      funding.file.{provider}: {value}"
            );
            assert!(parse("{}", &extra).is_err(), "{extra}");
        }
    }

    #[test]
    fn validates_exceptions_even_for_unselected_targets() {
        let standard = "{merge: {squash: true, rebase: false, mergeCommit: false}}";
        for fields in [
            "set: {merge.squash: false}",
            "set: {merge.invalid: true}",
            "set: {merge: {squash: true}, merge.squash: false}",
            "ignore: [merge, merge.rebase]",
            "ignore: [mergee]",
            "set: {merge.rebase: true}\n    ignore: [merge]",
        ] {
            let extra = format!("exceptions:\n  acme/sdk:\n    reason: Backports\n    {fields}");
            assert!(parse(standard, &extra).is_err(), "{fields}");
        }
    }

    #[test]
    fn cli_replaces_configured_targets() -> Result<()> {
        let policy = parse("{}", "targets: [acme/a, acme/b]")?;
        assert_eq!(policy.select(&["Acme/B".into()])?, ["Acme/B"]);
        assert_eq!(policy.select(&[])?, ["acme/a", "acme/b"]);
        assert!(parse("{}", "")?.select(&[]).is_err());
        for repo in ["acme/*", "acme/../foo", "acme/..", "acme/", "a/b?x"] {
            assert!(validate_repo(repo).is_err(), "{repo}");
        }
        assert!(parse("{}", "targets: [acme/a, Acme/A]").is_err());
        assert!(parse("{}", "exceptions:\n  acme/a: {reason: A, set: {features.wiki: true}}\n  Acme/A: {reason: B, set: {features.wiki: false}}").is_err());
        Ok(())
    }

    #[test]
    fn label_exceptions_preserve_presence_and_resolve_literal_dotted_names() -> Result<()> {
        let standard = json!({"labels": {
            "kind: UI/v1.2": {"color": "ABCDEF"},
            "release": {"color": "123abc"},
            "release.color": {"description": "old"},
            "triage": {}
        }});
        let extra = r#"
exceptions:
  org/one:
    reason: Team choices
    ignore: ["labels.kind: UI/v1.2.color", labels.triage]
    set:
      'labels["release.color"]': {}
      'labels["release"].color': bbccdd
      labels.new.v2.description: ""
  org/two:
    reason: Team owns labels
    ignore: [labels]
"#;
        let p = parse(&standard.to_string(), extra)?;
        assert_eq!(p.effective("org/base")?.0, standard);
        let (desired, exempt) = p.effective("org/one")?;
        assert_eq!(
            desired,
            json!({"labels": {"kind: UI/v1.2": {}, "release": {"color": "bbccdd"},
                              "release.color": {}, "new.v2": {"description": ""}}})
        );
        assert_eq!(exempt[0].field, r#"labels["kind: UI/v1.2"].color"#);
        assert_eq!(exempt[1].field, r#"labels["triage"]"#);
        assert_eq!(p.effective("org/two")?.0, json!({}));
        Ok(())
    }

    #[test]
    fn legacy_exception_cannot_retarget_when_a_literal_label_is_added() -> Result<()> {
        let original = json!({"labels": {"release": {"color": "123abc"}}});
        let mut collision = original.clone();
        collision["labels"]["release.color"] = json!({});
        for action in [
            "ignore: [labels.release.color]",
            "set: {labels.release.color: abcdef}",
        ] {
            let extra = format!("exceptions:\n  org/repo:\n    reason: Override\n    {action}");
            parse(&original.to_string(), &extra)?;
            let error = parse(&collision.to_string(), &extra)
                .err()
                .context("accepted ambiguity")?;
            assert!(error.to_string().contains("ambiguous label path"));
        }
        for action in [
            r#"set: {'labels["release.color"]': {}, labels.release.color: abcdef}"#,
            "set: {labels.release.color.description: local}\n    ignore: [labels.release.color]",
        ] {
            let extra = format!("exceptions:\n  org/repo:\n    reason: Override\n    {action}");
            let error = parse(&original.to_string(), &extra)
                .err()
                .context("ignored sibling set")?;
            assert!(error.to_string().contains("ambiguous label path"));
        }
        let extra = r#"
exceptions:
  org/repo:
    reason: Both are intentional
    ignore: ['labels["release"].color', 'labels["release.color"]']
"#;
        let (desired, rows) = parse(&collision.to_string(), extra)?.effective("org/repo")?;
        assert_eq!(desired, json!({"labels": {"release": {}}}));
        assert_eq!(rows[0].field, r#"labels["release"].color"#);
        assert_eq!(rows[1].field, r#"labels["release.color"]"#);

        let extra = r#"exceptions:
  org/repo:
    reason: Conflict
    set: {'labels["release.color"].description': text}
    ignore: ['labels["release.color"]']"#;
        let error = parse(&collision.to_string(), extra)
            .err()
            .context("accepted overlapping set and ignore")?;
        assert!(error
            .to_string()
            .contains(r#"labels["release.color"] and labels["release.color"].description"#));
        Ok(())
    }

    #[test]
    fn bracket_paths_decode_json_names_and_reject_other_syntax() -> Result<()> {
        let name = "quote\"]\\猫";
        let standard = json!({"labels": {(name): {"description": "managed"}}});
        let path = r#"labels["quote\"]\\\u732b"].description"#;
        let with_exception = |action: Value| {
            parse(
                &standard.to_string(),
                &format!("exceptions: {}", json!({"org/repo": action})),
            )
        };
        let (desired, rows) =
            with_exception(json!({"reason": "Owned", "ignore": [path]}))?.effective("org/repo")?;
        assert_eq!(desired["labels"][name], json!({}));
        assert_eq!(rows[0].field, r#"labels["quote\"]\\猫"].description"#);
        let (desired, _) = with_exception(json!({"reason": "Defined", "set": {(path): "new"}}))?
            .effective("org/repo")?;
        assert_eq!(desired["labels"][name]["description"], "new");
        for bad in [
            "labels[name]",
            "labels['name']",
            r#"labels["name""#,
            r#"labels["bad\q"]"#,
            r#"labels["name"x]"#,
            r#"labels["name"]tail"#,
            r#"labels["name"].colour"#,
            r#"labels["name"].color.more"#,
            r#"labels["name"]."#,
        ] {
            assert!(
                with_exception(json!({"reason": "Bad", "set": {(bad): {}}})).is_err(),
                "{bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_control_characters_and_line_separators_in_label_names() {
        for c in [
            '\n', '\r', '\t', '\x1b', '\x7f', '\u{85}', '\u{2028}', '\u{2029}',
        ] {
            // Escape for YAML too: otherwise its parser can normalize line breaks.
            let quoted = format!(r#""bad\u{:04x}name""#, c as u32);
            assert!(parse(&format!("{{labels: {{{quoted}: {{}}}}}}"), "").is_err());
            let path = format!("labels[{quoted}]");
            let extra = format!(
                "exceptions:\n  org/repo:\n    reason: Bad\n    set:\n      '{path}': {{}}"
            );
            assert!(parse("{}", &extra).is_err());
        }
    }

    #[test]
    fn validates_label_metadata_names_and_collisions() -> Result<()> {
        let longest = "é".repeat(50);
        let description = "界".repeat(100);
        let valid =
            json!({"labels": {(&longest): {"description": description, "color": "Aa01fF"}}});
        assert_eq!(
            parse(&valid.to_string(), "")?.effective("org/repo")?.0,
            valid
        );
        for labels in [
            json!({"  ": {}}),
            json!({(format!("{longest}x")): {}}),
            json!({"Aa": {}, "aa": {}}),
            json!({"a": []}),
            json!({"a": {"colour": "ffffff"}}),
            json!({"a": {"color": "#ffffff"}}),
            json!({"a": {"color": "abc"}}),
            json!({"a": {"color": "12345g"}}),
            json!({"a": {"color": 123456}}),
            json!({"a": {"description": false}}),
            json!({"a": {"description": format!("{description}x")}}),
        ] {
            assert!(
                parse(&json!({"labels": labels}).to_string(), "").is_err(),
                "{labels}"
            );
        }
        for set in [
            "{labels.ö: {}}",
            "{labels.Ö.colour: {}}",
            "{labels.new.description: false}",
            "{labels.a.description: one, labels.A.color: aabbcc}",
            "{labels.Ö: {}, labels.Ö.color: abcdef}",
        ] {
            let extra = format!("exceptions:\n  org/repo:\n    reason: Local\n    set: {set}");
            assert!(parse("{labels: {Ö: {}}}", &extra).is_err(), "{set}");
        }
        Ok(())
    }

    #[test]
    fn ignoring_last_provider_unmanages_funding() -> Result<()> {
        let policy = parse(
            "{funding: {file: {github: [acme]}}}",
            "exceptions:\n  acme/a: {reason: Team owned, ignore: [funding.file.github]}",
        )?;
        assert_eq!(policy.effective("acme/a")?.0, json!({}));
        Ok(())
    }
}
