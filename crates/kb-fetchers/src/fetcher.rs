//! The interface every registered source implements.

use anyhow::Result;
use kb_core::{Record, SyncState};
use std::future::{ready, Future};
use std::pin::Pin;

/// The records a fetch produced, or the error that stopped it.
pub type FetchFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<Record>>> + Send + 'a>>;

/// One source's fetch.
///
/// Given its saved state, it returns the records to index and stages its cursor
/// changes in `state`. The caller commits those cursors only after the records
/// are saved, and drops them if the fetch fails.
pub trait Fetcher: Send + Sync {
    fn fetch<'a>(&'a self, state: &'a SyncState) -> FetchFuture<'a>;
}

/// Wrap a synchronous fetch as a [`FetchFuture`], for sources without I/O awaits.
#[must_use]
pub fn ready_fetch(result: Result<Vec<Record>>) -> FetchFuture<'static> {
    Box::pin(ready(result))
}
