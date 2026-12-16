# Git backend

## GB1: Hard reset, detached checkout and range diff

These operations run only in local repositories. The upstream server understands
only soft and mixed resets, so `ResetMode` and the `GitReset` RPC stay unchanged.
Checkout passes `--detach` even when the revision names a branch. Range diff
compares the two trees directly, without looking up their merge base. Unlike
Lathe, the fork rejects option-like revisions on both sides of the diff.

Range diffs allow up to 256 MiB of blob content across both sides. The reader
checks each size header before allocating the blob. If a blob would exceed the
limit, the whole comparison fails with `RangeDiffTooLarge`. Its `total_bytes`
includes that blob but excludes any later files. Single-commit diffs stay
uncapped.

Upstream files to check during a sync:

- `crates/git/src/repository.rs` adds the `ForkGitOperations` supertrait and
  loads the real implementation and its tests. `load_commit` and
  `load_range_diff` share the raw diff parser and `cat-file --batch` loop.
  Only `load_commit` checks for shallow boundaries.
- `crates/fs/src/fake_git_repo.rs` loads the fake implementation for tests.
- `crates/project/src/git_store.rs` loads the local repository methods and
  their tests. Mutations use the existing job queue and request a status scan.
  Range diffs share the object read limit with single-commit diffs and decode
  file contents on a background thread.

GB1 fixes no upstream bug.
