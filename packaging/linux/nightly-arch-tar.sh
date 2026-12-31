#!/usr/bin/env bash
# Stage the LightCraft Nightly-only handoff for the Arch packager.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
source_tree="$1"
work="$2"
destination="$3"
basename="$4"
stage="$work/$basename"

mkdir -p "$work"
cp -R "$source_tree" "$stage"
mkdir "$stage/bin/.lightcraft-nightly"
mv "$stage/bin/lightcraft" "$stage/bin/.lightcraft-nightly/lightcraft"
mv "$stage/bin/lightcraft-cli" "$stage/bin/.lightcraft-nightly/lightcraft-cli"
cp "$here/nightly-arch-launch.sh" "$stage/bin/lightcraft"
cp "$here/nightly-arch-launch.sh" "$stage/bin/lightcraft-cli"
chmod 755 "$stage/bin/lightcraft" "$stage/bin/lightcraft-cli"

# Leave share/ at the canonical ai.storyteller.lightcraft IDs so arch-package.sh derives
# ai.storyteller.lightcraft.nightly and performs the nightly renames cleanly without double-suffixing.
# Swap the hicolor icon content to the Nightly badge under the canonical name so arch-package.sh
# renames it to ai.storyteller.lightcraft.nightly.png.
app_id=ai.storyteller.lightcraft
if [[ -d "$stage/share/icons/hicolor" ]]; then
  nightly_icon="$here/../../assets/app-icon/lightcraft-nightly.png"
  if [[ -f "$nightly_icon" ]]; then
    rm -rf "$stage/share/icons/hicolor"
    install -Dm644 "$nightly_icon" "$stage/share/icons/hicolor/256x256/apps/$app_id.png"
  fi
fi
tar -C "$work" -czf "$destination/$basename.tar.gz" "$basename"
echo "wrote $destination/$basename.tar.gz"
