#!/usr/bin/env bash
# Builds dist/monitor-inputs-ballista-<version>.zip. The program is static, so
# it runs on any x86_64 distribution. Needs: rustup target add x86_64-unknown-linux-musl
set -euo pipefail
cd "$(dirname "$0")"
target=x86_64-unknown-linux-musl
id=com_mattdubs9699_MonitorInputs
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
grep -q "\"version\": \"$version\"" manifest.json || { echo "manifest.json is not at $version" >&2; exit 1; }

# Keep the builder's home folder out of the program.
RUSTFLAGS="--remap-path-prefix=$HOME=~" cargo build --release --locked --target "$target"

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/$id/bin/linux-x86_64" "$stage/$id/assets" dist
cp manifest.json README.md LICENSE THIRD-PARTY.txt "$stage/$id/"
cp assets/*.png "$stage/$id/assets/"
cp -r docs "$stage/$id/"
install -m 755 "target/$target/release/monitor-inputs" "$stage/$id/bin/linux-x86_64/"
zip="$PWD/dist/monitor-inputs-ballista-$version.zip"
rm -f "$zip"
(cd "$stage" && zip -qrD "$zip" "$id")
echo "$zip"
