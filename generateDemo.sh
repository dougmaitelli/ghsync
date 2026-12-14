#!/usr/bin/env bash
# Requires Cargo, jq, and VHS with FFmpeg. No GitHub credentials needed.
set -euo pipefail
cd "$(dirname "$0")"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
runner=$(cargo test --locked --bin ghsync --no-run --message-format=json |
    jq -er 'select(.executable != null) | .executable')
ln -s "$runner" "$work/fixture"
cp demo.tape "$work/"
(
    cd "$work"
    unset GH_TOKEN GITHUB_TOKEN NO_COLOR
    vhs demo.tape
)
cp "$work/demo.gif" assets/demo.gif
