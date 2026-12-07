#!/usr/bin/env sh
# Check the staged site (_site/, from scripts/stage-site.sh):
#   - every local href/src resolves to a file, and every #fragment to an id on its page
#   - nothing loads from another host (no CDN, web font, tracker or analytics); plain
#     <a href="https://..."> links to other sites are fine
#   - every page has a <title>, a viewport meta and a lang attribute
#
#   scripts/stage-site.sh && scripts/check-site.sh
set -eu
cd "$(cd "$(dirname "$0")/.." && pwd)"
[ -d _site ] || { echo "run scripts/stage-site.sh first" >&2; exit 1; }

exec python3 -I - <<'PY'
import re, sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import urlsplit, unquote

root = Path("_site").resolve()
pages = sorted(root.rglob("*.html"))
errors = []
ids = {}


class P(HTMLParser):
    def __init__(self):
        super().__init__()
        self.refs = []  # (tag, attr, value)
        self.ids = set()
        self.title = False
        self.has_title = False
        self.viewport = False
        self.lang = False

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if "id" in a:
            self.ids.add(a["id"])
        if tag == "html" and a.get("lang"):
            self.lang = True
        if tag == "title":
            self.title = True
        if tag == "meta" and a.get("name") == "viewport":
            self.viewport = True
        for k in ("href", "src", "poster", "action"):
            if k in a and a[k]:
                self.refs.append((tag, k, a[k]))
        if tag == "link" and a.get("href") and a.get("rel") in ("preconnect", "dns-prefetch"):
            errors.append(f"preconnect/prefetch hint: {a['href']}")

    def handle_data(self, data):
        if self.title and data.strip():
            self.has_title = True

    def handle_endtag(self, tag):
        if tag == "title":
            self.title = False


parsed = {}
for page in pages:
    p = P()
    p.feed(page.read_text(encoding="utf-8"))
    parsed[page] = p
    ids[page] = p.ids
    rel = page.relative_to(root)
    if not p.has_title:
        errors.append(f"{rel}: no <title>")
    if not p.viewport:
        errors.append(f"{rel}: no viewport meta")
    if not p.lang:
        errors.append(f"{rel}: <html> has no lang")

for page, p in parsed.items():
    rel = page.relative_to(root)
    for tag, attr, val in p.refs:
        u = urlsplit(val)
        if u.scheme in ("mailto", "tel"):
            continue
        if u.scheme or u.netloc:
            # External: only plain navigation links are allowed.
            if not (tag == "a" and attr == "href"):
                errors.append(f"{rel}: <{tag} {attr}> loads from another host: {val}")
            continue
        path = unquote(u.path)
        # Absolute paths (the 404 page, served from any depth) are under the project base.
        if path.startswith("/clipborg/"):
            target = (root / path[len("/clipborg/"):]).resolve()
        elif path.startswith("/"):
            errors.append(f"{rel}: absolute path outside /clipborg/: {val}")
            continue
        else:
            target = page if not path else (page.parent / path).resolve()
        if u.path.endswith("/") or (target.exists() and target.is_dir()):
            target = target / "index.html"
        if root not in target.parents and target != root:
            errors.append(f"{rel}: {val} escapes the site")
            continue
        if not target.is_file():
            errors.append(f"{rel}: broken link {val}")
            continue
        if u.fragment and target.suffix == ".html":
            if target not in ids:
                q = P(); q.feed(target.read_text(encoding="utf-8")); ids[target] = q.ids
            if u.fragment not in ids[target]:
                errors.append(f"{rel}: no #{u.fragment} in {target.relative_to(root)}")

for page in pages:
    if "@REPO@" in page.read_text(encoding="utf-8"):
        errors.append(f"{page.relative_to(root)}: unreplaced @REPO@ placeholder")

# The comic reader loads its pages from comic/pages.json: every named image must exist.
import json
pj = root / "comic" / "pages.json"
if pj.is_file():
    for entry in json.loads(pj.read_text(encoding="utf-8")):
        if not (root / "comic" / entry["src"]).is_file():
            errors.append(f"comic/pages.json: missing comic/{entry['src']}")

# The mascot is "the paper clip"; never the office assistant's name.
banned = "clip" + "py"
for f in root.rglob("*"):
    if f.is_file() and f.suffix in (".html", ".css", ".js", ".json"):
        if banned in f.read_text(encoding="utf-8").lower():
            errors.append(f"{f.relative_to(root)}: contains a banned name")

for css in root.rglob("*.css"):
    if re.search(r"url\(\s*['\"]?(?:https?:)?//|@import", css.read_text(encoding="utf-8")):
        errors.append(f"{css.relative_to(root)}: loads from another host")

if errors:
    print(f"✗ {len(errors)} site problem(s):", file=sys.stderr)
    for e in errors:
        print("    " + e, file=sys.stderr)
    sys.exit(1)
print(f"✓ site: {len(pages)} pages, links resolve, nothing loads from another host")
PY
