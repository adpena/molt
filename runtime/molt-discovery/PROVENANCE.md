# molt-discovery third-party provenance

## Ruff parser crates

- Crates: `ruff_python_parser`, `ruff_python_ast`, `ruff_source_file`, `ruff_text_size` (and their
  path dependencies inside the Ruff workspace).
- Upstream: `https://github.com/astral-sh/ruff`
- Pin: release `0.17.6`, commit `a7ba68b4919e56b6af949a42b2da38fe4eec67a9`
  (tagged 2026-11-19). Chosen under the newest-release-at-least-7-days rule on
  2026-11-28; approved by the integrator for HF-938.
- Why a git pin: Ruff does not publish these crates to crates.io. Pyrefly and
  ty consume them the same way.
- License: MIT (`LICENSE` in the Ruff repository root,
  Copyright (c) 2022 Charles Marsh). The parser also carries RustPython's MIT
  notice (Copyright (c) 2020 RustPython Team). Molt is Apache-2.0; both notices
  must ship with any distributed binary that links this crate.
- Source policy: `deny.toml` `[sources] allow-git` lists the repository.
- Update rule: move the pin only to a Ruff release at least seven days old,
  and rerun `tests/test_molt_discovery_parse_acceptance.py` for every target
  minor.
