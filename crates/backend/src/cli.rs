// Vault-organization and task-routing entrypoints. Knowledge-base sync/reindex
// is owned by kb-engine (`kb sync`, `kb reindex`).

use std::sync::Arc;

use anyhow::Context;
use kb_storage::Embedder;
use pasta_common::vault::Vault;

pub async fn daily() -> anyhow::Result<()> {
    let embedder = Arc::new(Embedder::init(&pasta_common::config::get().embedding).await?);
    crate::vault_organize::generate_daily(&Vault::from_config(), embedder).await?;
    Ok(())
}

pub async fn route_tasks() -> anyhow::Result<()> {
    // Auto-create initiative files + subfolders from Roadmap/ if missing in the tasks folder
    let vault = Vault::from_config();
    let roadmap_dir = vault.roadmap();
    let tasks_dir = vault.tasks()?;

    if let Ok(entries) = std::fs::read_dir(&roadmap_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "md") {
                let stem = path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let tasks_initiative = tasks_dir.join(format!("{}.md", stem));
                let tasks_subfolder = tasks_dir.join(&stem);
                if !tasks_initiative.exists() {
                    let content = format!(
                        "---\nroadmap: \"[[Roadmap/{}]]\"\n---\n\n# {}\n",
                        stem, stem
                    );
                    std::fs::write(&tasks_initiative, content)
                        .with_context(|| format!("cannot create {}", tasks_initiative.display()))?;
                    eprintln!("  Created {}", tasks_initiative.display());
                }
                if !tasks_subfolder.exists() {
                    std::fs::create_dir_all(&tasks_subfolder)
                        .with_context(|| format!("cannot create {}", tasks_subfolder.display()))?;
                    eprintln!("  Created {}/", tasks_subfolder.display());
                }
            }
        }
    }

    // Run the sync routing logic
    let embedder = Arc::new(Embedder::init(&pasta_common::config::get().embedding).await?);
    crate::fetchers::vault_manager::route_new_tasks_semantic(&vault, embedder).await;
    eprintln!("  ✓ Route tasks complete");
    Ok(())
}

/// One-off Trello reconcile. Runs even when `[schedules.trello]` is disabled, as
/// long as `[trello] enabled = true` and credentials are present.
pub async fn sync_trello() -> anyhow::Result<()> {
    if !pasta_common::config::get().trello.enabled {
        eprintln!("  ! trello sync is disabled ([trello] enabled = false in ~/.pasta/config.toml)");
        return Ok(());
    }
    crate::trello::sync(&Vault::from_config()).await?;
    eprintln!("  ✓ Trello sync complete");
    Ok(())
}
