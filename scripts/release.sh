#!/bin/sh
# Builds, notarizes and signs a release into dist/<version>/. Publishes nothing.
# Usage: scripts/release.sh notes.md
set -eu
[ $# = 1 ] && [ -f "$1" ] || { echo "Usage: $0 notes.md" >&2; exit 1; }
notes=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
cd "$(dirname "$0")/.."

setting() { sed -n "s/^  $1: *//p"; }
fail() { echo "$1" >&2; exit 1; }
version=$(setting MARKETING_VERSION < project.yml)
build=$(setting CURRENT_PROJECT_VERSION < project.yml)
out=dist/$version

git diff --quiet HEAD || fail "Commit your changes first."
[ ! -e "$out" ] || fail "$out already exists."
if git rev-parse -q --verify "refs/tags/v$version" >/dev/null; then fail "v$version is already tagged. Raise MARKETING_VERSION."; fi
last=$(git describe --tags --abbrev=0 --match 'v*')
[ "$build" -gt "$(git show "$last:project.yml" | setting CURRENT_PROJECT_VERSION)" ] ||
    fail "Raise CURRENT_PROJECT_VERSION. Installed copies ignore an update without a higher one."

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
Tests/run.sh
xcodegen generate
xcodebuild -quiet -project Drive.xcodeproj -scheme Drive -derivedDataPath "$work/build" \
    -archivePath "$work/Drive.xcarchive" -allowProvisioningUpdates archive

cat > "$work/options.plist" <<'E'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>method</key><string>developer-id</string>
<key>destination</key><string>upload</string>
<key>signingStyle</key><string>automatic</string>
</dict></plist>
E
echo "Uploading to Apple for notarization"
xcodebuild -quiet -exportArchive -archivePath "$work/Drive.xcarchive" -exportOptionsPlist "$work/options.plist" -allowProvisioningUpdates
tries=0
until xcodebuild -exportNotarizedApp -archivePath "$work/Drive.xcarchive" -exportPath "$work/app" > "$work/notary.log" 2>&1; do
    tries=$((tries + 1))
    [ $tries -lt 40 ] || { cat "$work/notary.log" >&2; fail "Notarization did not finish."; }
    sleep 30
done
spctl --assess --type execute "$work/app/Drive.app"

mkdir "$work/feed" "$work/dmg"
# The export folder also holds Xcode's logs.
ditto "$work/app/Drive.app" "$work/dmg/Drive.app"
ln -s /Applications "$work/dmg/Applications"
hdiutil create -quiet -volname Drive -srcfolder "$work/dmg" -format UDZO "$work/feed/Drive-$version.dmg"
cp "$notes" "$work/feed/Drive-$version.md"
# Signs with the private key in the keychain.
"$work/build/SourcePackages/artifacts/sparkle/Sparkle/bin/generate_appcast" --account com.julianeckert.drive \
    --embed-release-notes --link "https://github.com/j4n-e4t/drive/releases/tag/v$version" \
    --download-url-prefix "https://github.com/j4n-e4t/drive/releases/download/v$version/" "$work/feed"
grep -q "sparkle:edSignature" "$work/feed/appcast.xml" || fail "The update is not signed."

mkdir -p dist
mv "$work/feed" "$out"
echo "Ready in $out. After pushing main, publish it with:"
echo "gh release create v$version $out/Drive-$version.dmg $out/appcast.xml --target $(git rev-parse HEAD) --title 'Drive $version' --notes-file $out/Drive-$version.md"
