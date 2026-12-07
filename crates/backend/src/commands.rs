use pasta_common::ipc::{Command, Event};

use crate::state::{AppState, EventTx};
use crate::util::log;
use crate::{fetch_cycle, server};

// One arm per Command variant; splitting the match is out of scope here.
#[allow(clippy::too_many_lines)]
pub async fn handle(cmd: Command, state: &AppState, tx: &EventTx) {
    match cmd {
        Command::Sync => {
            let snapshot = server::build_state_snapshot(state).await;
            let _ = tx.send(snapshot);
        }
        Command::RerunNative { name } => {
            let mut sched = state.scheduler.lock().await;
            if sched.running_native.contains(&name) {
                let _ = tx.send(Event::Flash {
                    message: format!("{name} already running"),
                });
            } else {
                // Reset timer so next tick fires it
                sched.last_run.remove(&name);
                // For fetch-group members, also reset the group
                if pasta_common::data::FETCH_GROUP_NAMES.contains(&name.as_str()) {
                    sched.last_run.remove("fetch-cycle");
                }
                drop(sched);
                let _ = tx.send(Event::Flash {
                    message: format!("↻ {name} triggered"),
                });
            }
        }
        Command::ForceFetch => {
            let st = state.clone();
            let tx_clone = tx.clone();
            let should_run = {
                let mut sched = st.scheduler.lock().await;
                if sched.running_native.contains("fetch-cycle") {
                    let _ = tx_clone.send(Event::Flash {
                        message: "fetch-cycle already running".to_string(),
                    });
                    false
                } else {
                    sched.running_native.insert("fetch-cycle".to_string());
                    true
                }
            };
            if !should_run {
                return;
            }
            log("native-fetchers", "force fetch triggered");
            tokio::spawn(async move {
                let event_tx = {
                    let conn = st.connection.lock().await;
                    conn.event_tx.clone()
                };
                fetch_cycle::run(event_tx, st.embedder.clone()).await;
                {
                    let mut sched = st.scheduler.lock().await;
                    sched.running_native.remove("fetch-cycle");
                }
            });
        }
        Command::Backfill => {
            let tx2 = tx.clone();
            let embedder = state.embedder.clone();
            log("kb-sync", "manual sync triggered");
            tokio::spawn(async move {
                let sources = kb_sync::default_sources();
                match kb_sync::run(&sources, embedder).await {
                    Ok(n) => {
                        let _ = tx2.send(Event::Flash {
                            message: format!("kb sync complete: {n} records"),
                        });
                    }
                    Err(e) => {
                        let _ = tx2.send(Event::Flash {
                            message: format!("kb sync failed: {e}"),
                        });
                    }
                }
            });
        }
        Command::Search {
            query,
            source,
            participant,
            after,
            limit,
        } => {
            let tx2 = tx.clone();
            let embedder = state.embedder.clone();
            tokio::spawn(async move {
                let lim = limit.unwrap_or(10);
                match crate::kb_search::search(
                    embedder,
                    &query,
                    source.as_deref(),
                    participant.as_deref(),
                    after.as_deref(),
                    lim,
                )
                .await
                {
                    Ok(search) => {
                        let _ = tx2.send(Event::SearchResults {
                            results: search.results,
                        });
                        if let Some(reason) = search.degraded {
                            let _ = tx2.send(Event::Flash { message: reason });
                        }
                    }
                    Err(e) => {
                        let _ = tx2.send(Event::Flash {
                            message: format!("Search error: {e}"),
                        });
                    }
                }
            });
        }
    }
}
