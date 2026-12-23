#!/usr/bin/env bash
# App-specific installer and package assertions retained alongside shared packaging lint.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

for want in '<UIRef Id="LightcraftUI" />' 'Value="InstallDirDlg"' '<Property Id="WIXUI_INSTALLDIR" Value="INSTALLFOLDER" />' \
    'Key="Software\LightCraft" Name="InstallFolder"' 'Value="LaunchLightcraft"'; do
  grep -qF "$want" packaging/windows/lightcraft.wxs || { echo "::error::lightcraft.wxs lost: $want" >&2; exit 1; }
done
grep -qF '<DialogRef Id="ExitDialog" />' packaging/windows/lightcraft.wxs \
  || { echo "::error::ExitDialog is not referenced; installs and removes end without a completion dialog" >&2; exit 1; }

python3 - <<'PYEOF'
import yaml
manifests = []
for name in ("ai.storyteller.lightcraft.yml", "ai.storyteller.lightcraft.bundle.yml"):
    with open("packaging/linux/flatpak/" + name) as source:
        manifest = yaml.safe_load(source)
    assert manifest["id"] == "ai.storyteller.lightcraft" and manifest["command"] == "lightcraft", name
    # Without this talk-name the sandbox hides the accessibility bus and Orca cannot see the app.
    assert "--talk-name=org.a11y.Bus" in manifest["finish-args"], f"{name} lost --talk-name=org.a11y.Bus"
    # Without the host's cursor themes the pointer vanishes on Wayland once a tool hides it (#1657).
    xcursor = [a for a in manifest["finish-args"] if a.startswith("--env=XCURSOR_PATH=")]
    assert xcursor == ["--env=XCURSOR_PATH=~/.icons:/run/host/user-share/icons:/run/host/share/icons:/app/share/icons:/usr/share/icons:/usr/share/runtime/share/icons:~/.cursors"], f"{name}: XCURSOR_PATH is {xcursor}"
    manifests.append(manifest)
for key in ("runtime", "runtime-version", "sdk", "finish-args"):
    assert manifests[0][key] == manifests[1][key], f"Flatpak manifests disagree on {key}"
print("LightCraft package identity ok")
PYEOF

# The macOS bundle must declare only file types LightCraft can open. It used to carry PhotoCraft's
# `.pcraft` document type and imported PSB/QOI declarations, so Launch Services typed PhotoCraft
# documents as LightCraft's and `.pcraft` had three claimant apps (issue #1951). plistlib parses the
# template as a property list too, which is the syntax check package.sh's `plutil -lint` repeats on
# the substituted file.
python3 - <<'PYEOF'
import plistlib
with open("packaging/macos/Info.plist.in", "rb") as source:
    plist = plistlib.load(source)
for key, value in {
    "CFBundleIdentifier": "ai.storyteller.lightcraft",
    "CFBundleExecutable": "LightCraft",
    "CFBundleIconFile": "LightCraft",
    "LSMinimumSystemVersion": "11.0",
}.items():
    assert plist.get(key) == value, f"Info.plist {key}: {plist.get(key)!r}, expected {value!r}"
for key in ("CFBundleShortVersionString", "CFBundleVersion", "LightCraftVersion", "LightCraftBuildCommit"):
    assert plist.get(key), f"Info.plist lost {key}"
declared = set()
for section in ("UTExportedTypeDeclarations", "UTImportedTypeDeclarations"):
    for entry in plist.get(section, []):
        tags = entry.get("UTTypeTagSpecification", {})
        declared.update(tags.get("public.filename-extension", []))
        declared.update(tags.get("public.mime-type", []))
        declared.add(entry.get("UTTypeIdentifier", ""))
unsupported = {name.lower() for name in declared} & {
    "pcraft",
    "psb",
    "qoi",
    "application/x-lightcraft",
    "ai.storyteller.lightcraft.document",
    "ai.storyteller.lightcraft.qoi",
    "com.adobe.photoshop-large-image",
}
assert not unsupported, f"Info.plist declares types LightCraft cannot open: {sorted(unsupported)}"

# `CFBundleDocumentTypes` is what Finder's Open With reads. The DNG claim of issue #3595 is narrow
# on purpose — the system-declared `com.adobe.raw-image`, as a Viewer with Alternate rank, so an
# owner app that arrives keeps priority — and this keeps the claim that way.
document_types = plist.get("CFBundleDocumentTypes", [])
for entry in document_types:
    name = entry.get("CFBundleTypeName", "")
    assert entry.get("CFBundleTypeRole") == "Viewer", f"Info.plist document type {name!r} is not a Viewer"
    assert entry.get("LSHandlerRank") == "Alternate", f"Info.plist document type {name!r} is not Alternate rank"
    extra_claims = {"CFBundleTypeExtensions", "CFBundleTypeOSTypes"} & set(entry)
    assert not extra_claims, f"Info.plist document type {name!r} claims {sorted(extra_claims)}"
claimed = {claimed for entry in document_types for claimed in entry.get("LSItemContentTypes", [])}
assert claimed == {"com.adobe.raw-image"}, \
    f"Info.plist claims document types beyond the DNG claim of issue #3595: {sorted(claimed)}"
print("LightCraft macOS bundle types ok")
PYEOF
