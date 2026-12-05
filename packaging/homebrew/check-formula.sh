#!/bin/sh
# Build, test and audit packaging/homebrew/clipborg.rb against the checked-out commit, the way a
# user's `brew install` would, then remove every trace of it. Run on a Mac with Homebrew.
#
#   ./packaging/homebrew/check-formula.sh
#
# The formula's url and sha256 name a release tarball. This rewrites both to a `git archive` of
# HEAD, so what gets installed is exactly the commit under test (committed changes only: a dirty
# tree is not included). The copy goes into a throwaway local tap, because Homebrew installs only
# from taps; the tap and the keg are removed on exit, pass or fail.
#
# It installs into the real Homebrew prefix while it runs. On a CI host that is somebody's own
# machine, `clipborg` is on PATH from /opt/homebrew/bin for the few minutes of the job, and two
# things reach past the job:
#   - brew upgrades any OUTDATED formula the build depends on before building (it did:
#     openssl@4, sdl3, libdeflate). Those stay upgraded; that is ordinary `brew upgrade`.
#   - build-only dependencies (rust, llvm, z3) get installed. Cleanup removes exactly the
#     formulae that were not installed before the run. Autoremove is off, because brew's
#     autoremove would also take any of the host's own orphaned dependencies with it.
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
tap="clipborg-ci/local"
name="$tap/clipborg"

export HOMEBREW_NO_AUTOREMOVE=1

work=$(mktemp -d)
brew list --formula --full-name | sort >"$work/before"
cleanup() {
    brew uninstall --force --ignore-dependencies "$name" >/dev/null 2>&1 || true
    # Only what this run added: compare against the list taken before anything was installed.
    brew list --formula --full-name | sort >"$work/after"
    added=$(comm -13 "$work/before" "$work/after")
    if [ -n "$added" ]; then
        echo "== removing what this run installed: $(echo "$added" | tr '\n' ' ')"
        # shellcheck disable=SC2086 # one formula name per word
        brew uninstall --force --ignore-dependencies $added || true
    fi
    brew untap --force "$tap" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT
cleanup_tap_only() { brew untap --force "$tap" >/dev/null 2>&1 || true; }

export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_ANALYTICS=1
export HOMEBREW_NO_ENV_HINTS=1 HOMEBREW_NO_ASK=1

# Named after the crate version, like a release tarball: Homebrew takes the formula's version
# from this name, and the test checks `clipborg --version` against it. A commit hash here
# (clipborg-22a83c9) parsed as version "9".
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
[ -n "$version" ] || {
    echo "no version in Cargo.toml" >&2
    exit 1
}
tarball="$work/clipborg-$version.tar.gz"
git -C "$root" archive --format=tar.gz --prefix=clipborg/ -o "$tarball" HEAD
sum=$(shasum -a 256 "$tarball" | cut -d' ' -f1)

# A leftover from a run that was killed before its trap ran.
cleanup_tap_only
brew tap-new --no-git "$tap" >/dev/null
formula="$(brew --repository "$tap")/Formula/clipborg.rb"
sed -e "s|^  url \".*\"|  url \"file://$tarball\"|" \
    -e "s|^  sha256 \".*\"|  sha256 \"$sum\"|" \
    "$root/packaging/homebrew/clipborg.rb" >"$formula"
grep -q "file://$tarball" "$formula" || {
    echo "the url rewrite matched nothing: has the formula's url line changed shape?" >&2
    exit 1
}

echo "== brew install --build-from-source $name"
brew install --build-from-source --verbose "$name"
echo "== brew test $name"
brew test --verbose "$name"
# --strict for style; no --online (the release url does not exist until a release does) and no
# --new (that adds checks for submitting to homebrew-core, which a tap formula is not).
echo "== brew audit --strict $name"
brew audit --strict "$name"
echo "PASS: $name installs, tests and audits clean"
