#!/usr/bin/env bash
# Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
# Stage the Lantern Fig Nightly-only handoff for the Arch packager.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
source_tree="$1"
work="$2"
destination="$3"
basename="$4"
stage="$work/$basename"

mkdir -p "$work"
cp -R "$source_tree" "$stage"
# package.sh stages bin/lantern-fig-nightly alongside bin/lantern-fig for tar/AppImage; remove it from
# the Arch handoff so arch-package.sh can rename bin/lantern-fig -> bin/lantern-fig-nightly cleanly.
rm -f "$stage/bin/lantern-fig-nightly"
mkdir "$stage/bin/.lantern-fig-nightly"
mv "$stage/bin/lantern-fig" "$stage/bin/.lantern-fig-nightly/lantern-fig"
awk -v real='"$(dirname "$0")/.lantern-fig-nightly/lantern-fig"' '{ gsub(/@REAL_BIN@/, real); print }' \
  "$here/nightly-package-launch.sh" >"$stage/bin/lantern-fig"
chmod 755 "$stage/bin/lantern-fig"
tar -C "$work" -czf "$destination/$basename.tar.gz" "$basename"
echo "wrote $destination/$basename.tar.gz"
