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

# The repository URL lives in exactly one place: here. Site pages write @REPO@, so an owner
# move (user to org) is a change to this default, or nothing at all in CI, where
# GITHUB_REPOSITORY is the repo the workflow runs in. Override locally with CLIPBORG_REPO_URL.
REPO_URL="${CLIPBORG_REPO_URL:-https://github.com/${GITHUB_REPOSITORY:-btilford/clipborg}}"
find _site -name '*.html' -exec sed -i "s#@REPO@#${REPO_URL}#g" {} +
echo "✓ staged $(find _site -type f | wc -l | tr -d ' ') files into _site/"
