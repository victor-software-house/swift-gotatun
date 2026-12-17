#!/usr/bin/env bash
# Compiles core/ as an arm64 static library for macOS
# 26.0+ and packages CGotaTun.xcframework.zip.
# The output sits in build/core/: the zip, its checksum,
# its byte size, and an empty notes.md for post-build tasks.
set -euo pipefail

if [ "$(uname -s)" != Darwin ]; then
  echo "rust-xcframework:build links with Xcode, so it runs on macOS only." >&2
  exit 1
fi

root=${MISE_PROJECT_ROOT:?}
crate_dir=$root/core
out=$root/build/core
module=CGotaTun
target=aarch64-apple-darwin
export MACOSX_DEPLOYMENT_TARGET=26.0

rm -rf "$out"
mkdir -p "$out/headers"
: >"$out/notes.md"

cd "$crate_dir"
cargo build --release --locked --target "$target"

archive="$crate_dir/target/$target/release/lib${module}.a"
if [ ! -f "$archive" ]; then
  archive="$(find "$crate_dir/target/$target/release" -maxdepth 1 -name 'lib*.a' | head -n 1)"
fi
if [ -z "$archive" ] || [ ! -f "$archive" ]; then
  echo "No static library found under $crate_dir/target/$target/release." >&2
  exit 1
fi

cp "$archive" "$out/lib${module}.a"

header_src="${RUST_XCFRAMEWORK_HEADER:-$crate_dir/include/${module}.h}"
if [ -f "$header_src" ]; then
  cp "$header_src" "$out/headers/${module}.h"
else
  echo "Header not found: $header_src (set RUST_XCFRAMEWORK_HEADER)." >&2
  exit 1
fi

cat >"$out/headers/module.modulemap" <<MODULEMAP
module $module {
  header "$module.h"
  export *
}
MODULEMAP

xcodebuild -create-xcframework \
  -library "$out/lib${module}.a" \
  -headers "$out/headers" \
  -output "$out/${module}.xcframework"
ditto -c -k --keepParent "$out/${module}.xcframework" "$out/${module}.xcframework.zip"

checksum=$(swift package compute-checksum "$out/${module}.xcframework.zip")
size=$(stat -f %z "$out/${module}.xcframework.zip")
printf '%s\n' "$checksum" >"$out/checksum.txt"
printf '%s\n' "$size" >"$out/size.txt"
echo "checksum=$checksum"
echo "size=$size"
