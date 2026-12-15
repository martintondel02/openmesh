#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Package one PlatformIO board build into the artefact names the web flasher
# (apps/flasher) and the Linux CLI (tools/flash/openmesh-flash) expect.
#
# Usage: package_images.sh <platformio-env> <build-dir> <out-dir>
#
# nRF52 (Adafruit UF2 bootloader): firmware.hex -> openmesh-<env>.uf2 through the
# framework's uf2conv.py (family id 0xADA52840), plus the nrfutil DFU zip.
# ESP32-S3: bootloader/partitions/app from the build plus boot_app0 from the
# Arduino framework, merged into openmesh-heltec_tracker-full.bin at offset 0.
# Every emitted file gets a .sha256 sidecar and the board gets SHA256SUMS-<env>.txt;
# the release workflow additionally publishes the aggregate SHA256SUMS.txt.
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: $0 <platformio-env> <build-dir> <out-dir>" >&2
  exit 2
fi
env_name="$1"
build_dir="$2"
out_dir="$3"
mkdir -p "$out_dir"

find_tool() {
  # find_tool <name> <fallback-search-root>
  # -print -quit avoids a find|head pipeline, whose SIGPIPE would abort under `set -o pipefail`
  # on runners with a large PlatformIO package cache.
  local name="$1" root="${2:-$HOME/.platformio}"
  find "$root" -name "$name" -type f -print -quit 2>/dev/null || true
}

uf2conv="$(find_tool uf2conv.py "$HOME/.platformio/packages/framework-arduinoadafruitnrf52")"
esptool="$(find_tool esptool.py "$HOME/.platformio/packages/tool-esptoolpy")"
boot_app0="$(find_tool boot_app0.bin "$HOME/.platformio/packages/framework-arduinoespressif32")"

case "$env_name" in
  t1000e|rak4631_solar|seeed_solar)
    test -f "$build_dir/firmware.hex" || { echo "missing $build_dir/firmware.hex" >&2; exit 1; }
    test -n "$uf2conv" || { echo "uf2conv.py not found (Adafruit nRF52 framework package)" >&2; exit 1; }
    python3 "$uf2conv" "$build_dir/firmware.hex" -c -o "$out_dir/openmesh-$env_name.uf2" -f 0xADA52840
    if [ -f "$build_dir/firmware.zip" ]; then
      cp "$build_dir/firmware.zip" "$out_dir/openmesh-$env_name-dfu.zip"
    fi
    if [ -f "$build_dir/firmware.hex" ]; then
      cp "$build_dir/firmware.hex" "$out_dir/openmesh-$env_name.hex"
    fi
    ;;
  heltec_tracker)
    for f in bootloader.bin partitions.bin firmware.bin; do
      test -f "$build_dir/$f" || { echo "missing $build_dir/$f" >&2; exit 1; }
    done
    test -n "$boot_app0" || { echo "boot_app0.bin not found (Arduino ESP32 framework package)" >&2; exit 1; }
    test -n "$esptool" || { echo "esptool.py not found (PlatformIO tool-esptoolpy or pip esptool)" >&2; exit 1; }
    cp "$build_dir/bootloader.bin" "$out_dir/openmesh-$env_name-bootloader.bin"
    cp "$build_dir/partitions.bin" "$out_dir/openmesh-$env_name-partitions.bin"
    cp "$build_dir/firmware.bin" "$out_dir/openmesh-$env_name-app.bin"
    python3 "$esptool" --chip esp32s3 merge_bin \
      -o "$out_dir/openmesh-$env_name-full.bin" \
      --flash_mode dio --flash_freq 80m --flash_size 8MB \
      0x0 "$build_dir/bootloader.bin" \
      0x8000 "$build_dir/partitions.bin" \
      0xe000 "$boot_app0" \
      0x10000 "$build_dir/firmware.bin"
    ;;
  *)
    echo "unsupported board env: $env_name" >&2
    exit 2
    ;;
esac

# Per-file .sha256 sidecars (tools/flash/openmesh-flash verifies <artifact>.sha256).
( cd "$out_dir"
  for f in openmesh-"$env_name"*; do
    case "$f" in *.sha256|SHA256SUMS-*) continue ;; esac
    [ -f "$f" ] || continue
    sha256sum "$f" | cut -d' ' -f1 > "$f.sha256"
  done
  sha256sum openmesh-"$env_name"* 2>/dev/null | grep -v -e '\.sha256$' -e 'SHA256SUMS-' > "SHA256SUMS-$env_name.txt" || true
  ls -l openmesh-"$env_name"* "SHA256SUMS-$env_name.txt"
)
