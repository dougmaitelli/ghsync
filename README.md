<p align="center">
  <img src="assets/ghsync.png" width="192" height="192" alt="ghsync logo">
</p>

# ghsync

Capture a GitHub.com repository's settings as a versioned YAML policy. Audit other repositories against it, review field-level changes, and apply only the fields you chose to manage. No daemon, database, or local repository clones.

[![ghsync captures a policy from a reference repository, previews and applies changes to two targets, then checks for drift](./assets/demo.gif)](./assets/demo.gif)

## Installation

On macOS or Linux (glibc), install the latest stable release without Rust or `sudo`:

```sh
curl -fsSL https://raw.githubusercontent.com/dougmaitelli/ghsync/master/install.sh | bash
```

The installer downloads the binary for your platform into `~/.local/bin`. Add that directory to `PATH` if needed, then run `ghsync --version`. On Windows x86-64, download `ghsync-x86_64-windows.exe` from [GitHub Releases](https://github.com/dougmaitelli/ghsync/releases).

## Quick start

For authentication, `ghsync` checks `GH_TOKEN` first, then `GITHUB_TOKEN`. If neither is set to a nonblank value, it uses your GitHub CLI login (`gh auth token --hostname github.com`). Run `gh auth login` if you need to sign in.

In the directory where you want to keep your policy:

```sh
ghsync capture acme/reference          # creates ./ghsync.yaml, never overwrites
# Edit the captured standard, add targets and any exceptions.
ghsync validate                       # offline
ghsync plan                           # read-only fleet preview
ghsync apply acme/api                 # canary; all other targets excluded
ghsync apply                          # review direct changes, then any PR proposals
ghsync plan --check                   # audit convergence
```

Capture takes optional `--out PATH`; validate, plan and apply take optional `--file PATH`. The default is exactly `ghsync.yaml` in the working directory. With no repository arguments, `plan` and `apply` use the policy's targets. Explicit targets, as in `ghsync apply acme/api acme/sdk`, **replace** that list for the run. Exceptions still apply.

`apply` shows the direct changes first. After it applies and verifies them across the selected repositories, it lists any pull requests it needs to create, update, or close and asks for separate approval. Press Enter to leave the proposals untouched; this does not undo the direct changes. The final report links to each created or existing PR. Already-pending proposals are linked without prompting again.

For unattended runs, `apply --yes` authorizes **direct changes only**. Use `apply --yes --approve-prs` to authorize both phases. In a terminal, `--yes` still asks about PRs unless you also pass `--approve-prs`.

After a successful interactive `apply` with explicit repositories, ghsync offers to append any new names to the selected policy's `targets`. Press Enter to leave the file unchanged. `--yes` skips the save-targets prompt and never saves targets.

Terminal output highlights repository names, status labels, and old → new values. Redirected text is plain by default, and JSON is never colored. Set `NO_COLOR=1` to disable terminal colors.

## Policy example

```yaml
version: 1
standard:
  features:
    pullRequests: true
    pullRequestCreationPolicy: all
    issues: true
    projects: false
    wiki: false
    discussions: false
  labels:
    bug: {color: "d73a4a", description: "Something isn't working"}
    needs triage: {}
  merge:
    squash: true
    rebase: false
    mergeCommit: false
    deleteBranchAfterMerge: true
  branches:
    "@default":
      reviews:
        requiredApprovals: 1
        dismissStale: true
      requiredStatusChecks:
        strict: true
        contexts: [ci-result]
      allowForcePushes: false
      allowDeletions: false
  funding:
    file:
      github: [acme]
targets: [acme/api, acme/sdk, acme/legacy]
exceptions:
  acme/sdk:
    reason: Maintainers rebase backports.
    set:
      merge.rebase: true
  acme/legacy:
    reason: Release engineering maintains branch rules and sponsorship.
    ignore: [branches, funding]
```

- **Omit** a field to leave it unmanaged. Explicit `false` enforces off. Removing the `branches` or `funding` section does not delete anything. Unknown keys, duplicate YAML keys, nulls, and overlapping exception paths are errors.
- **`set`** replaces a value for one repository. **`ignore`** exempts a managed field or subtree. Each exception needs a reason. Repository matching is case-insensitive; selectors and setting names are case-sensitive. No globs or organization-wide discovery.
- **`labels`** ensures the named repository labels exist and are active. `{}` manages only presence: a new label gets neutral gray (`ededed`), and an existing label keeps its color. Optionally manage `color` (six hex digits, no `#`) or `description` (`""` clears it). Names match case-insensitively and cannot contain control characters. Capture warns and skips archived labels. An archived target label with a required name blocks apply; ghsync never unarchives, deletes, or assigns labels.
- **Label exceptions** use the paths shown in the preview. For example, `ignore: ['labels["release.color"]']` exempts the literal label `release.color`, while `ignore: ['labels["release"].color']` exempts only the color of `release`. Simple dotted paths such as `labels.bug` still work when unambiguous.
- **`@default`** follows the target's current default branch. Use a literal name to manage an existing named branch. `requiredStatusChecks.contexts` owns that list; supply actual check names for the target. Missing or incorrectly named checks can prevent merges. Review reductions before applying. Organization rulesets are not copied or modified.
- **`funding.file`** manages provider values in `.github/FUNDING.yml` via PRs. Use a single account or project for external platforms, up to four `custom` HTTP(S) URLs, and up to four developers plus one organization for `github`. Review and merge the proposal, then audit again. If someone edits a generated proposal, ghsync refuses to replace it. This does not configure a GitHub Sponsors account or guarantee the Sponsor button is enabled.

## Exit codes and recovery

`plan --check` returns **0** for compliance, **2** for drift or a pending PR, and **1** for a blocker or operational error. Declining the PR phase is not an apply failure; a subsequent `plan --check` still detects the drift. `--format json` on plan/apply produces one report on stdout, including `pull_request` URLs when available; diagnostics, previews, and prompts go to stderr.

A known blocker anywhere stops the batch before writes. A failure during apply stops subsequent writes; there is no cross-repository transaction or automatic rollback. Inspect the report (including unattempted repositories), resolve the blocker, and plan again. If rate limited, respect GitHub's retry/reset time before retrying. A non-mutating preview cannot prove every write permission or predict concurrent edits on GitHub.

For automated checks, see the [scheduled audit workflow](examples/scheduled-audit.yml).

## Development

Use [Conventional Commits](https://github.com/dougmaitelli/gh-actions#check-commits-and-pr-titles) for PR titles and direct commits to `master`. Mark breaking changes with `!` before the colon in the PR title.

Run `make hooks` to install or refresh the [shared Git hooks](https://github.com/dougmaitelli/gh-actions#install-local-hooks), including if you previously ran `./setup-hooks.sh`. Pushes also run `make fmt-check lint` to check Rust formatting and Clippy.

For manual releases, update `Cargo.toml` and `Cargo.lock` and push a matching `vMAJOR.MINOR.PATCH` tag. Automated patch builds use the tag version without changing `master`, so check the latest published tag before choosing a new version.

See the [monthly dependency release guide](https://github.com/dougmaitelli/gh-actions#schedule-monthly-patch-releases) for release criteria, previews, and recovery.
