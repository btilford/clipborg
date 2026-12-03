# Homebrew formula for clipborg: the daemon/CLI/TUI and the clipborg-gui popup, built from source.
#
# This file is the source of truth. A release copies it into the tap repository with `url` and
# `sha256` set to that release's tarball; CI (`brew:formula` in .gitlab-ci.yml) installs it from
# the commit under test instead, by rewriting both to a `git archive` of HEAD. The values below
# are what a release overwrites, so they only have to have the right shape.
#
# Built from source, not bottled: no Mac builds bottles yet. `brew install` therefore compiles the
# whole GPUI tree, which takes several minutes.
#
# The daemon runs as a bare binary under `brew services`. macOS ties a permission grant
# (Accessibility, for window titles) to the binary, and a Cellar path changes on every upgrade,
# so a grant does not survive one. packaging/macos/bundle.sh builds the .app that fixes this; a
# cask built from it is the long-term answer.
class Clipborg < Formula
  desc "Clipboard history daemon, CLI, TUI and popup with source-app attribution"
  homepage "https://github.com/btilford/clipborg"
  url "https://github.com/btilford/clipborg/archive/refs/tags/v0.1.0.tar.gz"
  sha256 "0000000000000000000000000000000000000000000000000000000000000000"
  license "MIT"
  head "https://github.com/btilford/clipborg.git", branch: "master"

  depends_on "pkgconf" => :build
  depends_on "rust" => :build
  # clipborg-gui's media player (the default `media` feature). Homebrew's gstreamer formula
  # carries the base and good plugin sets, which is what playback needs.
  depends_on "gstreamer"
  depends_on :macos

  def install
    system "cargo", "install", *std_cargo_args(path: ".")
    system "cargo", "install", *std_cargo_args(path: "crates/clipborg-gui")
  end

  service do
    run [opt_bin/"clipborg", "daemon"]
    keep_alive true
    process_type :interactive
    log_path var/"log/clipborg.log"
    error_log_path var/"log/clipborg.log"
  end

  def caveats
    <<~EOS
      Start the clipboard daemon now and at every login:
        brew services start clipborg

      Open the popup with `clipborg-gui`; bind it to a hotkey in your window manager or
      launcher. `clipborg tui` is the terminal interface.

      Window titles need the Accessibility permission for #{opt_bin}/clipborg
      (System Settings → Privacy & Security → Accessibility). Upgrades change the binary,
      so macOS may ask again after `brew upgrade`.
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/clipborg --version")
    assert_match "usage: clipborg-gui", shell_output("#{bin}/clipborg-gui --help")

    # A scratch config and database: opens and migrates SQLite, then lists the empty history.
    (testpath/"config.toml").write <<~TOML
      [storage]
      db_path = "#{testpath}/db.sqlite3"
      image_dir = "#{testpath}/images"
    TOML
    with_env(CLIPBORG_CONFIG: testpath/"config.toml") do
      system bin/"clipborg", "list"
    end
    assert_path_exists testpath/"db.sqlite3"
  end
end
