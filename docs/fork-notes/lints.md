# Fork lints

When the same review finding recurs across about three port slices, add a lint in
`tooling/lints`. Keep the rule off upstream code, including files where the fork
only registers a module.

## Scope

The `[fork]` section of [dylint.toml](../../dylint.toml) selects the `dynamic_ui`
and `pr_ui` crates, files and directories whose names start with `fork_`, and
individual workspace-relative paths. **Add new unprefixed fork modules to
`fork_paths`** unless their crate or directory is already in scope. Test
functions, `#[cfg(test)]` modules and macro expansions are excluded.

## LN1: `fork_unbounded_read`

The lint checks whole-file reads (including `Fs::load` and `Fs::load_bytes`),
`read_to_end`, `read_to_string`, HTTP body collection and subprocess output.
A `Take` reader bounds the read. Check for overflow before parsing: a truncated
file can look valid.

Use `GitBinary::output_bounded` for Git commands. It rejects excess stdout,
keeps a prefix of stderr and drains the rest so Git can finish. Use
`read_file_bounded` for small Git metadata files on the background executor.
Both helpers live in `crates/git/src/repository/fork_operations.rs`.

## Verification

Run `cargo test` in `tooling/lints`. At the workspace root, run
`tooling/lints/single-lint fork_unbounded_read` to check the whole workspace.

`tooling/lints/Cargo.lock` pins both Dylint crates to 6.3.2 because newer test
dependencies require Rust 1.98; remove the pin when upstream's nightly reaches Rust 1.98.
The `cargo-dylint` and `dylint-link` 6.7.0 tools installed by `.agents/setup`
work with this lockfile and nightly.
