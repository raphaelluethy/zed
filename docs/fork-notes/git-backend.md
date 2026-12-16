# Git backend

## GB1: Hard reset and detached checkout

Hard reset and detached checkout run only in local repositories. Checkout
passes `--detach` even when the revision names a branch. The server understands
only soft and mixed resets, so `ResetMode` and the `GitReset` RPC stay unchanged.

Upstream files to check during a sync:

- `crates/git/src/repository.rs` adds the `ForkGitOperations` supertrait and
  loads the real implementation and its tests.
- `crates/fs/src/fake_git_repo.rs` loads the fake implementation for tests.
- `crates/project/src/git_store.rs` loads the local repository methods and
  their tests. Mutations use the existing job queue and request a status scan.

GB1 fixes no upstream bug.
