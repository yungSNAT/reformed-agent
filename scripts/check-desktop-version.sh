#!/usr/bin/env bash
# The desktop app rejects an engine with another version. Its workspace is separate.
set -euo pipefail

ws=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
app=$(sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' desktop/Cargo.toml)
lock=$(grep -A1 '^name = "reformed-desktop-tauri"$' desktop/Cargo.lock | sed -n 's/^version = "\(.*\)"$/\1/p')
echo "workspace ${ws:-missing}, desktop/Cargo.toml ${app:-missing}, desktop/Cargo.lock ${lock:-missing}"
if [ -z "$ws" ] || [ "$app" != "$ws" ] || [ "$lock" != "$ws" ]; then
  echo "::error file=desktop/Cargo.toml::Set the desktop app version to $ws in desktop/Cargo.toml and desktop/Cargo.lock."
  exit 1
fi
