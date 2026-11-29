# ruff_unicode_names2 provenance

- Upstream: `https://github.com/astral-sh/ruff`, `crates/ruff_unicode_names2`
- Base: release `0.17.6`, commit `a7ba68b4919e56b6af949a42b2da38fe4eec67a9`
- License: (MIT OR Apache-2.0) AND Unicode-DFS-2016 (`LICENSE-MIT`,
  `LICENSE-APACHE`, `data/LICENSE-UNICODE` in this directory)
- Molt repair: `character()` resolves the algorithmic `TANGUT IDEOGRAPH-<hex>`
  names (U+17000..U+187FF, U+18D00..U+18D1E). UnicodeData.txt lists Tangut
  ideographs only as ranges, so upstream resolves no Tangut name, while
  CPython 3.13+ `unicodedata.lookup` and `\N{...}` do. `molt-discovery`'s
  admission rules gate each name by the target minor's Unicode database.
- Manifest change: workspace-inherited fields and dependencies are spelled out
  (the generator build dependency stays pinned to the same Ruff commit).
- Exact diff against upstream: `molt-repair.diff` in this directory
  (`a/` = upstream `crates/ruff_unicode_names2` at the pinned commit,
  `b/` = this copy). Upstream's `examples/` directory is omitted.
- CPython behavior restored: `"\N{TANGUT IDEOGRAPH-17000}"` parses on
  CPython 3.13, 3.14 and 3.15 and is refused by 3.12; U+18D1E needs 3.15
  (Unicode 17.0). Test that fails without the repair:
  `runtime/molt-discovery/src/admission.rs`
  `character_names_follow_each_minor_unicode_database`.
- Upstream report: an owner action (not filed by the lane), recorded in the
  HF-938 discovery design.
- Selected by `[patch."https://github.com/astral-sh/ruff"]` in the root
  `Cargo.toml`; remove the patch once upstream resolves Tangut names.
