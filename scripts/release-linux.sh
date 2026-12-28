#!/bin/sh
# Builds and signs a Linux release into dist/<version>/. Publishes nothing.
# Usage: DRIVE_SIGNING_KEY=key.txt scripts/release-linux.sh notes.md
# The key is the one that signs the macOS updates. Export it on the Mac with Sparkle:
#   generate_keys --account com.julianeckert.drive -x key.txt
# Run this on the oldest system that the release shall support, for example Ubuntu 24.04.
set -eu
fail() { echo "$1" >&2; exit 1; }
[ $# = 1 ] && [ -f "$1" ] || fail "Usage: DRIVE_SIGNING_KEY=key.txt $0 notes.md"
[ -f "${DRIVE_SIGNING_KEY:-}" ] || fail "Set DRIVE_SIGNING_KEY to the file with the private key."
notes=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
key=$(cd "$(dirname "$DRIVE_SIGNING_KEY")" && pwd)/$(basename "$DRIVE_SIGNING_KEY")
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' linux/Cargo.toml)
arch=$(uname -m)
out=dist/$version
name=Drive-$version-linux-$arch
git diff --quiet HEAD || fail "Commit your changes first."
[ "$version" = "$(sed -n 's/^  MARKETING_VERSION: *//p' project.yml)" ] ||
    fail "linux/Cargo.toml and project.yml need the same version. Both apps look at the latest release."
[ ! -e "$out/$name.tar.gz" ] || fail "$out/$name.tar.gz already exists."

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
# The 32 bytes of the seed in the format of OpenSSL. Older exports have 96 bytes and are not supported.
[ "$(base64 -d < "$key" | wc -c)" = 32 ] || fail "The signing key has an unknown format."
(umask 077; { printf '\060\056\002\001\000\060\005\006\003\053\145\160\004\042\004\040'; base64 -d < "$key"; } > "$work/key.der")
public=$(openssl pkey -inform DER -in "$work/key.der" -pubout -outform DER | tail -c 32 | base64)
expected=$(sed -n 's/^const PUBLIC_KEY: &str = "\(.*\)";$/\1/p' linux/core/src/update.rs)
[ "$public" = "$expected" ] || fail "This is not the key that installed copies trust."

(cd linux && cargo test --release --locked && cargo build --release --locked)
mkdir -p "$work/$name/bin" "$work/$name/icons"
cp linux/target/release/drive linux/target/release/drivectl "$work/$name/bin/"
cp linux/app/icons/scalable/actions/*.svg "$work/$name/icons/"
cp -R linux/data linux/install.sh LICENSE "$work/$name/"
tar -C "$work" --owner=0 --group=0 -czf "$work/$name.tar.gz" "$name"
openssl pkeyutl -sign -rawin -inkey "$work/key.der" -keyform DER -in "$work/$name.tar.gz" -out "$work/signature"

release=https://github.com/j4n-e4t/drive/releases
cat > "$work/appcast-linux-$arch.xml" <<E2
<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
<channel>
<title>Drive for Linux</title>
<item>
<title>$version</title>
<link>$release/tag/v$version</link>
<pubDate>$(LC_ALL=C date -R)</pubDate>
<sparkle:shortVersionString>$version</sparkle:shortVersionString>
<description sparkle:format="markdown"><![CDATA[$(sed 's/]]>/]] >/g' "$notes")]]></description>
<enclosure url="$release/download/v$version/$name.tar.gz" length="$(wc -c < "$work/$name.tar.gz")" type="application/gzip" sparkle:edSignature="$(base64 -w0 < "$work/signature")"/>
</item>
</channel>
</rss>
E2
mkdir -p "$out"
mv "$work/$name.tar.gz" "$work/appcast-linux-$arch.xml" "$out/"
echo "Ready in $out. Add both files to the release of the macOS app:"
echo "gh release upload v$version $out/$name.tar.gz $out/appcast-linux-$arch.xml"
