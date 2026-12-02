#!/usr/bin/env bash
# Run from formal/lean after building its default target.
set -euo pipefail
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT

# Run each tool in its own environment. On macOS the different LLVM libraries
# shipped with Lean and Rust cannot share a dynamic library search path.
cargo run --quiet --locked -p molt-codegen-abi --example boxed_word_terms > "$scratch/GeneratedBoxedWords.lean"
lake env bash -eu -c '
  export LEAN_PATH="$1${LEAN_PATH:+:$LEAN_PATH}"
  lean --root="$1" -DwarningAsError=true -o "$1/GeneratedBoxedWords.olean" "$1/GeneratedBoxedWords.lean"
  lean --root=checks -DwarningAsError=true -o "$1/BoxedWords.olean" checks/BoxedWords.lean
  lean -DwarningAsError=true checks/RequireBoxedWords.lean
' check-boxed-words "$scratch"
