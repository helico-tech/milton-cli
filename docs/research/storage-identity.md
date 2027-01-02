# Read-only root verification

This research records the original device-and-inode experiment. Released verification uses token and inode only across runs, so a change in device number alone does not reject a remount. See [current storage verification](../../README.md#verify-synthetic-storage) for setup and limits.

**Original recommendation:** for stable local directories, require both an owner-provisioned token and the opened directory's `(st_dev, st_ino)`. This checks continuity with an explicit enrollment, not physical media identity. It does not authorize activation.

## What the probe showed

Run `python3 -B docs/research/storage_identity.py` from the repository. Passed on macOS arm64 with Python 3.15.2. The [probe](storage_identity.py) uses a temporary tree, fixed synthetic tokens and a fresh process for each observation. It creates no configuration or database.

| Case | Result |
| --- | --- |
| Same directory twice, then restored after rename | Accepted; original bytes unchanged |
| Missing root, symlink to the correct root, symlink to the correct token | Rejected |
| Empty directory exposed at the same path (offline fallback model) | Rejected, not an empty archive |
| Replacement directory with different token, then copied token | Both rejected; token alone would accept the copy |
| Injected reused descriptor values with different token | Rejected; metadata alone would accept |
| Injected missing inode or changed device number | Rejected even with correct token |

The token symlink points to the original token moved outside the enrolled directory; the directory itself stays the same. In a disposable copy, removing `O_NOFOLLOW` only from the token open made this assertion fail on macOS. Neither available Linux container image included Python 3, so Linux behavior remains unverified.

[POSIX `stat`](https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/sys_stat.h.html) permits inode reuse after deletion and device ID reuse after unmount. A [mount hides underlying directory contents](https://man7.org/linux/man-pages/man8/mount.8.html), so successful path lookup alone cannot establish availability. No actual remount, reboot or inode recycling was tested. A copied token **and** matching metadata are indistinguishable, including after reuse. This is not protection against forgery or clones.

## Proposed enrollment and checks

1. Outside Milton, the owner verifies the intended storage is online and exclusively creates a regular `.milton-id` containing 16 random bytes, independently for each root. This **adds an entry**. Never overwrite an existing name, repurpose a document or provision the underlying mount point. If additions are forbidden or the name conflicts, this profile is unsupported. Milton never writes archive markers.
2. At explicit opt-in, pin separate workspace and archive tuples (token, device, inode) in trusted local binding state independent of the roots being tested. Do not edit v1 TOML or learn expected values from the candidate during verification. Missing binding state is not permission to enroll. Its trusted location and recovery procedure remain prerequisites.
3. Starting from a trusted directory, open each path component separately with [`openat`, `O_DIRECTORY` and `O_NOFOLLOW`](https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html). Inspect the directory descriptor and open the token relative to it without following links; require an exact-length regular file. The probe tests one component below a trusted temporary parent. Verify both roots before access and recheck before mutation as [planned](../architecture.md#planned-storage). On any mismatch, unsupported evidence or error, stop without inferring deletions, repairing or rebinding.

[Inventory](../../src/inventory.rs) treats dotfiles as ordinary files. Keep v1 inventory unchanged: provisioning makes the token visible there. An opted-in index must exclude only the enrolled anchor before pairing, not hide arbitrary dotfiles; reject pairing conflicts at enrollment. Preserve all originals and sidecars.

Limit use to quiescent local trees with reliable descriptor semantics and stable IDs. Renumbering can cause false rejection requiring owner review. Network, virtual and unstable-ID filesystems are unqualified; no snapshot or concurrent substitution guarantee. Validate on each target before enabling writes.
