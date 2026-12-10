//! `vault`: deterministic orchestration for an LLM-maintained, Pasta-backed wiki.
//!
//! A drop-in replacement for `llm-wiki/vault.py`: same subcommands, flags,
//! JSON output and exit codes (0 ok, 2 refusal / I/O / bad JSON / invalid
//! patch, 1 structurally malformed input). Plans, patches and state files are
//! interchangeable between the two implementations.

mod error;
mod fsio;
mod markdown;
mod pyjson;
mod wiki;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};
use serde_json::json;

use crate::error::Result;
use crate::fsio::{read_json, resolve, write_json};

#[derive(Parser)]
#[command(
    name = "vault",
    about = "Deterministic orchestration for an LLM-maintained Pasta-backed wiki"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Initialize a wiki root and cursor state
    Init {
        #[arg(long)]
        wiki: PathBuf,
        #[arg(
            long,
            help = "private JDex registry; routing requires approved state and publication_enabled"
        )]
        registry: PathBuf,
    },
    /// Print the current opaque Pasta change cursor
    Cursor {
        #[arg(long)]
        wiki: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Turn a Pasta change page into deterministic LLM jobs
    Plan {
        #[arg(long)]
        wiki: PathBuf,
        /// JSON from Pasta `get_changes` / `kb changes`; use - for stdin
        #[arg(long)]
        changes: PathBuf,
        #[arg(long, default_value = "-")]
        out: PathBuf,
    },
    /// Validate a model-produced patch against its job and evidence boundary
    Validate {
        #[arg(long)]
        wiki: PathBuf,
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        patch: PathBuf,
    },
    /// Atomically apply a validated patch
    Apply {
        #[arg(long)]
        wiki: PathBuf,
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        patch: PathBuf,
    },
    /// Advance durable cursor after a completed change page
    Advance {
        #[arg(long)]
        wiki: PathBuf,
        #[arg(long)]
        changes: PathBuf,
        #[arg(long)]
        plan: PathBuf,
    },
    /// Complete a job without a page change, with an explicit reason
    Skip {
        #[arg(long)]
        wiki: PathBuf,
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        job_id: String,
        #[arg(long)]
        reason: String,
    },
    /// Emit deterministic wiki hygiene/evidence-reference report
    Audit {
        #[arg(long)]
        wiki: PathBuf,
        #[arg(long, default_value = "-")]
        out: PathBuf,
    },
}

fn run(command: Command) -> Result<u8> {
    match command {
        Command::Init { wiki, registry } => {
            write_json(&wiki::init(&wiki, &registry)?, None)?;
        }
        Command::Cursor { wiki, json } => {
            let state = wiki::load_state(&resolve(&wiki)?)?;
            let cursor = state.get("cursor").cloned().unwrap_or_default();
            if json {
                write_json(&json!({ "cursor": cursor }), None)?;
            } else if pyjson::truthy(&cursor) {
                println!("{}", pyjson::str_of(&cursor));
            }
        }
        Command::Plan { wiki, changes, out } => {
            let plan = wiki::build_plan(&resolve(&wiki)?, &read_json(&changes)?)?;
            write_json(&plan, Some(&out))?;
        }
        Command::Validate { wiki, plan, patch } => {
            let errors =
                wiki::validate_patch(&resolve(&wiki)?, &read_json(&plan)?, &read_json(&patch)?)?;
            write_json(
                &json!({ "valid": errors.is_empty(), "errors": errors }),
                None,
            )?;
            if !errors.is_empty() {
                return Ok(2);
            }
        }
        Command::Apply { wiki, plan, patch } => {
            let page =
                wiki::apply_patch(&resolve(&wiki)?, &read_json(&plan)?, &read_json(&patch)?)?;
            write_json(&json!({ "applied": page }), None)?;
        }
        Command::Advance {
            wiki,
            changes,
            plan,
        } => {
            let cursor =
                wiki::advance(&resolve(&wiki)?, &read_json(&plan)?, &read_json(&changes)?)?;
            write_json(&json!({ "cursor": cursor }), None)?;
        }
        Command::Skip {
            wiki,
            plan,
            job_id,
            reason,
        } => {
            wiki::skip_job(&resolve(&wiki)?, &read_json(&plan)?, &job_id, &reason)?;
            write_json(&json!({ "skipped": job_id }), None)?;
        }
        Command::Audit { wiki, out } => {
            write_json(&wiki::audit(&resolve(&wiki)?)?, Some(Path::new(&out)))?;
        }
    }
    Ok(0)
}

fn main() -> ExitCode {
    let Some(command) = Cli::parse().command else {
        let _ = Cli::command().print_help();
        return ExitCode::SUCCESS;
    };
    match run(command) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("wiki-toolkit: {error}");
            ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(2))
        }
    }
}
