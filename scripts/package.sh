#!/bin/sh
# Package the release binary of one target into dist/audiobridge-<target>.tar.gz.
#
#   scripts/package.sh <target>
set -eu

target="$1"
name="audiobridge-${target}"
stage="dist/${name}"

rm -rf "$stage"
mkdir -p "$stage"
cp "target/${target}/release/audiobridge" "$stage/"
cp scripts/follow-deskflow.sh "$stage/audiobridge-follow-deskflow"
cp scripts/linux-virtual-sink.sh "$stage/audiobridge-linux-sink"
cp README.md CHANGELOG.md LICENSE-MIT LICENSE-APACHE "$stage/"

(cd dist && tar --format=ustar -cf - "$name" | gzip -9n >"${name}.tar.gz")
rm -rf "$stage"
echo "dist/${name}.tar.gz"
