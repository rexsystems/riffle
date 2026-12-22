#!/usr/bin/env bash
# Packs target/release/riffle as .tar.gz, .deb and .rpm into dist/.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
name="riffle-$version-linux-x86_64"
rm -rf dist && mkdir -p "dist/$name"
cp target/release/riffle LICENSE README.md assets/riffle.png packaging/linux/riffle.desktop packaging/linux/60-riffle.rules "dist/$name/"
tar -C dist -czf "dist/$name.tar.gz" "$name"
rm -r "dist/${name:?}"

command -v cargo-deb >/dev/null || cargo install cargo-deb --locked
command -v cargo-generate-rpm >/dev/null || cargo install cargo-generate-rpm --locked
cargo deb -p riffle --no-build --no-strip --output "dist/riffle_${version}_amd64.deb"
cargo generate-rpm -p crates/riffle --output "dist/riffle-$version-1.x86_64.rpm"
ls -la dist
