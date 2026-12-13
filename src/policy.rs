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

fn schema(path: &[&str], v: &Value) -> Result<()> {
    let name = || path.join(".");
    let keys: &[&str] = match path {
        [] => &["features", "merge", "branches", "funding"],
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
    ensure!(
        !METHODS.iter().all(|k| v["merge"][*k] == false),
        "at least one merge method must be enabled"
    );
    Ok(())
}

// Sections and leaves use dotted paths. Branch selectors are literal names,
// not dotted object hierarchies. Prefer an existing selector (longest first).
fn field_path(raw: &str, standard: &Value) -> Result<Path> {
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
                if let Some(v) = m.get("set") {
                    for (raw, value) in object(v, "set")? {
                        let path = field_path(raw, standard)?;
                        // Validate an isolated patch before inserting it into a real tree.
                        let mut patch = json!({});
                        put(&mut patch, &path, value.clone());
                        schema(&[], &patch)
                            .with_context(|| format!("invalid set {raw} for {repo}"))?;
                        ex.set.push((path, value.clone()));
                    }
                }
                if let Some(v) = m.get("ignore") {
                    for raw in strings(v, "ignore")? {
                        let path = field_path(raw, standard)?;
                        ensure!(
                            get(standard, &path).is_some(),
                            "ignored path {raw} not managed in standard"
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
                        pair[0].join("."),
                        pair[1].join(".")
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
                        p.join("."),
                        Value::Null,
                        get(&v, p).cloned().unwrap_or_default(),
                        Status::Exempt,
                    )
                    .note(&ex.reason),
                );
                remove(&mut v, p);
            }
        }
        prune(&mut v);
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
    fn ignoring_last_provider_unmanages_funding() -> Result<()> {
        let policy = parse(
            "{funding: {file: {github: [acme]}}}",
            "exceptions:\n  acme/a: {reason: Team owned, ignore: [funding.file.github]}",
        )?;
        assert_eq!(policy.effective("acme/a")?.0, json!({}));
        Ok(())
    }
}
