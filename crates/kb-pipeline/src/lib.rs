pub mod chunk;
pub mod cross_dedupe;
pub mod dedupe;
pub mod discoveries;
pub mod enrich;
pub mod entity_manager;
pub mod extract;
pub mod filter;
pub mod normalize;
pub mod registry;
pub mod relation_extract;
pub mod summarize;

use anyhow::Result;
use kb_core::Record;
use tracing::info;

pub use relation_extract::relations_from_records;

/// Each pipeline stage processes a batch of records and returns the (possibly filtered/modified) batch.
pub trait PipelineStage: Send + Sync {
    fn name(&self) -> &str;
    /// Process a batch of records, returning the transformed batch.
    ///
    /// # Errors
    /// Returns error if the stage encounters an unrecoverable processing failure.
    fn process(&self, records: Vec<Record>) -> Result<Vec<Record>>;
}

/// Composes stages and runs them in order.
/// If a stage fails, it logs the error and passes records through unchanged.
pub struct Pipeline {
    stages: Vec<Box<dyn PipelineStage>>,
}

impl Pipeline {
    #[must_use]
    pub fn new(stages: Vec<Box<dyn PipelineStage>>) -> Self {
        Self { stages }
    }

    pub fn run(&self, records: Vec<Record>) -> Vec<Record> {
        let mut current = records;
        for stage in &self.stages {
            let before = current.len();
            let backup = current.clone();
            current = match stage.process(current) {
                Ok(result) => {
                    let after = result.len();
                    if before != after {
                        info!(stage = stage.name(), before, after, "pipeline stage");
                    }
                    result
                }
                Err(e) => {
                    tracing::warn!(stage = stage.name(), error = %e, "stage failed, passing records through unchanged");
                    backup
                }
            };
        }
        current
    }
}

/// Prepare one derived record per source record without filtering, merging, or
/// truncating source bodies. Raw evidence is persisted before this is called.
#[must_use]
pub fn prepare_evidence(
    records: Vec<Record>,
    vault_path: impl AsRef<std::path::Path>,
) -> Vec<Record> {
    let vault = pasta_common::vault::Vault::new(vault_path.as_ref());
    let registry = std::sync::Arc::new(registry::EntityRegistry::load(&vault));
    Pipeline::new(vec![
        Box::new(normalize::NormalizeStage::new(registry.clone())),
        Box::new(extract::ExtractStage::new()),
        Box::new(enrich::EnrichStage::new(registry)),
    ])
    .run(records)
}
