#!/usr/bin/env bash
# Builds core/ for Linux x86_64 (glibc and, when the target is available, musl)
# and packages build/core/CGotaTunLinux.artifactbundle.zip.
set -euo pipefail

if [ "$(uname -s)" != Linux ]; then
  echo "build-linux-artifactbundle.sh runs on Linux only." >&2
  exit 1
fi

root=${MISE_PROJECT_ROOT:-$(pwd)}
crate_dir=$root/core
out=$root/build/core
bundle=$out/CGotaTunLinux.artifactbundle

rm -rf "$bundle" "$out/CGotaTunLinux.artifactbundle.zip"
mkdir -p "$bundle/include" "$bundle/x86_64-unknown-linux-gnu"

cd "$crate_dir"
cargo build --release --locked --target x86_64-unknown-linux-gnu
cp "$crate_dir/target/x86_64-unknown-linux-gnu/release/libCGotaTun.a" \
  "$bundle/x86_64-unknown-linux-gnu/libCGotaTun.a"

have_musl=0
if command -v rustup >/dev/null 2>&1 && rustup target add x86_64-unknown-linux-musl >/dev/null 2>&1; then
  if cargo build --release --locked --target x86_64-unknown-linux-musl; then
    mkdir -p "$bundle/x86_64-unknown-linux-musl"
    cp "$crate_dir/target/x86_64-unknown-linux-musl/release/libCGotaTun.a" \
      "$bundle/x86_64-unknown-linux-musl/libCGotaTun.a"
    have_musl=1
  fi
fi

cp "$crate_dir/include/CGotaTun.h" "$bundle/include/CGotaTun.h"
printf 'module CGotaTunLinux {\n  header "CGotaTun.h"\n  export *\n}\n' >"$bundle/include/module.modulemap"

gnu_variant='{"path":"x86_64-unknown-linux-gnu/libCGotaTun.a","supportedTriples":["x86_64-unknown-linux-gnu"],"staticLibraryMetadata":{"headerPaths":["include"],"moduleMapPath":"include/module.modulemap"}}'
if [ "$have_musl" = "1" ]; then
  musl_variant='{"path":"x86_64-unknown-linux-musl/libCGotaTun.a","supportedTriples":["x86_64-unknown-linux-musl","x86_64-swift-linux-musl"],"staticLibraryMetadata":{"headerPaths":["include"],"moduleMapPath":"include/module.modulemap"}}'
  variants="$gnu_variant,$musl_variant"
else
  variants="$gnu_variant"
fi

printf '{"schemaVersion":"1.0","artifacts":{"CGotaTunLinux":{"type":"staticLibrary","version":"0.1.0","variants":[%s]}}}\n' \
  "$variants" >"$bundle/info.json"

cd "$out"
zip -qr CGotaTunLinux.artifactbundle.zip CGotaTunLinux.artifactbundle
sha256sum CGotaTunLinux.artifactbundle.zip | cut -d' ' -f1 >"$out/linux-checksum.txt"
stat -c '%s' CGotaTunLinux.artifactbundle.zip >"$out/linux-size.txt"
echo "linux_have_musl=$have_musl"
echo "linux_checksum=$(cat "$out/linux-checksum.txt")"
echo "linux_size=$(cat "$out/linux-size.txt")"
