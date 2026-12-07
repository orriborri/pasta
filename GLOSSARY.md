# Pasta

Pasta is a personal second brain. It gathers **Evidence** from personal sources, files knowledge by **JD ID**, and lets agents search and summarise it.

## Organisation

**Evidence**:
A stored snapshot of an original source item, such as an email, a message or a human-written note, as Pasta received it. Generated wiki text is never **Evidence**.
_Avoid_: raw data, document

**JD ID**:
A permanent Johnny.Decimal address of the form `NN.NN` that says where a piece of knowledge lives. It is always an exact string and never moves when the item's **Status** changes.
_Avoid_: folder, category number, PARA category

**JDex registry**:
The list of **JD IDs** with their labels and approval states. Pasta may add a **Proposed JD ID**, but only a human approves an entry. An entry with no state is not approved.
_Avoid_: index (alone), taxonomy

**Management area**:
The reserved JD IDs `00–09` that hold the system's own working notes: the **Intake**, tasks and the journal.
_Avoid_: system folder, meta area

**Intake**:
The single **JD ID** in the **Management area** where items wait until a human approves where they belong.
_Avoid_: inbox (alone), unsorted, 0. Inbox

**Proposed JD ID**:
A **JDex registry** entry that Pasta has suggested but a human has not yet approved. Nothing is filed under it.
_Avoid_: draft ID, auto ID

**Original**:
A file as it is kept on the NAS, filed under its **JD ID**. Pasta reads **Originals** but never changes them.
_Avoid_: source file, master copy

**Extracted text**:
Markdown generated from an **Original** so it can be searched. It is stored with Pasta's data, can always be regenerated, and is never placed next to the **Original**.
_Avoid_: converted file, copy

**Folder mapping**:
An approved pairing of a cloud folder with one **JD ID**, so every file in that folder is filed there during migration. A **mixed** folder mapping pairs no ID: its files are filed one by one, through **File proposals**.
_Avoid_: rule, route

**File proposal**:
An approved pairing of one cloud file with a **JD ID** or the **Intake**, mainly for files in folders with no whole-folder **Folder mapping**, or a mixed one. Where a folder mapping also covers the file, the file proposal takes precedence.
_Avoid_: file rule, per-file mapping

**Status**:
Whether a note or task is open, active, waiting, done and so on, recorded as a property of the note rather than by where it is filed.
_Avoid_: PARA bucket, project folder
