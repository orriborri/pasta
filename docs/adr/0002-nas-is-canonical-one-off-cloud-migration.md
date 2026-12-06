# The NAS holds the canonical originals; Drive and OneDrive are migrated once, by copy

Original files from Google Drive and OneDrive are copied once onto the Synology NAS, filed by **JD ID**, and checked against their checksums. After that, new files go to the NAS, and the cloud copies are left untouched as read-only backups. Deleting them is a later, manual decision by the owner. Pasta never moves or deletes cloud files and never syncs them continuously. Ongoing two-way or one-way sync would leave two places each treated as the canonical copy, which is the drift ADR 0001 exists to prevent.

Filing is approved at folder level first (a cloud folder is mapped to a **JD ID**), then file by file for whatever is left. Anything Pasta isn't confident about goes to the **Intake**. Gmail is tidied in place: one `JDex/NN.NN` label per message, applied only after human approval, for new mail plus a two-year backfill. No mail is archived or deleted automatically.

## Considered Options

- **Move instead of copy**: rejected because a failed or wrong migration must be recoverable from the untouched cloud copy.
- **Keep syncing from the cloud**: rejected because two places would each be treated as the canonical copy.
