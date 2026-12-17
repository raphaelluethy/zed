# Fork lints

When the same review finding recurs across about three port slices, add a lint in
`tooling/lints`. Keep the rule off upstream code, including files where the fork
only registers a module.

## Scope

The `[fork]` section of [dylint.toml](../../dylint.toml) selects the
`dynamic_ui`, `pr_ui` and `search_everywhere` crates, files and directories
whose names start with `fork_`, and individual workspace-relative paths. **Add
new unprefixed fork modules to `fork_paths`** unless their crate or directory is
already in scope. Test functions, `#[cfg(test)]` modules and macro expansions
are excluded.

## LN1: `fork_unbounded_read`

The lint checks whole-file reads (including `Fs::load` and `Fs::load_bytes`),
`read_to_end`, `read_to_string`, HTTP body collection and subprocess output.
A `Take` reader bounds the read. Check for overflow before parsing: a truncated
file can look valid.

Use `GitBinary::output_bounded` for Git commands. It rejects excess stdout,
keeps a prefix of stderr and drains the rest so Git can finish. Use
`read_file_bounded` for small Git metadata files on the background executor.
Both helpers live in `crates/git/src/repository/fork_operations.rs`.

## LN2: `fork_missing_kill_on_drop`

Set `kill_on_drop` explicitly before calling `spawn`, `status` or `output` on a
Zed, smol or Tokio command. The lint also checks the command passed to
`GitBinary::output_bounded`, `output_with_input`, `run_raw_bounded` and
`discard_input`.

Follow upstream's convention for Git mutations. `GitBinary::run` and `run_raw`
let Git finish when the task goes away. SIGKILL bypasses Git's lockfile cleanup,
so killing a writer can leave `index.lock`, a ref lock or `config.lock` behind
and block later commands.

- Use `run_mutation_bounded` or `kill_on_drop(false)` for commands that change
  the real index, worktree, refs, tags or configuration. This also changes two
  earlier slices: `run_operation` now lets merge, rebase, cherry-pick and revert
  finish, and `discard_input` lets `update-ref --stdin` finish deleting backups.
- Use `run_bounded` or `kill_on_drop(true)` for reads, object writes such as
  `hash-object -w`, and operations on the fork's temporary index. Discard uses
  `update-index --index-info` only on that temporary index. Restoring the real
  index uses `run_mutation_bounded`.

The last setter on a builder chain or straight-line local binding wins. The lint
follows commands returned by local fork factories, including `?` on fallible
factories, `Ok`/`Some` values and every `return` path, and checks each branch of
an `if` or `match` that builds a command. It skips diverging branches, parameters
of unknown origin and synchronous `std` commands, and treats unknown expressions
such as dereferences and struct fields as unconfigured. It does not track
conditional changes to a command after construction.

## Verification

Run `cargo test` in `tooling/lints` for the UI fixtures. Checking the standalone
lint crate with Clippy reports the same eight errors as upstream (seven nested
`if` statements and the fixture's `std::process::Command::status`).

`tooling/lints/Cargo.lock` pins both Dylint crates to 6.3.2 because newer test
dependencies require Rust 1.98; remove the pin when upstream's nightly reaches Rust 1.98.
The `cargo-dylint` and `dylint-link` 6.7.0 tools installed by `.agents/setup`
work with this lockfile and nightly.

The pinned nightly predates APIs that Zed and GPUI use. Dylint passes its flags
to workspace members, so the wrapper enables the same features for the external
GPUI checkout. From the workspace root, run `cargo clean --target-dir target/dylint/target`
if you need to clear a previous run, then check both lints:

```sh
(
set -eu
wrapper=$(mktemp)
trap 'rm -f "$wrapper"' EXIT
cat > "$wrapper" <<'EOF'
#!/bin/sh
case "$CARGO_MANIFEST_DIR" in
    */git/checkouts/gpui-*/*) set -- "$@" '-Zcrate-attr=feature(trim_prefix_suffix,path_is_empty,drop_guard)' ;;
esac
exec "$@"
EOF
chmod +x "$wrapper"
RUSTC_WRAPPER="$wrapper" CARGO_BUILD_JOBS=3 CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 \
  DYLINT_RUSTFLAGS='-Zcrate-attr=feature(path_is_empty,trim_prefix_suffix,drop_guard) -A warnings --force-warn fork_unbounded_read --force-warn fork_missing_kill_on_drop' \
  cargo dylint --all -- --workspace
)
```

Check that the build finishes and neither fork lint emits a warning.
