#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
swiftc Shared/*.swift App/Storage.swift Provider/Index.swift Provider/Deletion.swift Tests/*.swift -o "$dir/checks"
"$dir/checks"
