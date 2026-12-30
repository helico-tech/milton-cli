# What Milton is for

Milton is a local-first CLI for personal and business administration. It should answer three questions: What evidence do I have? What still needs attention? What actually happened? The [current preview](../README.md) supports inventory, integrity checks and indexed search on synthetic workspaces. The scenario below describes a longer-term goal.

## A useful end-to-end test

An accountant asks for two statements in the body of an email. Open a case without requiring an attachment. Link the statement already on disk, track the missing one as an expectation and prepare a task to review the pair. When the second arrives twice, retain both source links without filing it twice.

Show the owner a proposed reply and the exact documents in the package. The owner sends it outside Milton. A later search should distinguish the draft, approval and evidence of what was actually sent. A case is helpful here, not a prerequisite for filing a single receipt.

## Boundaries

- Keep the existing folder tree and human-readable metadata usable without Milton. Work in the owner's language and layout while keeping command vocabulary English.
- Make routine work reproducible without AI. External tools can orchestrate bounded commands and suggest actions; the owner retains control.
- Keep financial documents like other evidence. Defer finance entirely: no bookkeeping, reconciliation or financial planning. Milton does not send messages, make payments or delete records.

See the [glossary](../GLOSSARY.md), [architecture](architecture.md), [security boundaries](security.md) and [roadmap](roadmap.md).
