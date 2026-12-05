#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
app="$stage/image/Lekk.app"
mkdir -p "$app/Contents/"{MacOS,Resources} "$stage/Lekk.iconset"
cp target/release/{lekk-ui,lekk,daemon} "$app/Contents/MacOS/"
version=$(awk '/^\[workspace.package\]/{p=1} p && /^version =/{gsub(/"/,"",$3);print $3;exit}' Cargo.toml)
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.lekk.app</string>
<key>CFBundleName</key><string>Lekk</string>
<key>CFBundleExecutable</key><string>lekk-ui</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>CFBundleIconFile</key><string>Lekk.icns</string>
<key>LSMinimumSystemVersion</key><string>12.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
cat > "$stage/icon.svg" <<'SVG'
<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024"><rect x="72" y="72" width="880" height="880" rx="180" fill="#183539"/><path d="M320 268h112v368h274v112H320z" fill="#a4efd7"/></svg>
SVG
for n in 16 32 128 256 512; do
  for scale in 1 2; do
    suffix=""
    if [[ $scale == 2 ]]; then suffix="@2x"; fi
    sips -s format png -z "$((n*scale))" "$((n*scale))" "$stage/icon.svg" --out "$stage/Lekk.iconset/icon_${n}x${n}${suffix}.png" >/dev/null
  done
done
iconutil -c icns "$stage/Lekk.iconset" -o "$app/Contents/Resources/Lekk.icns"
codesign --force --deep -s "${LEKK_CODESIGN_IDENTITY:--}" "$app"
ln -s /Applications "$stage/image/Applications"
hdiutil create -quiet -volname Lekk -srcfolder "$stage/image" -format UDZO "$stage/Lekk.dmg"
rm -rf target/Lekk.app
mv "$app" target/Lekk.app
mv "$stage/Lekk.dmg" target/Lekk.dmg
