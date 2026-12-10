#!/usr/bin/env bash
# Package an already built release binary into the archive a GitHub Release carries.
# Usage: scripts/package-release.sh <target> [out-dir]
#   e.g. cargo build --release --locked --target aarch64-apple-darwin
#        scripts/package-release.sh aarch64-apple-darwin dist
# Reads  target/<target>/release/neonhive (neonhive.exe for a Windows target).
# Writes <out-dir>/neonhive-<target>.tar.gz (.zip for a Windows target), holding one
# directory neonhive-<target>/ with the binary, README.md, LICENSE and CHANGELOG.md.
# The name carries no version, so releases/latest/download/<name> always works.
# Prints the archive path. Checksums are written later, over all archives at once
# (see the "upload binaries" job in .github/workflows/release.yml).
# Relative paths (out-dir, TARGET_DIR) resolve against the directory you run it from.
# Env: TARGET_DIR overrides the cargo target directory (default: target/ in the repository).
set -euo pipefail

target="${1:?usage: package-release.sh <target> [out-dir]}"
out_dir="${2:-dist}"
target_dir="${TARGET_DIR:-}"

fail() {
  echo "::error title=Package::$*" >&2
  exit 1
}

# The target becomes a file name; refuse anything that is not a plain triple.
[[ "$target" =~ ^[a-z0-9_]+(-[a-z0-9_]+)+$ ]] ||
  fail "Target '${target}' does not look like a Rust target triple."

# Make both paths absolute before the cd below changes what a relative path means.
[[ "$out_dir" == /* ]] || out_dir="${PWD}/${out_dir}"
if [[ -n "$target_dir" && "$target_dir" != /* ]]; then
  target_dir="${PWD}/${target_dir}"
fi

cd "$(dirname "${BASH_SOURCE[0]}")/.."
target_dir="${target_dir:-${PWD}/target}"

exe=neonhive
[[ "$target" == *windows* ]] && exe=neonhive.exe
binary="${target_dir}/${target}/release/${exe}"
[[ -f "$binary" ]] ||
  fail "${binary} does not exist. Build it first: cargo build --release --locked --target ${target}"

name="neonhive-${target}"
mkdir -p "$out_dir"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

mkdir "$stage/$name"
cp "$binary" "$stage/$name/$exe"
cp README.md LICENSE CHANGELOG.md "$stage/$name/"

if [[ "$target" == *windows* ]]; then
  archive="${out_dir}/${name}.zip"
  rm -f "$archive"
  # GitHub's Windows runners have 7z but no zip; other systems usually have zip.
  if command -v 7z > /dev/null 2>&1; then
    (cd "$stage" && 7z a -tzip -bso0 -bsp0 "$archive" "$name")
  elif command -v zip > /dev/null 2>&1; then
    (cd "$stage" && zip -q -r "$archive" "$name")
  else
    fail "Neither 7z nor zip is on PATH; cannot write ${archive}."
  fi
else
  archive="${out_dir}/${name}.tar.gz"
  chmod 755 "$stage/$name/$exe"
  # COPYFILE_DISABLE keeps macOS tar from adding ._ files for extended attributes.
  COPYFILE_DISABLE=1 tar -czf "$archive" -C "$stage" "$name"
fi

echo "$archive"
