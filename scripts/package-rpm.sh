#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$project_dir"

spec=packaging/rpm/proton-vpn-rs.spec
read -r name version < <(rpmspec -q --srpm --qf '%{NAME} %{VERSION}\n' "$spec")
cargo_version=$(sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
if [[ "$version" != "$cargo_version" ]]; then
    printf 'RPM version %s does not match Cargo.toml (%s)\n' "$version" "$cargo_version" >&2
    exit 1
fi

topdir=$(mktemp -d "${TMPDIR:-/tmp}/proton-vpn-rpm.XXXXXXXX")
trap 'rm -rf -- "$topdir"' EXIT
mkdir -p "$topdir/SOURCES"
tar -czf "$topdir/SOURCES/$name-$version.tar.gz" \
    --transform "s,^,$name-$version/," \
    Cargo.toml Cargo.lock LICENSE README.md src assets docs

rpmbuild --define "_topdir $topdir" -bb "$spec"

mkdir -p dist/rpm
shopt -s nullglob
packages=("$topdir"/RPMS/*/*.rpm)
if (( ${#packages[@]} == 0 )); then
    printf 'RPM build produced no packages\n' >&2
    exit 1
fi
for package in "${packages[@]}"; do
    output="$project_dir/dist/rpm/${package##*/}"
    cp -- "$package" "$output"
    printf 'Built %s\n' "$output"
done
