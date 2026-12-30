# Recover changesets rather than promise atomic filing

A database transaction cannot commit a filesystem change with its audit record, and a human can edit the destination between attempts. Use one coordinated writer, durable intent and verified steps so an interrupted changeset can be inspected and resumed. Rollback compensates only for verified effects that have not since changed, even if that means stopping for review.
