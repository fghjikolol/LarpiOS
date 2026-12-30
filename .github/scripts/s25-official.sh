#!/bin/bash
# The official runtime package of $BASE, checked against $BASE_SHA256 and unpacked into a new folder (s25-build.yml).
# BASE_COMMIT, the commit it was built from, goes to the job's environment.
#   BASE=0.1.128 BASE_SHA256=... .github/scripts/s25-official.sh DIR
set -euo pipefail
dir=$1 name=oneios-runtime-$BASE-arm64.tar.zst
mkdir "$dir"
curl -fsSL --retry 3 -o "$dir.tar.zst" "https://github.com/akshaynexus/OneiOS/releases/download/v$BASE/$name"
echo "$BASE_SHA256  $dir.tar.zst" | sha256sum -c
zstd -dc "$dir.tar.zst" | tar -x -C "$dir"
commit=$(sed -n 's/^ *"commit": "\([0-9a-f]\{40\}\)",$/\1/p' "$dir/runtime.json" | head -n 1)
[ "${#commit}" = 40 ] || { echo "::error::$name names no commit"; exit 1; }
echo "BASE_COMMIT=$commit" >> "${GITHUB_ENV:-/dev/null}"
