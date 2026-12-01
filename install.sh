#!/usr/bin/env bash
# Build jaf-rice (the rice settings window + CLI) and install it to
# ~/.local/bin/jaf-rice.
#
#   ./install.sh             # build here and install here
#   ./install.sh --to HOST   # also copy the binary to that host over ssh
#
# Needs cargo to build; the target needs only gtk4 and libadwaita. Other
# installers may call this (no arguments), so it stays non-interactive. A
# machine without Rust gets the binary with --to.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"

to=""
[[ ${1:-} == --to && -n ${2:-} ]] && to=$2

cargo build --release --quiet
install -Dm755 target/release/jaf-rice "$HOME/.local/bin/jaf-rice"
echo "  installed ~/.local/bin/jaf-rice"

if [[ -n $to ]]; then
  ssh "$to" 'mkdir -p ~/.local/bin'
  scp -q target/release/jaf-rice "$to:.local/bin/jaf-rice"
  echo "  copied to $to"
fi
