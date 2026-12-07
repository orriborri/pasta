mod mcp;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use clap::{Parser, Subcommand};
use pasta_assistant::{
    folder_mappings::{FileRequest, FolderRequest, Rclone},
    gmail_labels::{Gog, LabelContext, LabelRequest},
    jd_proposals::JdProposalRequest,
    Registry, Store, TaskEdit,
};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(about = "Durable capture and attention tools for an external assistant; JSON output")]
struct Cli {
    #[arg(long, default_value = "/data/assistant.sqlite")]
    database: PathBuf,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Serve tools over local MCP stdio for an authenticated assistant runtime.
    Mcp {
        #[arg(long)]
        registry: Option<PathBuf>,
        /// Opt in to Gmail label proposal/apply tools; approval stays CLI-only.
        #[arg(long)]
        gmail_label_actions: bool,
    },
    /// Capture UTF-8 evidence from stdin (does not create a task).
    Capture {
        #[arg(long)]
        source: String,
        #[arg(long)]
        source_id: String,
    },
    Evidence {
        id: String,
    },
    /// Add an explicitly requested commitment, linked to captured evidence.
    Task {
        #[arg(long)]
        request_key: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        evidence: String,
        #[arg(long)]
        jd_id: Option<String>,
        #[arg(long)]
        registry: Option<PathBuf>,
        #[arg(long)]
        due: Option<String>,
        #[arg(long, default_value_t = 1)]
        priority: u8,
    },
    /// Return open tasks in deterministic urgency order; no model call.
    Next {
        #[arg(long, default_value_t = 5)]
        limit: usize,
        #[arg(long)]
        at: Option<DateTime<Utc>>,
    },
    /// Read a full desired `TaskEdit` JSON object from stdin.
    Edit,
    Get {
        id: i64,
    },
    Backup {
        destination: PathBuf,
    },
    Done {
        id: i64,
    },
    Labels {
        #[command(subcommand)]
        command: LabelCommand,
    },
    /// Cloud folder listings and reviewed folder-to-JD ID mappings.
    Folders {
        #[command(subcommand)]
        command: FolderCommand,
    },
    /// File-by-file filing proposals for files no whole-folder mapping covers.
    Files {
        #[command(subcommand)]
        command: FileCommand,
    },
    /// Proposed JD IDs for the `JDex` registry. Proposing is open to agents; approval is not.
    Registry {
        #[command(subcommand)]
        command: RegistryCommand,
    },
    RegistryCheck {
        path: PathBuf,
    },
}
#[derive(Subcommand)]
enum RegistryCommand {
    /// Propose a `JdProposalRequest` JSON from stdin; the registry file is not changed.
    Propose {
        #[arg(long)]
        registry: PathBuf,
    },
    /// Operator approval of the exact reviewed digest. Writes the registry, keeping a backup of the previous version. Not exposed through MCP.
    Approve {
        id: String,
        #[arg(long)]
        digest: String,
        #[arg(long)]
        registry: PathBuf,
    },
    /// Reject a pending proposal; the ID never enters the registry.
    Reject {
        id: String,
    },
    Show {
        id: String,
    },
    List {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}
#[derive(Subcommand)]
enum FolderCommand {
    /// Record the folder tree and files of an rclone remote (`rclone lsjson -R`).
    Scan {
        #[arg(long)]
        remote: String,
    },
    /// Folder paths from the latest scan of a remote.
    Tree {
        #[arg(long)]
        remote: String,
    },
    /// Preview a `FolderRequest` JSON from stdin; no provider writes.
    Preview {
        #[arg(long)]
        registry: PathBuf,
    },
    /// Operator approval of the exact reviewed digest (not exposed through MCP).
    Approve {
        id: String,
        #[arg(long)]
        digest: String,
    },
    Reject {
        id: String,
    },
    Show {
        id: String,
    },
    List {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Print a shell script with `rclone copy` and `rclone check` for each approved
    /// mapping. Runs nothing. Remotes in `--drive-remote` get `--download` on checks.
    Plan {
        #[arg(long)]
        nas_root: PathBuf,
        #[arg(long = "drive-remote")]
        drive_remotes: Vec<String>,
    },
    /// Record whether an `rclone check` log for an approved mapping passed.
    Verify {
        id: String,
        #[arg(long)]
        log: PathBuf,
    },
}
#[derive(Subcommand)]
enum FileCommand {
    /// Preview a `FileRequest` JSON from stdin; no provider writes.
    Preview {
        #[arg(long)]
        registry: PathBuf,
    },
    /// Operator approval of the exact reviewed digest (not exposed through MCP).
    Approve {
        id: String,
        #[arg(long)]
        digest: String,
    },
    Reject {
        id: String,
    },
    Show {
        id: String,
    },
    List {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}
#[derive(Subcommand)]
enum LabelCommand {
    /// Batch backfill over retained mail with no `JDex/` label or pending action. Without
    /// `--batch`, starts a batch of candidates for an agent to classify. With `--batch`,
    /// reads a JSON array of `LabelRequest` from stdin and previews each as a proposal in
    /// that batch; unclassified candidates get no label and are listed for review.
    Backfill {
        #[arg(long, default_value = "2y")]
        since: String,
        #[arg(long, default_value_t = 20)]
        batch_size: usize,
        #[arg(long)]
        evidence_dir: PathBuf,
        #[arg(long, requires = "registry")]
        batch: Option<String>,
        #[arg(long)]
        registry: Option<PathBuf>,
    },
    /// Operator approval of a reviewed batch's exact batch digest (not exposed through MCP).
    /// Approves every open proposal; each action still checks its own digest.
    ApproveBatch {
        id: String,
        #[arg(long)]
        digest: String,
    },
    /// Preview a `LabelRequest` JSON from stdin; no Gmail writes.
    Preview {
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        evidence_dir: PathBuf,
    },
    /// Operator approval of the exact reviewed digest (not exposed through MCP).
    Approve {
        id: String,
        #[arg(long)]
        digest: String,
    },
    /// Execute an already-approved exact delta and verify the result.
    Apply {
        id: String,
        #[arg(long)]
        registry: PathBuf,
        #[arg(long)]
        evidence_dir: PathBuf,
    },
    /// Read-only reconciliation; never retries a provider mutation.
    Reconcile {
        id: String,
    },
    Show {
        id: String,
    },
    Reject {
        id: String,
    },
    List {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}
/// Whether a command only reads the store. Every command and subcommand is listed, so a new
/// one has to choose a side here. A read-only store refuses writes, so a wrong answer fails
/// loudly instead of writing.
const fn reads_only(command: &Command) -> bool {
    match command {
        Command::Mcp { .. }
        | Command::RegistryCheck { .. }
        | Command::Capture { .. }
        | Command::Task { .. }
        | Command::Edit
        | Command::Done { .. } => false,
        Command::Evidence { .. }
        | Command::Next { .. }
        | Command::Get { .. }
        | Command::Backup { .. } => true,
        Command::Labels { command } => match command {
            LabelCommand::List { .. } | LabelCommand::Show { .. } => true,
            LabelCommand::Backfill { .. }
            | LabelCommand::ApproveBatch { .. }
            | LabelCommand::Preview { .. }
            | LabelCommand::Approve { .. }
            | LabelCommand::Apply { .. }
            | LabelCommand::Reconcile { .. }
            | LabelCommand::Reject { .. } => false,
        },
        Command::Folders { command } => match command {
            FolderCommand::Tree { .. }
            | FolderCommand::Show { .. }
            | FolderCommand::List { .. }
            | FolderCommand::Plan { .. } => true,
            FolderCommand::Scan { .. }
            | FolderCommand::Preview { .. }
            | FolderCommand::Approve { .. }
            | FolderCommand::Reject { .. }
            | FolderCommand::Verify { .. } => false,
        },
        Command::Files { command } => match command {
            FileCommand::Show { .. } | FileCommand::List { .. } => true,
            FileCommand::Preview { .. }
            | FileCommand::Approve { .. }
            | FileCommand::Reject { .. } => false,
        },
        Command::Registry { command } => match command {
            RegistryCommand::Show { .. } | RegistryCommand::List { .. } => true,
            RegistryCommand::Propose { .. }
            | RegistryCommand::Approve { .. }
            | RegistryCommand::Reject { .. } => false,
        },
    }
}
/// The store a command needs: read-only for commands that `reads_only` names.
fn open_store(database: &Path, command: &Command) -> Result<Store> {
    if reads_only(command) {
        Store::open_read_only(database)
    } else {
        Store::open(database)
    }
}
async fn folder_command(store: &mut Store, command: FolderCommand) -> Result<serde_json::Value> {
    Ok(match command {
        FolderCommand::Scan { remote } => {
            serde_json::to_value(store.scan_folders(&remote, &Rclone::default()).await?)?
        }
        FolderCommand::Tree { remote } => {
            serde_json::json!({"remote":remote,"folders":store.folder_tree(&remote)?})
        }
        FolderCommand::Preview { registry } => {
            let mut input = String::new();
            std::io::stdin()
                .take(1024 * 1024 + 1)
                .read_to_string(&mut input)?;
            if input.len() > 1024 * 1024 {
                bail!("folder mapping request exceeds 1 MiB");
            }
            let request: FolderRequest = serde_json::from_str(&input)?;
            serde_json::to_value(store.preview_folder_mapping(&registry, &request)?)?
        }
        FolderCommand::Approve { id, digest } => {
            serde_json::to_value(store.approve_folder_mapping(&id, &digest)?)?
        }
        FolderCommand::Reject { id } => serde_json::to_value(store.reject_folder_mapping(&id)?)?,
        FolderCommand::Show { id } => serde_json::to_value(store.folder_mapping(&id)?)?,
        FolderCommand::List { limit } => serde_json::to_value(store.folder_mappings(limit)?)?,
        FolderCommand::Verify { id, log } => {
            serde_json::to_value(store.verify_folder_mapping(&id, &log)?)?
        }
        FolderCommand::Plan { .. } => unreachable!("main prints the plan script itself"),
    })
}
fn file_command(store: &mut Store, command: FileCommand) -> Result<serde_json::Value> {
    Ok(match command {
        FileCommand::Preview { registry } => {
            let mut input = String::new();
            std::io::stdin()
                .take(1024 * 1024 + 1)
                .read_to_string(&mut input)?;
            if input.len() > 1024 * 1024 {
                bail!("file proposal request exceeds 1 MiB");
            }
            let request: FileRequest = serde_json::from_str(&input)?;
            serde_json::to_value(store.preview_file_proposal(&registry, &request)?)?
        }
        FileCommand::Approve { id, digest } => {
            serde_json::to_value(store.approve_file_proposal(&id, &digest)?)?
        }
        FileCommand::Reject { id } => serde_json::to_value(store.reject_file_proposal(&id)?)?,
        FileCommand::Show { id } => serde_json::to_value(store.file_proposal(&id)?)?,
        FileCommand::List { limit } => serde_json::to_value(store.file_proposals(limit)?)?,
    })
}
fn registry_command(store: &mut Store, command: RegistryCommand) -> Result<serde_json::Value> {
    Ok(match command {
        RegistryCommand::Propose { registry } => {
            let mut input = String::new();
            std::io::stdin()
                .take(1024 * 1024 + 1)
                .read_to_string(&mut input)?;
            if input.len() > 1024 * 1024 {
                bail!("JD ID proposal exceeds 1 MiB");
            }
            let request: JdProposalRequest = serde_json::from_str(&input)?;
            serde_json::to_value(store.propose_jd_id(&registry, &request)?)?
        }
        RegistryCommand::Approve {
            id,
            digest,
            registry,
        } => serde_json::to_value(store.approve_jd_proposal(&id, &digest, &registry)?)?,
        RegistryCommand::Reject { id } => serde_json::to_value(store.reject_jd_proposal(&id)?)?,
        RegistryCommand::Show { id } => serde_json::to_value(store.jd_proposal(&id)?)?,
        RegistryCommand::List { limit } => serde_json::to_value(store.jd_proposals(limit)?)?,
    })
}
async fn batch_label_command(
    store: &mut Store,
    command: LabelCommand,
) -> Result<serde_json::Value> {
    Ok(match command {
        LabelCommand::Backfill {
            since,
            batch_size,
            evidence_dir,
            batch,
            registry,
        } => match batch {
            None => {
                let batch = store
                    .backfill_gmail_labels(&evidence_dir, &since, batch_size, &Gog::default())
                    .await?;
                if !batch.skipped.is_empty() {
                    eprintln!(
                        "warning: {} retained message(s) skipped and left unlabelled; see `skipped` for each reason",
                        batch.skipped.len()
                    );
                }
                serde_json::to_value(batch)?
            }
            Some(id) => {
                let registry = registry.context("--batch requires --registry")?;
                let mut input = String::new();
                std::io::stdin()
                    .take(1024 * 1024 + 1)
                    .read_to_string(&mut input)?;
                if input.len() > 1024 * 1024 {
                    bail!("classification batch exceeds 1 MiB");
                }
                let requests: Vec<LabelRequest> = serde_json::from_str(&input)?;
                serde_json::to_value(
                    store
                        .attach_gmail_label_proposals(
                            &id,
                            &LabelContext {
                                registry,
                                evidence_dir,
                            },
                            &requests,
                            &Gog::default(),
                        )
                        .await?,
                )?
            }
        },
        LabelCommand::ApproveBatch { id, digest } => {
            serde_json::to_value(store.approve_gmail_label_batch(&id, &digest)?)?
        }
        _ => unreachable!("dispatched by label_command"),
    })
}
async fn label_command(store: &mut Store, command: LabelCommand) -> Result<serde_json::Value> {
    if let LabelCommand::List { limit } = &command {
        return Ok(serde_json::to_value(store.gmail_label_actions(*limit)?)?);
    }
    if matches!(
        command,
        LabelCommand::Backfill { .. } | LabelCommand::ApproveBatch { .. }
    ) {
        return batch_label_command(store, command).await;
    }
    let provider = Gog::default();
    let action = match command {
        LabelCommand::Preview {
            registry,
            evidence_dir,
        } => {
            let mut input = String::new();
            std::io::stdin()
                .take(1024 * 1024 + 1)
                .read_to_string(&mut input)?;
            if input.len() > 1024 * 1024 {
                bail!("classification request exceeds 1 MiB");
            }
            let request: LabelRequest = serde_json::from_str(&input)?;
            store
                .preview_gmail_label(
                    &LabelContext {
                        registry,
                        evidence_dir,
                    },
                    &request,
                    &provider,
                )
                .await?
        }
        LabelCommand::Approve { id, digest } => store.approve_gmail_label(&id, &digest)?,
        LabelCommand::Apply {
            id,
            registry,
            evidence_dir,
        } => {
            store
                .apply_gmail_label(
                    &LabelContext {
                        registry,
                        evidence_dir,
                    },
                    &id,
                    &provider,
                )
                .await?
        }
        LabelCommand::Reconcile { id } => store.reconcile_gmail_label(&id, &provider).await?,
        LabelCommand::Show { id } => store.gmail_label_action(&id)?,
        LabelCommand::Reject { id } => store.reject_gmail_label(&id)?,
        LabelCommand::List { .. }
        | LabelCommand::Backfill { .. }
        | LabelCommand::ApproveBatch { .. } => unreachable!(),
    };
    Ok(serde_json::to_value(action)?)
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Command::RegistryCheck { path } = &cli.command {
        let registry = Registry::load(path)?;
        println!(
            "{}",
            serde_json::json!({"valid":true,"entries":registry.entries.len()})
        );
        return Ok(());
    }
    if let Command::Mcp {
        registry,
        gmail_label_actions,
    } = &cli.command
    {
        return mcp::run(cli.database, registry.clone(), *gmail_label_actions).await;
    }
    if let Command::Folders {
        command: FolderCommand::Plan {
            nas_root,
            drive_remotes,
        },
    } = &cli.command
    {
        let store = Store::open_read_only(&cli.database)?;
        print!(
            "{}",
            store.folder_migration_plan(nas_root, drive_remotes, &Rclone::default())?
        );
        return Ok(());
    }
    let mut store = open_store(&cli.database, &cli.command)?;
    let result = match cli.command {
        Command::Labels { command } => label_command(&mut store, command).await?,
        Command::Folders { command } => folder_command(&mut store, command).await?,
        Command::Files { command } => file_command(&mut store, command)?,
        Command::Registry { command } => registry_command(&mut store, command)?,
        Command::Capture { source, source_id } => {
            let mut text = String::new();
            std::io::stdin()
                .take(10 * 1024 * 1024 + 1)
                .read_to_string(&mut text)?;
            if text.len() > 10 * 1024 * 1024 {
                bail!("capture exceeds 10 MiB");
            }
            let id = store.capture(&source, &source_id, &text)?;
            serde_json::json!({"evidence_id":id,"pasta_record_id":format!("vault-assistant-{id}"),"retained":true,"indexing":"not_verified"})
        }
        Command::Evidence { id } => store.evidence(&id)?,
        Command::Task {
            request_key,
            title,
            evidence,
            jd_id,
            registry,
            due,
            priority,
        } => {
            if let Some(id) = &jd_id {
                let path = registry
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("--jd-id requires --registry"))?;
                store.require_task_jd(&Registry::load(path)?, id)?;
            }
            serde_json::to_value(store.add_task(
                &request_key,
                &title,
                &evidence,
                jd_id.as_deref(),
                due.as_deref(),
                priority,
            )?)?
        }
        Command::Next { limit, at } => store.recommendations(at.unwrap_or_else(Utc::now), limit)?,
        Command::Edit => {
            let mut text = String::new();
            std::io::stdin()
                .take(1024 * 1024 + 1)
                .read_to_string(&mut text)?;
            if text.len() > 1024 * 1024 {
                bail!("edit exceeds 1 MiB");
            }
            let edit: TaskEdit = serde_json::from_str(&text)?;
            serde_json::to_value(store.edit_task(&edit)?)?
        }
        Command::Get { id } => serde_json::to_value(store.task(id)?)?,
        Command::Backup { destination } => {
            store.backup(&destination)?;
            serde_json::json!({"backup":destination})
        }
        Command::Done { id } => {
            store.done(id)?;
            serde_json::json!({"id":id,"status":"done"})
        }
        Command::RegistryCheck { .. } | Command::Mcp { .. } => unreachable!(),
    };
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}
