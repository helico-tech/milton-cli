# Milton administration

Milton connects the evidence people keep with the work they owe or expect from others.

## Language

### Records

**Workspace**:
The folder containing Milton's configuration and workspace marker. Storage setup uses the archive's parent. Operational records live separately in the private **Index Store**.
_Avoid_: Archive

**Archive**:
The organised collection of retained **Files** and their **Sidecars**.

**File**:
One stored copy at a particular location. Two copies can contain identical bytes.
_Avoid_: Document

**Storage Binding**:
Private evidence of the enrolled **Workspace** and **Archive**, using each folder's marker token and inode. It checks continuity but does not identify physical media.

**Index Store**:
The private SQLite store for operational records and derived search terms. Initialising it creates the full schema; a refresh publishes observations from the **Archive**.

**Occurrence**:
A location in one store. Its identity survives absence and replacement, not a move to a new path.

**Generation**:
The snapshot published by one successful index refresh, even if the same locations appear again.

**Observed File**:
A **File** recorded at one **Occurrence** in one **Generation**. This observation does not establish continuity across refreshes.

**Document Assertion**:
A caller’s statement that selected **Observed Files** carry specified **Representations** of one **Document**. It is not an **Approval**.

**Document**:
A distinct item of evidence, such as a particular monthly statement, regardless of how many copies or forms exist.
_Avoid_: File, attachment

**Representation**:
A form of a **Document**, such as the received scan or a searchable derivative. Several **Files** can carry the same form.

**Sidecar**:
The editable companion to an archived **File** containing its descriptive metadata and notes.

**Document Text**:
Derived text read directly from a PDF or recognized from page images. It belongs to exact file bytes, not a path or a logical **Document**, and does not replace a **Sidecar**.

**Provenance**:
The history of where evidence came from and how it was transformed. A forwarded attachment has another source even when its bytes are unchanged.

**Mail Import**:
The intake of one message into the **Archive**. It preserves the message and records its attachment **Provenance**, even when a **File** already carries the same bytes.

### Work and evidence

**Party**:
A person or organisation involved in administrative work, not an address or mailbox.

**Correspondence**:
Messages exchanged between **Parties**, with or without attachments.

**Obligation**:
A commitment or duty owed by a **Party**, potentially with a deadline.

**Task**:
A specific piece of work to do, such as collecting a statement.

**Expectation**:
Something awaited from another **Party**, such as a missing statement or confirmation.
_Avoid_: Task

**Case**:
An optional shared name grouping work items around one matter, not a separate record. A request alone can start one.
_Avoid_: Thread, folder

**Evidence Link**:
A recorded association between a work item and exact **File** bytes, identified by size and SHA-256. Its path notes where the bytes were at linkage; it does not track the live copy.

### Decisions

**Proposal**:
A suggested action with supporting evidence, not permission or proof of completion.

**Filing Plan**:
A **Proposal** to move an archived **File** and any paired **Sidecar** into a category folder. It records the evidence for the suggestion, such as **Document Text** read from the **File** or notes from its **Sidecar**.

**Reply**:
A proposed message for a work item, with fixed recipients, text and exact **Document** bytes. Its **Approval** and a matching **Mail Import** are distinct from the proposal and do not establish delivery.

**Approval**:
An authorised decision permitting a particular revision of a **Proposal** against particular inputs.

**Changeset**:
A tracked group of related changes whose individual outcomes can be checked and recovered together.
