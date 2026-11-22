#!/usr/bin/env perl
# Private-string sweep: fails if the tracked tree at HEAD, or any commit message on a
# pushable ref, carries something that identifies the machine or the person behind it.
#
#   perl scripts/check-private-strings.pl
#
# Run by the `private-content` job in .gitlab-ci.yml; runs the same way on a dev box.
#
# CI job logs are public once the mirror exists, so a finding prints WHERE it is
# (path:line, or commit SHA + message line) and WHICH rule matched — never the matched
# text. A log that quotes the leak is a second copy of the leak.
#
# Two kinds of rule:
#
# 1. SHAPES — private IPv4 ranges and home-directory paths (Linux, macOS, Windows).
#    These are generic, so the regexes can live here in the clear.
#
# 2. IDENTITIES — the private forge hostname and the mail provider of the personal
#    address. Writing those strings down here would publish exactly what this script
#    exists to keep out, so they are stored as SHA-256 digests of a lowercased token
#    and every alphanumeric token in the scanned text is hashed and compared. This file
#    therefore passes its own sweep. To add one:  printf %s token | sha256sum
#
# Exemptions are by exact VALUE, never by path. A path exemption would hide a real leak
# in that file forever; a value exemption only covers that one placeholder. The values
# below are the stand-ins the test suite and docs use for "some private address" / "some
# home directory" — clipborg's remote fetcher has to be tested refusing private
# addresses, so its tests must contain some. Anything else in those ranges still fails.
use strict;
use warnings;
use Digest::SHA qw(sha256_hex);

my %IDENTITY_SHA256 = (
    '7a54875e98dc12048559d456754375a3afeee53169411b96822eb483c5315f41' => 'private hostname',
    'b1799e6e18de8f6f7d073bff4c2d0d728b8578057b0cb36f3cbc3516396c003a' => 'personal mail provider',
);

my @SHAPES = (
    [ 'private IPv4 (10/8)',        qr/(?<![0-9.])10\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}(?![0-9])/ ],
    [ 'private IPv4 (172.16/12)',   qr/(?<![0-9.])172\.(?:1[6-9]|2[0-9]|3[01])\.[0-9]{1,3}\.[0-9]{1,3}(?![0-9])/ ],
    [ 'private IPv4 (192.168/16)',  qr/(?<![0-9.])192\.168\.[0-9]{1,3}\.[0-9]{1,3}(?![0-9])/ ],
    [ 'home directory path',        qr{/home/[A-Za-z_][A-Za-z0-9_.-]*} ],
    # macOS. Case-sensitive on purpose: lowercase /users/<id> is an everyday URL path.
    # Also catches WSL's view of a Windows profile, /mnt/c/Users/<name>.
    [ 'home directory path (macOS)', qr{/Users/[A-Za-z0-9_][A-Za-z0-9_.-]*} ],
    # Windows: any drive letter, either separator, and a doubled backslash (the escaped
    # form inside a JSON, Rust or C string). Case-insensitive, as Windows paths are.
    [ 'home directory path (Windows)', qr{(?i)(?<![a-z])[a-z]:[\\/]+users[\\/]+[a-z0-9_][a-z0-9_.-]*} ],
);

# Exact matched values that are placeholders, not anyone's real network or account.
my %PLACEHOLDER = map { $_ => 1 } qw(
    10.0.0.1
    10.1.2.3
    172.16.0.1
    192.168.1.1
    /home/u
    /home/me
    /Users/u
    /Users/me
);

# Profile directories that belong to the OS, not a person (macOS /Users/Shared, Windows
# C:\Users\Public, Default, "All Users"). Compared lowercased against the last path part.
my %SYSTEM_PROFILE = map { $_ => 1 } qw(shared public default all);

sub exempt {
    my ($label, $value) = @_;
    return 1 if $PLACEHOLDER{$value};
    return 0 unless $label =~ /^home directory path/;
    my ($name) = $value =~ m{([^\\/]+)\z};
    return $SYSTEM_PROFILE{ lc $name } ? 1 : 0;
}

my %token_hit;    # token -> identity label or '' (cache: most tokens repeat)
my $findings = 0;

sub check_line {
    my ($where, $text) = @_;
    my %rules;
    for my $s (@SHAPES) {
        my ($label, $re) = @$s;
        while ($text =~ /($re)/g) {
            $rules{$label} = 1 unless exempt($label, $1);
        }
    }
    for my $tok ($text =~ /[A-Za-z0-9]+/g) {
        next if length $tok < 4;
        my $lc = lc $tok;
        $token_hit{$lc} //= $IDENTITY_SHA256{ sha256_hex($lc) } // '';
        $rules{ $token_hit{$lc} } = 1 if $token_hit{$lc} ne '';
    }
    for my $label (sort keys %rules) {
        print "$where: $label\n";
        $findings++;
    }
}

# --- tracked tree at HEAD ------------------------------------------------------------
# `git grep` on the HEAD tree, not the working directory: untracked files (target/,
# local agent config) can never be published and need no exemption. -I skips binaries.
# -z gives "HEAD:path\0lineno\0text", so no path character can confuse the split.
open(my $tree, '-|', 'git', 'grep', '-I', '-n', '-z', '-e', '', 'HEAD', '--')
    or die "git grep: $!";
my $lines = 0;
while (my $rec = <$tree>) {
    chomp $rec;
    my ($path, $lineno, $text) = split /\0/, $rec, 3;
    next unless defined $text;
    $path =~ s/^HEAD://;
    $lines++;
    check_line("$path:$lineno", $text);
}
close($tree) or die "git grep failed\n";
die "scanned 0 lines of the tree — refusing to report clean\n" unless $lines;

# --- commit messages -----------------------------------------------------------------
# Every pushable ref. refs/spice/* is git-spice's local-only state ref; no clone can
# reach it, the same exclusion the history secret scan uses.
open(my $log, '-|', 'git', 'log', '--all', '--not', '--glob=refs/spice/*',
     '--format=%x01%H%n%B') or die "git log: $!";
my ($sha, $msgline, $commits) = ('', 0, 0);
while (my $l = <$log>) {
    chomp $l;
    if ($l =~ /^\x01([0-9a-f]{40})$/) {
        ($sha, $msgline) = ($1, 0);
        $commits++;
        next;
    }
    $msgline++;
    check_line("commit $sha message line $msgline", $l);
}
close($log) or die "git log failed\n";
die "scanned 0 commits — refusing to report clean\n" unless $commits;

print "private-strings: $lines tree lines, $commits commit messages, $findings finding(s)\n";
exit($findings ? 1 : 0);
