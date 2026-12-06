#!/usr/bin/env sh
# Assemble the publishable site into _site/ (gitignored): site/ as-is, plus the images the
# site shares with the README, copied in so each image is committed once.
#
#   scripts/stage-site.sh && python3 -m http.server -d _site 8000
set -eu
cd "$(cd "$(dirname "$0")/.." && pwd)"

rm -rf _site
mkdir -p _site/assets
cp -R site/. _site/
cp docs/clipborg.png docs/paperclip.png _site/assets/
cp assets/icons/hicolor/64x64/apps/clipborg.png _site/assets/favicon.png
touch _site/.nojekyll
echo "✓ staged $(find _site -type f | wc -l | tr -d ' ') files into _site/"
