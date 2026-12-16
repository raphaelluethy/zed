# Lathe extension contracts

Source: [lathe_extension_api 0.2.0-alpha.5](https://github.com/paterschris/lathe/tree/6cdd4dee71040eb7d602fca49fde9d2743d4c57e/crates/lathe_extension_api/wit)
at `6cdd4dee71040eb7d602fca49fde9d2743d4c57e` (Apache-2.0).

`lathe.wit` is `since_v0.2.0/lathe.wit`. The dependency in
`deps/lathe-extension-0.1.0` is `since_v0.1.0/lathe.wit` itself, so checkouts
without symlink support can use both worlds.

The SDK writes only three big-endian `u16` values to `lathe:api-version`.
All 0.2.0 prereleases encode `0.2.0`. Bind the full `guest` world from this
revision to check the alpha.5 contract, including the handler exports.
