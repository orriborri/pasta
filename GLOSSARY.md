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
The list of **JD IDs** with their labels and approval states. Pasta may add a **Proposed JD ID**, but only a human approves an entry.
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

**Status**:
Whether a note or task is open, active, waiting, done and so on, recorded as a property of the note rather than by where it is filed.
_Avoid_: PARA bucket, project folder
