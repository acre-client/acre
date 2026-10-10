#!/bin/sh
# acre dist build -- items SHARE1 / LOGQ1 / DIST1: builds the stripped release exe of the client and
# copies it, with a VERSION.txt, into a dist folder.
#
#   sh tools/build-release.sh           # from anywhere; re-run after any change for a fresh copy
#
# What it does, every run:
#   1. builds `acre` with cargo's `dist` profile (`Cargo.toml`: the release build,
#      `strip = true`, `debug = false`) -- its own target folder, `target/dist/` --
#      and the `dist` cargo feature (`crates/acre/Cargo.toml`), set by NOTHING else:
#      item LOGQ1, the dist exe writes no console log unless started with `--log` (every
#      other build logs by default); the log and the `--capture` files go to
#      `<user folder>\acre-debug\` (normally `Documents\Asheron's Call\acre-debug\`);
#   2. remaps the local source paths out of the exe (`--remap-path-prefix` for the user
#      profile, the cargo home, the rustup home and the repo root) through
#      CARGO_ENCODED_RUSTFLAGS for THIS build only -- no global cargo config, so every other
#      build is untouched (and a space in the path survives: plain RUSTFLAGS splits on it);
#   3. copies the exe to `<repo>/../dist/acre.exe` (the folder is created when absent; it
#      sits beside the repo, never in it) -- or, item PUB4, to `$ACRE_DIST_DIR/acre.exe` when
#      that is set (relative to the working directory; the public repo's release workflow
#      points it inside the checkout) -- and writes `VERSION.txt` beside it: the short sha, the
#      date, and `-dirty` when the tree had tracked changes the commit does not hold (the
#      same rule `acre/build.rs` uses for the debug line's build);
#   4. prints both paths.
#
# No tests, no login: what the exe does is the client's; this only packages it.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
if [ -n "${ACRE_DIST_DIR:-}" ]; then
    mkdir -p "$ACRE_DIST_DIR"
    dist=$(cd "$ACRE_DIST_DIR" && pwd)
else
    dist="$(cd "$repo/.." && pwd)/dist"
fi

# Windows form for rustc (it sees drive-letter paths); a non-Windows shell keeps its own.
winpath() {
    if command -v cygpath >/dev/null 2>&1; then cygpath -w "$1"; else printf '%s\n' "$1"; fi
}

profile=${USERPROFILE:-${HOME:-}}
cargo_home=${CARGO_HOME:-$profile/.cargo}
rustup_home=${RUSTUP_HOME:-$profile/.rustup}

# rustc applies the LAST matching prefix: broadest first, the repo root last.
sep=$(printf '\037')
flags=""
add_remap() {
    [ -n "$1" ] || return 0
    w=$(winpath "$1")
    if [ -z "$flags" ]; then flags="--remap-path-prefix=$w=$2"; else flags="$flags$sep--remap-path-prefix=$w=$2"; fi
}
add_remap "$profile" "~"
add_remap "$cargo_home" "cargo"
add_remap "$rustup_home" "rustup"
add_remap "$repo" "acre"

echo "dist build: cargo build --profile dist --features dist -p acre --bin acre (paths remapped)"
(cd "$repo" && CARGO_ENCODED_RUSTFLAGS="$flags" cargo build --profile dist --features dist -p acre --bin acre)

exe="$repo/target/dist/acre.exe"
[ -f "$exe" ] || exe="$repo/target/dist/acre"
[ -f "$exe" ] || { echo "dist build: no exe at $repo/target/dist/" >&2; exit 1; }

sha=$(git -C "$repo" rev-parse --short=7 HEAD)
dirty=""
git -C "$repo" diff --quiet HEAD -- . || dirty="-dirty"

mkdir -p "$dist"
cp "$exe" "$dist/"
printf '%s%s %s\n' "$sha" "$dirty" "$(date +%Y-%m-%d)" > "$dist/VERSION.txt"

echo "dist build: $(winpath "$dist/$(basename "$exe")")"
echo "dist build: $(winpath "$dist/VERSION.txt") -- $(cat "$dist/VERSION.txt")"
