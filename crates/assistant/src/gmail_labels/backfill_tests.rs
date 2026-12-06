use super::*;
use chrono::{Duration, Months};
use serde_json::json;
use std::{collections::BTreeMap, sync::Mutex};

const ACCOUNT: &str = "owner@example.com";

/// One provider write: message ID, labels added, labels removed.
type ModifyCall = (String, Vec<String>, Vec<String>);

/// Fake mailbox: live message state plus every write it received.
struct FakeGmail {
    messages: Mutex<BTreeMap<String, Snapshot>>,
    modifies: Mutex<Vec<ModifyCall>>,
}
impl Provider for FakeGmail {
    fn snapshot(&self, _: &str, message: &str) -> impl Future<Output = Result<Snapshot>> + Send {
        let result = self
            .messages
            .lock()
            .unwrap()
            .get(message)
            .cloned()
            .context("unknown fake message");
        std::future::ready(result)
    }
    fn modify(
        &self,
        _: &str,
        message: &str,
        add: &[String],
        remove: &[String],
    ) -> impl Future<Output = Result<()>> + Send {
        self.modifies
            .lock()
            .unwrap()
            .push((message.into(), add.to_vec(), remove.to_vec()));
        if let Some(snapshot) = self.messages.lock().unwrap().get_mut(message) {
            snapshot.label_ids.retain(|id| !remove.contains(id));
            snapshot.label_ids.extend_from_slice(add);
            snapshot.label_ids.sort();
            snapshot.label_ids.dedup();
        }
        std::future::ready(Ok(()))
    }
}

fn catalog() -> Vec<Label> {
    vec![
        Label {
            id: "INBOX".into(),
            name: "INBOX".into(),
            kind: "system".into(),
        },
        Label {
            id: "STARRED".into(),
            name: "STARRED".into(),
            kind: "system".into(),
        },
        Label {
            id: "Label_1".into(),
            name: "JDex/00.01".into(),
            kind: "user".into(),
        },
        Label {
            id: "Label_13".into(),
            name: "JDex/41.13".into(),
            kind: "user".into(),
        },
    ]
}

struct Fixture {
    root: tempfile::TempDir,
    context: LabelContext,
    gmail: FakeGmail,
    records: Mutex<BTreeMap<String, String>>,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let registry = root.path().join("registry.json");
        std::fs::write(&registry, r#"{"entries":[{"jd_id":"00.01","label":"Inbox","gmail_label":true,"state":"approved"},{"jd_id":"41.13","label":"Training","gmail_label":true,"state":"approved"}]}"#).unwrap();
        let evidence_dir = root.path().join("originals");
        std::fs::create_dir_all(evidence_dir.join("messages")).unwrap();
        Self {
            context: LabelContext {
                registry,
                evidence_dir,
            },
            root,
            gmail: FakeGmail {
                messages: Mutex::new(BTreeMap::new()),
                modifies: Mutex::new(Vec::new()),
            },
            records: Mutex::new(BTreeMap::new()),
        }
    }
    fn store(&self) -> Store {
        Store::open(&self.root.path().join("assistant.sqlite")).unwrap()
    }
    /// Retain one Gmail message as evidence and make it live in the fake mailbox.
    fn add_message(&self, id: &str, days_ago: i64, attached: &[&str]) {
        let internal_date = (Utc::now() - Duration::days(days_ago))
            .timestamp_millis()
            .to_string();
        let mut label_ids: Vec<String> = attached.iter().map(|label| (*label).into()).collect();
        label_ids.push("INBOX".into());
        let full = json!({"message":{"id":id,"threadId":id,"internalDate":internal_date,"payload":{"mimeType":"text/plain","body":{"data":"b3JpZ2luYWw"}},"labelIds":label_ids.clone(),"historyId":"1"}});
        let body_json = serde_json::to_string(&json!({"schema":"pasta.gmail.evidence.v1","account":ACCOUNT,"message_id":id,"full_message":full})).unwrap();
        let record_id = format!("gmail-message-{}", hash(body_json.as_bytes()));
        std::fs::write(
            self.context
                .evidence_dir
                .join("messages")
                .join(format!("{record_id}.json")),
            serde_json::to_vec(&json!({"version":1,"message":{"id":record_id,"source":"gmail","kind":"message","content":body_json},"attachments":[]})).unwrap(),
        )
        .unwrap();
        self.records.lock().unwrap().insert(id.into(), record_id);
        self.gmail.messages.lock().unwrap().insert(
            id.into(),
            Snapshot {
                content_version: message_version(&full, id).unwrap(),
                label_ids,
                labels: catalog(),
            },
        );
    }
    fn request(&self, id: &str, jd_id: &str) -> LabelRequest {
        LabelRequest {
            request_key: format!("key-{id}"),
            account: ACCOUNT.into(),
            message_id: id.into(),
            evidence_record_id: self.records.lock().unwrap()[id].clone(),
            jd_id: jd_id.into(),
            rationale: format!("Training notes for {id}"),
        }
    }
    async fn scan(&self, store: &mut Store, batch_size: usize) -> Batch {
        store
            .backfill_gmail_labels(&self.context.evidence_dir, "2y", batch_size, &self.gmail)
            .await
            .unwrap()
    }
    async fn propose(&self, store: &mut Store, batch: &str, requests: &[LabelRequest]) -> Batch {
        store
            .attach_gmail_label_proposals(batch, &self.context, requests, &self.gmail)
            .await
            .unwrap()
    }
    async fn apply_all(&self, store: &mut Store, batch: &Batch) {
        for action in &batch.actions {
            store
                .apply_gmail_label(&self.context, &action.id, &self.gmail)
                .await
                .unwrap();
        }
    }
}

fn message_ids(candidates: &[BatchCandidate]) -> Vec<String> {
    let mut ids: Vec<String> = candidates
        .iter()
        .map(|candidate| candidate.message_id.clone())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn backfill_skips_labelled_pending_and_out_of_window_messages() {
    let fixture = Fixture::new();
    fixture.add_message("msg-a", 10, &[]);
    fixture.add_message("msg-labelled", 10, &["Label_1"]);
    fixture.add_message("msg-old", 1100, &[]);
    fixture.add_message("msg-pending", 10, &[]);
    fixture.add_message("msg-b", 400, &[]);
    let mut store = fixture.store();
    store
        .preview_gmail_label(
            &fixture.context,
            &fixture.request("msg-pending", "41.13"),
            &fixture.gmail,
        )
        .await
        .unwrap();

    let batch = fixture.scan(&mut store, 10).await;

    assert_eq!(message_ids(&batch.candidates), ["msg-a", "msg-b"]);
    assert_eq!(message_ids(&batch.unclassified), ["msg-a", "msg-b"]);
    assert!(batch.actions.is_empty());
    assert!(fixture.gmail.modifies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn owner_walk_scans_proposes_approves_applies_and_rescans_without_duplicates() {
    let fixture = Fixture::new();
    fixture.add_message("msg-1", 5, &[]);
    fixture.add_message("msg-2", 6, &[]);
    fixture.add_message("msg-3", 7, &[]);
    let mut store = fixture.store();

    // First scan takes two messages; the run stops after proposing only one.
    let scanned = fixture.scan(&mut store, 2).await;
    assert_eq!(scanned.candidates.len(), 2);
    let first = scanned.candidates[0].message_id.clone();
    let second = scanned.candidates[1].message_id.clone();
    let partial = fixture
        .propose(&mut store, &scanned.id, &[fixture.request(&first, "41.13")])
        .await;
    assert_eq!(partial.actions.len(), 1);
    assert_eq!(message_ids(&partial.unclassified), [second.as_str()]);
    drop(store);

    // Resume from a fresh store; re-sending a proposal adds no second action.
    let mut store = fixture.store();
    let resumed = fixture
        .propose(
            &mut store,
            &scanned.id,
            &[
                fixture.request(&first, "41.13"),
                fixture.request(&second, "00.01"),
            ],
        )
        .await;
    assert_eq!(resumed.actions.len(), 2);
    assert!(resumed.unclassified.is_empty());
    assert_eq!(store.gmail_label_actions(10).unwrap().len(), 2);

    // Owner approves the reviewed batch, then each action is applied.
    let approved = store
        .approve_gmail_label_batch(&scanned.id, &resumed.digest)
        .unwrap();
    assert!(approved
        .actions
        .iter()
        .all(|action| action.state == State::Approved));
    fixture.apply_all(&mut store, &approved).await;

    // Rescan skips the labelled messages and offers only the remaining one.
    let rescan = fixture.scan(&mut store, 2).await;
    let remaining = ["msg-1", "msg-2", "msg-3"]
        .into_iter()
        .find(|id| *id != first && *id != second)
        .unwrap();
    assert_eq!(message_ids(&rescan.candidates), [remaining]);
    let third = fixture
        .propose(
            &mut store,
            &rescan.id,
            &[fixture.request(remaining, "41.13")],
        )
        .await;
    let approved = store
        .approve_gmail_label_batch(&rescan.id, &third.digest)
        .unwrap();
    fixture.apply_all(&mut store, &approved).await;

    // Nothing left: another run proposes nothing and creates no action.
    let done = fixture.scan(&mut store, 2).await;
    assert!(done.candidates.is_empty());
    assert!(done.actions.is_empty());
    assert_eq!(store.gmail_label_actions(10).unwrap().len(), 3);

    // Provider writes: one JDex add per message, nothing removed, no other label touched.
    let modifies = fixture.gmail.modifies.lock().unwrap().clone();
    assert_eq!(modifies.len(), 3);
    for (_, add, remove) in &modifies {
        assert!(remove.is_empty());
        assert!(add.iter().all(|id| id == "Label_1" || id == "Label_13"));
    }
}

#[tokio::test]
async fn batch_digest_covers_every_action_and_refuses_stale_approvals() {
    let fixture = Fixture::new();
    fixture.add_message("msg-1", 5, &[]);
    fixture.add_message("msg-2", 6, &[]);
    let mut store = fixture.store();
    let scanned = fixture.scan(&mut store, 2).await;
    let reviewed = fixture
        .propose(
            &mut store,
            &scanned.id,
            &[
                fixture.request("msg-1", "41.13"),
                fixture.request("msg-2", "00.01"),
            ],
        )
        .await;
    let rejected = reviewed
        .actions
        .iter()
        .find(|action| action.plan.request.message_id == "msg-1")
        .unwrap()
        .id
        .clone();
    let kept = reviewed
        .actions
        .iter()
        .find(|action| action.plan.request.message_id == "msg-2")
        .unwrap()
        .id
        .clone();

    store.reject_gmail_label(&rejected).unwrap();
    let changed = store.gmail_label_batch(&scanned.id).unwrap();
    assert_ne!(changed.digest, reviewed.digest);
    assert!(store
        .approve_gmail_label_batch(&scanned.id, &reviewed.digest)
        .is_err());
    assert!(store
        .approve_gmail_label_batch(&scanned.id, "wrong")
        .is_err());
    assert_eq!(
        store.gmail_label_action(&kept).unwrap().state,
        State::Preview
    );

    let approved = store
        .approve_gmail_label_batch(&scanned.id, &changed.digest)
        .unwrap();
    assert_eq!(
        store.gmail_label_action(&kept).unwrap().state,
        State::Approved
    );
    assert_eq!(
        store.gmail_label_action(&rejected).unwrap().state,
        State::Rejected
    );
    assert_eq!(approved.actions.len(), 2);
}

#[tokio::test]
async fn backfill_rejects_empty_batches_and_bad_windows() {
    let fixture = Fixture::new();
    let mut store = fixture.store();
    assert!(store
        .backfill_gmail_labels(&fixture.context.evidence_dir, "2y", 0, &fixture.gmail)
        .await
        .is_err());
    assert!(store
        .backfill_gmail_labels(&fixture.context.evidence_dir, "two", 5, &fixture.gmail)
        .await
        .is_err());
}

#[test]
fn window_is_whole_years_back_from_now() {
    let now = Utc::now();
    assert_eq!(
        since_cutoff("2y", now).unwrap(),
        now.checked_sub_months(Months::new(24)).unwrap()
    );
    for bad in ["", "2", "0y", "2d", "-2y"] {
        assert!(since_cutoff(bad, now).is_err(), "{bad} should be refused");
    }
}

#[tokio::test]
async fn backfill_lists_changed_and_unreadable_messages_as_skipped() {
    let fixture = Fixture::new();
    fixture.add_message("msg-ok", 5, &[]);
    fixture.add_message("msg-changed", 6, &[]);
    fixture.add_message("msg-gone", 7, &[]);
    {
        let mut live = fixture.gmail.messages.lock().unwrap();
        live.get_mut("msg-changed").unwrap().content_version = "edited".into();
        live.remove("msg-gone");
    }
    let mut store = fixture.store();

    let batch = fixture.scan(&mut store, 10).await;

    assert_eq!(message_ids(&batch.candidates), ["msg-ok"]);
    let mut skipped: Vec<(String, String)> = batch
        .skipped
        .iter()
        .map(|skip| (skip.message.message_id.clone(), skip.reason.clone()))
        .collect();
    skipped.sort();
    assert_eq!(skipped.len(), 2);
    assert_eq!(skipped[0].0, "msg-changed");
    assert!(skipped[0].1.contains("no longer matches retained evidence"));
    assert_eq!(skipped[1].0, "msg-gone");
    assert!(skipped[1].1.contains("Gmail read failed"));
    // The stored batch shows the same list, and skipped messages are offered again later.
    assert_eq!(
        store.gmail_label_batch(&batch.id).unwrap().skipped,
        batch.skipped
    );
    let again = fixture.scan(&mut store, 10).await;
    assert_eq!(again.skipped.len(), 2);
}

#[tokio::test]
async fn backfill_fails_and_stores_nothing_when_every_gmail_read_fails() {
    let fixture = Fixture::new();
    fixture.add_message("msg-1", 5, &[]);
    fixture.add_message("msg-2", 6, &[]);
    fixture.gmail.messages.lock().unwrap().clear();
    let mut store = fixture.store();

    let error = store
        .backfill_gmail_labels(&fixture.context.evidence_dir, "2y", 10, &fixture.gmail)
        .await
        .unwrap_err();

    assert!(error.to_string().contains("every Gmail read"));
    let batches: i64 = store
        .0
        .query_row("SELECT count(*) FROM gmail_label_batches", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(batches, 0);
}
