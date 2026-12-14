mod api;
mod branches;
mod engine;
mod funding;
mod labels;
mod persist;
mod policy;
mod report;
mod settings;
mod style;
#[cfg(test)]
mod test_support;

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use engine::{Fleet, Target};
use policy::Policy;
use report::Status;
use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

const DEFAULT_FILE: &str = "ghsync.yaml";

#[derive(Parser)]
#[command(
    version,
    about = "Capture, audit, and apply GitHub repository standards"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Capture portable settings; never overwrite an existing file.
    Capture {
        repo: String,
        #[arg(long, default_value = DEFAULT_FILE)]
        out: PathBuf,
    },
    /// Validate the policy and exceptions offline.
    Validate {
        #[arg(long, default_value = DEFAULT_FILE)]
        file: PathBuf,
    },
    /// Show differences, pending pull requests, and blockers; never write.
    Plan {
        #[command(flatten)]
        targets: Selection,
        /// Exit 2 for drift or pending PRs, 1 for blockers.
        #[arg(long)]
        check: bool,
    },
    /// Apply and verify direct changes, then offer pull request changes separately.
    Apply {
        #[command(flatten)]
        targets: Selection,
        /// Approve direct changes without prompting (required in CI).
        #[arg(long)]
        yes: bool,
        /// Approve creating, updating, or closing the listed tool-managed pull requests.
        #[arg(long)]
        approve_prs: bool,
    },
}

#[derive(Args)]
struct Selection {
    #[arg(long, default_value = DEFAULT_FILE)]
    file: PathBuf,
    /// Repositories to target instead of the policy's target list.
    #[arg(value_name = "OWNER/REPO")]
    repos: Vec<String>,
    #[arg(long, value_enum, default_value = "text")]
    format: Format,
}

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum Format {
    Text,
    Json,
}

fn load(file: &Path) -> Result<(String, Policy)> {
    let s = fs::read_to_string(file).with_context(|| {
        format!(
            "read {} (run `ghsync capture OWNER/REPO` or pass --file PATH)",
            file.display()
        )
    })?;
    let policy = Policy::parse(&s).with_context(|| format!("invalid policy {}", file.display()))?;
    Ok((s, policy))
}

fn confirm(question: &str) -> Result<bool> {
    anstream::eprint!(
        "{question} {prompt}[y/N]{prompt:#} ",
        prompt = style::PROMPT
    );
    io::stderr().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(matches!(
        input.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn run(
    cli: Cli,
    connect: impl FnOnce() -> Result<api::Api>,
    interactive: bool,
    mut ask: impl FnMut(&str) -> Result<bool>,
) -> Result<u8> {
    let (selection, approval, check) = match cli.command {
        Command::Validate { file } => {
            load(&file)?;
            anstream::println!(
                "{ok}Valid policy:{ok:#} {}",
                file.display(),
                ok = style::SUCCESS
            );
            return Ok(0);
        }
        Command::Capture { repo, out } => {
            policy::validate_repo(&repo)?;
            ensure!(
                !out.try_exists()?,
                "{} already exists; choose another --out",
                out.display()
            );
            let (yaml, warnings) = engine::capture(&connect()?, &repo)?;
            let dir = out
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            temp.write_all(yaml.as_bytes())?;
            temp.persist_noclobber(&out)
                .with_context(|| format!("create {} without overwriting", out.display()))?;
            for w in warnings {
                anstream::eprintln!("{warn}{repo}:{warn:#} {w}", warn = style::WARNING);
            }
            anstream::println!(
                "{ok}Captured{ok:#} {repo} to {}",
                out.display(),
                ok = style::SUCCESS
            );
            return Ok(0);
        }
        Command::Plan { targets, check } => (targets, None, check),
        Command::Apply {
            targets,
            yes,
            approve_prs,
        } => (targets, Some((yes, approve_prs)), false),
    };
    let (original, policy) = load(&selection.file)?;
    let targets = Target::resolve(&policy, &selection.repos)?;
    let api = connect()?;
    let mut fleet = Fleet::plan(&api, &targets);
    let json = selection.format == Format::Json;
    if let Some((yes, approve_prs)) = approval {
        ensure!(
            yes || interactive || fleet.has(Status::Blocked),
            "noninteractive apply requires --yes"
        );
        let direct = fleet.direct_previews().next().is_some();
        if !fleet.has(Status::Blocked) && direct {
            for (repo, rows) in fleet.direct_previews() {
                report::print_repo(anstream::stderr().lock(), repo, None, rows)?;
            }
            if !yes && !ask("Apply these direct changes?")? {
                bail!("cancelled; no changes made");
            }
        }
        fleet.apply_direct(&api, &targets);
        if !fleet.has(Status::Blocked) && fleet.proposals().next().is_some() {
            if direct {
                anstream::eprintln!("Direct changes verified.");
            }
            anstream::eprintln!("Pull request changes:");
            for (repo, action, rows) in fleet.proposals() {
                report::print_repo(anstream::stderr().lock(), repo, Some(action), rows)?;
            }
            if approve_prs
                || (interactive && ask("Proceed with the pull request changes listed above?")?)
            {
                fleet.apply_proposals(&api, &targets);
            } else {
                anstream::eprintln!("Pull request changes deferred; no PR writes made.");
            }
        }
    }
    report::print(fleet.reports(), json)?;
    if matches!(approval, Some((false, _))) && interactive && !fleet.has(Status::Blocked) {
        let additions = policy.new_targets(&selection.repos);
        if !additions.is_empty()
            && ask(&format!(
                "Add {} to the saved targets in {}?",
                additions.join(", "),
                selection.file.display()
            ))?
        {
            persist::append(&selection.file, &original, &additions).with_context(|| {
                format!(
                    "apply completed, but could not save targets to {}",
                    selection.file.display()
                )
            })?;
            anstream::eprintln!(
                "{ok}Saved targets{ok:#} to {}",
                selection.file.display(),
                ok = style::SUCCESS
            );
        }
    }
    Ok(if fleet.has(Status::Blocked) {
        1
    } else if check && (fleet.has(Status::Change) || fleet.has(Status::Pending)) {
        2
    } else {
        0
    })
}

fn main() -> ExitCode {
    match run(
        Cli::parse(),
        api::Api::github,
        io::stdin().is_terminal(),
        confirm,
    ) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            anstream::eprintln!("{error}ghsync:{error:#} {e:#}", error = style::ERROR);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod workflow_tests;
