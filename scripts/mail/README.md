# Native synthetic mail fetch probe

Only the project coordinator dispatches [Native synthetic mail fetch probe](../../.github/workflows/mail.yml) after review and merge to `main`. The workflow checks the repository and ref, not the operator's identity. Use disposable hosted runners only. There are no real accounts, credentials, mailboxes or uploads.

## What counts

Require the same reviewed SHA and successful jobs on **all three** runners: `MAIL CASES 6` on `macos-15`, `MAIL CASES 12` on each Ubuntu runner. Record the run URL, SHA and job results; skipped or partial runs do not count.

- **Maildir:** compare every entry name, directory and file's bytes before and after each fetch. Compare the archived EMLs byte for byte with the fixtures, verify that each attachment is filed once and linked to both source messages, and require no extra files. A repeat imports nothing; a new arrival imports exactly one. Marking a message seen on purpose must fail the same tree comparison.
- **Fault controls:** a test-only relay passes through the real listing and supplies only a prefix of a real raw read before Milton is killed. Retry with unwrapped Himalaya must match an uninterrupted fetch. A separate relay removes the listed message just before the real read; Milton reports `mail_fetch_read_failed` and stores nothing.
- **IMAP on Ubuntu:** a temporary, unprivileged Dovecot listens only on loopback. Python's independent `EXAMINE` and `UID FETCH … BODY.PEEK[]` compare UIDVALIDITY, UIDs, message count, persistent flags and bytes, including an unexpunged `\Deleted` message. IMAP presents LF fixtures with CRLF on the wire; the archive must equal those wire bytes. Session-only `\Recent` is excluded. The bounded page reports more mail. Wrong password, unknown account, unknown mailbox and stopped server must each produce `mail_fetch_list_failed` and store nothing.

This checks the released Himalaya binary and a locked debug build of Milton, only on the stated platforms and synthetic inputs. It does not qualify live mail or imply that IMAP `SELECT` is read-only.

[Hosted run 53193235802](https://github.com/helico-tech/milton-cli/actions/runs/53193235802) at `361d5b6f8a009924a8de9d9548502bbeaca9b952` passed with `MAIL CASES 6` on `macos-15` and `MAIL CASES 12` on `ubuntu-24.04` and `ubuntu-24.04-arm`. The macOS job passed on the third attempt; in the first two no runner was available and no step ran.

**Development:** run `cargo build --locked` followed by `python3 -IB scripts/mail/probe.py check`. This runs the six Maildir cases with the existing stand-in. It needs no download, server or real Himalaya. Do not spoof hosted settings.

## Update the pin

Use the [publisher release](https://github.com/pimalaya/himalaya/releases/tag/v3.0.0) and its [asset metadata](https://api.github.com/repos/pimalaya/himalaya/releases/tags/v3.0.0) over HTTPS. Review the new release and source, then update the version, exact asset byte sizes and published SHA-256 digests in `probe.py` together. The verified tarball supplies only its unique regular `himalaya` member. Do not derive a pin from a trial download. Review changes to [IMAP transport](https://github.com/pimalaya/himalaya/blob/v3.0.0/src/config/imap.rs#L11-L39), [SASL configuration](https://github.com/pimalaya/himalaya/blob/v3.0.0/config.sample.toml#L35-L49), [listing](https://github.com/pimalaya/himalaya/blob/v3.0.0/src/unified/envelope/list.rs#L81-L110) and [raw reads](https://github.com/pimalaya/himalaya/blob/v3.0.0/src/unified/message/read.rs#L82-L97) before relying on a new pin.
