#!/bin/sh
set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

cd "$script_dir"
if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
  PATH="$HOME/.cargo/bin:$PATH"
fi
cargo build --target wasm32-unknown-unknown --release

output=${1:-"$script_dir/target/neothesia-explanation-dots.zip"}
case "$output" in
  /*) ;;
  *) output="$script_dir/$output" ;;
esac
mkdir -p "$(dirname -- "$output")"

staging=$(mktemp -d)
trap 'rm -rf "$staging"' EXIT

cp "$script_dir/plugin.json" "$staging/plugin.json"
cp "$script_dir/target/wasm32-unknown-unknown/release/neothesia_explanation_dots.wasm" \
  "$staging/neothesia_explanation_dots.wasm"

rm -f "$output"
(
  cd "$staging"
  zip -q "$output" plugin.json neothesia_explanation_dots.wasm
)

echo "Wrote $output"
