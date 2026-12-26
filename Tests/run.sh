#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
swiftc Shared/*.swift App/Storage.swift App/LoginFlow.swift App/PhotoSync/Sync*.swift App/PhotoSync/PhotoFilter.swift App/PhotoSync/PhotoHistory.swift App/PhotoSync/RemotePath.swift App/PhotoSync/PhotoRemote.swift Provider/Index.swift Provider/Deletion.swift Provider/Modification.swift Tests/*.swift -o "$dir/checks"
"$dir/checks"
