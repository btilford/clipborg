#!/usr/bin/env sh
# Fail if the index holds an image the repo does not allow.
#
# Every committed image stays in every clone's history forever, so images are an
# allowlist, not a habit. A screenshot of a clipboard manager is also a screenshot of
# somebody's clipboard, which makes "just one more" the dangerous kind of creep.
#
# Allowed:
#   assets/icons/**    the app icon variants
#   docs/clipborg.png  README illustration
#   docs/paperclip.png README illustration
#   site/assets/**     images the static site ships itself
#
# To commit another image, add it here and say why in the pull request.
#
#   scripts/check-images.sh   # checks the index: staged content in a hook, the tree in CI
set -eu
cd "$(cd "$(dirname "$0")/.." && pwd)"

bad=$(
  git ls-files --cached -- '*.png' '*.gif' '*.jpg' '*.jpeg' '*.webp' '*.bmp' '*.svg' '*.ico' \
    '*.avif' '*.PNG' '*.GIF' '*.JPG' '*.JPEG' |
    while IFS= read -r f; do
      case "$f" in
        assets/icons/* | docs/clipborg.png | docs/paperclip.png | site/assets/* | site/comic/act[12]-p[0-9][0-9].jpg) continue ;;
      esac
      printf '%s\n' "$f"
    done
)

if [ -n "$bad" ]; then
  n=$(printf '%s\n' "$bad" | wc -l | tr -d ' ')
  echo "✗ $n image(s) not allowed in the repo:" >&2
  printf '%s\n' "$bad" | head -20 | sed 's/^/    /' >&2
  cat >&2 <<'MSG'
  Images are an allowlist (see the header of scripts/check-images.sh). Never commit a
  screenshot of a real clipboard.
MSG
  exit 1
fi
echo "✓ images: only the allowed set is tracked"
