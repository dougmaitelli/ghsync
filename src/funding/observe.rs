use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::Value;

use crate::api::{seg, Api};

use super::file::File;
use super::{message, BRANCH, FILE, MARKER};

pub(super) fn text<'a>(v: &'a Value, path: &str) -> Result<&'a str> {
    v.pointer(path)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("missing GitHub field {path}"))
}

pub(super) fn oid<'a>(v: &'a Value, path: &str) -> Result<&'a str> {
    let sha = text(v, path)?;
    ensure!(
        matches!(sha.len(), 40 | 64) && sha.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid Git object ID at {path}"
    );
    Ok(sha)
}

pub(super) fn load_file(api: &Api, repo: &str, revision: Option<&str>) -> Result<Option<File>> {
    let mut path = format!("/repos/{repo}/contents/{FILE}");
    if let Some(revision) = revision {
        path.push_str("?ref=");
        path.push_str(&seg(revision));
    }
    let Some(mut data) = api.optional(&path)? else {
        return Ok(None);
    };
    ensure!(
        text(&data, "/type")? == "file" && text(&data, "/encoding")? == "base64",
        "unsupported {repo}/{FILE} (not a readable regular file)"
    );
    let Value::String(mut encoded) = data["content"].take() else {
        bail!("missing GitHub file content")
    };
    encoded.retain(|c| !c.is_ascii_whitespace());
    File::new(oid(&data, "/sha")?.to_owned(), STANDARD.decode(encoded)?)
        .map(Some)
        .with_context(|| format!("reading {repo}/{FILE}"))
}

pub(super) enum Source {
    Local(File),
    Inherited(File),
    Missing,
}

impl Source {
    pub fn file(&self) -> Option<&File> {
        match self {
            Self::Local(f) | Self::Inherited(f) => Some(f),
            Self::Missing => None,
        }
    }

    pub fn local_sha(&self) -> Option<&str> {
        match self {
            Self::Local(f) => Some(&f.sha),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Local(_) => "local file",
            Self::Inherited(_) => "inherited account default",
            Self::Missing => "no known funding file",
        }
    }
}

pub(super) fn source(api: &Api, repo: &str, base: &str, revision: Option<&str>) -> Result<Source> {
    if let Some(f) = load_file(api, repo, revision)? {
        return Ok(Source::Local(f));
    }
    // Contents permission failures can be disguised as 404s. For capture, which
    // reads the default branch implicitly, independently establish contents access.
    if revision.is_none() {
        ref_sha(api, repo, base)?
            .context("cannot verify local funding absence: default branch not readable")?;
    }
    let (owner, name) = repo.split_once('/').context("invalid repository")?;
    if !name.eq_ignore_ascii_case(".github") {
        let defaults = format!("{owner}/.github");
        if let Some(meta) = api.optional(&format!("/repos/{defaults}"))? {
            // Private/internal .github repositories do not supply community defaults.
            let public = match meta.get("visibility").and_then(Value::as_str) {
                Some("public") => true,
                Some("private" | "internal") => false,
                Some(_) => bail!("unrecognized visibility of account .github repository"),
                None => !meta["private"]
                    .as_bool()
                    .context("unknown visibility of account .github repository")?,
            };
            if public {
                if let Some(f) = load_file(api, &defaults, None)? {
                    return Ok(Source::Inherited(f));
                }
                ref_sha(api, &defaults, text(&meta, "/default_branch")?)?
                    .context("cannot verify funding absence in account's .github repository")?;
            }
        }
    }
    Ok(Source::Missing)
}

#[derive(Debug, PartialEq)]
pub(super) struct Pull {
    pub number: u64,
    pub head: String,
}

pub(super) fn number(pr: &Value) -> Result<u64> {
    pr["number"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("invalid funding PR number")
}

pub(super) fn open_pr(api: &Api, repo: &str, base: &str) -> Result<Option<Pull>> {
    let owner = repo.split_once('/').context("invalid repository")?.0;
    let head = seg(&format!("{owner}:{BRANCH}"));
    let prs = api.pages(&format!("/repos/{repo}/pulls?state=open&head={head}"))?;
    let mut found = None;
    for pr in prs {
        // A same-owner fork can have a branch with the same name. Never touch its PR.
        if !text(&pr, "/head/repo/full_name")?.eq_ignore_ascii_case(repo) {
            continue;
        }
        ensure!(
            text(&pr, "/head/ref")? == BRANCH
                && text(&pr, "/base/ref")? == base
                && text(&pr, "/base/repo/full_name")?.eq_ignore_ascii_case(repo)
                && pr["body"]
                    .as_str()
                    .is_some_and(|s| s.lines().any(|l| l == MARKER)),
            "unrelated pull request uses {BRANCH}; refusing to modify it"
        );
        ensure!(found.is_none(), "multiple open funding PRs use {BRANCH}");
        found = Some(Pull {
            number: number(&pr)?,
            head: oid(&pr, "/head/sha")?.to_owned(),
        });
    }
    Ok(found)
}

pub(super) fn ref_sha(api: &Api, repo: &str, branch: &str) -> Result<Option<String>> {
    let path = format!("/repos/{repo}/git/ref/heads/{}", seg(branch));
    api.optional(&path)?
        .map(|r| {
            ensure!(
                text(&r, "/ref")? == format!("refs/heads/{branch}")
                    && text(&r, "/object/type")? == "commit",
                "unexpected branch reference for {branch}"
            );
            Ok(oid(&r, "/object/sha")?.to_owned())
        })
        .transpose()
}

// Each generated commit has the default snapshot as its FIRST parent and changes
// exactly one file relative to that snapshot. A mere matching branch name or PR
// title is not ownership: refuse manual commits, renames, extra files, etc.
pub(super) fn owned_parent(commit: &Value) -> Result<&str> {
    ensure!(
        text(commit, "/commit/message")? == message(oid(commit, "/commit/tree/sha")?),
        "unrecognized or amended funding commit on {BRANCH}; refusing to modify the proposal"
    );
    let files = commit["files"]
        .as_array()
        .context("unknown funding commit files")?;
    ensure!(
        files.len() == 1
            && text(&files[0], "/filename")? == FILE
            && matches!(text(&files[0], "/status")?, "added" | "modified"),
        "{BRANCH} contains unrelated changes"
    );
    oid(commit, "/parents/0/sha")
}

// The Contents API may dereference symlinks. Inspect the immutable tree before
// preparing a write; never silently replace a symlink, submodule or directory.
pub(super) fn writable_tree(
    api: &Api,
    repo: &str,
    sha: &str,
    local_blob: Option<&str>,
) -> Result<(String, String)> {
    let root = format!("/repos/{repo}/git");
    let commit = api.get(&format!("{root}/commits/{sha}"))?;
    let tree = oid(&commit, "/tree/sha")?;
    let entry = |id: &str, name: &str| -> Result<Option<Value>> {
        let mut v = api.get(&format!("{root}/trees/{id}"))?;
        ensure!(v["truncated"] == false, "incomplete Git tree for {FILE}");
        let items = v["tree"].as_array_mut().context("missing Git tree")?;
        Ok(items
            .iter_mut()
            .find(|e| e["path"] == name)
            .map(Value::take))
    };
    if let Some(dir) = entry(tree, ".github")? {
        ensure!(
            dir["type"] == "tree" && dir["mode"] == "040000",
            ".github is not a directory"
        );
        if let Some(f) = entry(oid(&dir, "/sha")?, "FUNDING.yml")? {
            ensure!(
                f["type"] == "blob"
                    && local_blob == Some(oid(&f, "/sha")?)
                    && matches!(f["mode"].as_str(), Some("100644" | "100755")),
                "refusing to replace non-regular or unreadable {FILE}"
            );
            return Ok((tree.to_owned(), text(&f, "/mode")?.to_owned()));
        }
    }
    ensure!(local_blob.is_none(), "inconsistent Git tree for {FILE}");
    Ok((tree.to_owned(), "100644".into()))
}
