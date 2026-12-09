#!/usr/bin/env bash
# Repacks the native libraries of an official openDAQ release into one archive
# per platform, in the flat layout the crate's loader expects: the core
# libraries, the flat C bindings library and the bundled modules side by side.
# They find each other there through their $ORIGIN and @loader_path search
# paths.
#
# Runs on macOS, which unpacks every package format the release uses: the
# Linux .deb packages with ar and tar, the macOS .pkg installers with pkgutil,
# and the .NET .nupkg, whose Windows libraries are the ones the Windows
# installer carries, with unzip.
#
# usage: tools/repack_native_binaries.sh PACKAGES_DIR OUTPUT_DIR

set -euo pipefail

if [ $# -ne 2 ]; then
  echo "usage: $0 PACKAGES_DIR OUTPUT_DIR" >&2
  exit 2
fi
packages="$(cd "$1" && pwd)"
mkdir -p "$2"
output="$(cd "$2" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

libraries=(daqcoretypes-64-3 daqcoreobjects-64-3 opendaq-64-3 copendaq)
modules=(ref_device_module-64-3 ref_fb_module-64-3 native_stream_cl_module-64-3)

# The file names of the libraries and modules on a platform.
file_names() {
  local prefix suffix
  case "$1" in
    linux-*) prefix=lib suffix=.so ;;
    darwin-*) prefix=lib suffix=.dylib ;;
    windows-*) prefix='' suffix=.dll ;;
  esac
  for library in "${libraries[@]}"; do echo "$prefix$library$suffix"; done
  for module in "${modules[@]}"; do echo "$prefix$module.module$suffix"; done
}

# The one package of the release for a platform.
package_for() {
  local pattern matches
  case "$1" in
    linux-x64) pattern='opendaq-*-x86_64-linux-*-release.deb' ;;
    linux-arm64) pattern='opendaq-*-armv8-linux-*-release.deb' ;;
    darwin-x64) pattern='opendaq-*-x86_64-macos-*-release.pkg' ;;
    darwin-arm64) pattern='opendaq-*-armv8-macos-*-release.pkg' ;;
    windows-x64) pattern='opendaq.net.*.nupkg' ;;
  esac
  matches="$(find "$packages" -maxdepth 1 -type f -name "$pattern")"
  if [ "$(printf '%s' "$matches" | grep -c .)" -ne 1 ]; then
    echo "Expected one package matching $pattern in $packages, found: ${matches:-none}" >&2
    exit 1
  fi
  echo "$matches"
}

: > "$output/SHA256SUMS"
for platform in linux-x64 linux-arm64 darwin-x64 darwin-arm64 windows-x64; do
  package="$(package_for "$platform")"
  unpacked="$work/unpacked/$platform"
  stage="$work/stage/$platform"
  mkdir -p "$unpacked" "$stage"

  case "$package" in
    *.deb)
      (cd "$unpacked" && ar -x "$package")
      mkdir "$unpacked/root"
      tar -xf "$(find "$unpacked" -maxdepth 1 -name 'data.tar.*')" -C "$unpacked/root"
      ;;
    *.pkg)
      rmdir "$unpacked"
      pkgutil --expand-full "$package" "$unpacked"
      ;;
    *.nupkg)
      unzip -q "$package" 'runtimes/win-x64/native/*' -d "$unpacked"
      ;;
  esac

  while IFS= read -r name; do
    found="$(find "$unpacked" -type f -name "$name")"
    if [ "$(printf '%s' "$found" | grep -c .)" -ne 1 ]; then
      echo "Expected one $name in ${package##*/}, found: ${found:-none}" >&2
      exit 1
    fi
    cp "$found" "$stage/"
  done < <(file_names "$platform")

  archive="opendaq-bin-$platform.tar.gz"
  COPYFILE_DISABLE=1 tar --no-mac-metadata -czf "$output/$archive" -C "$stage" .
  (cd "$output" && shasum -a 256 "$archive" >> SHA256SUMS)
  echo "$archive from ${package##*/}:"
  tar -tzf "$output/$archive" | sed 's|^\./||; /^$/d; s|^|  |'
done
