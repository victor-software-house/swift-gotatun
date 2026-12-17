#!/usr/bin/env bash
set -euo pipefail

SWIFT_DOC_TARGETS="${SWIFT_DOC_TARGETS:-}"
if [ -z "${SWIFT_DOC_TARGETS//[[:space:]]/}" ]; then
  echo "✘ SWIFT_DOC_TARGETS is unset or empty: list module names to document" >&2
  exit 1
fi

if [ "$(uname -s)" = Darwin ]; then
  docc=$(xcrun --find docc)
else
  docc=$(command -v docc) || {
    echo "✘ docc is not on the PATH" >&2
    exit 1
  }
fi

dump=$(swift package dump-symbol-graph 2>&1) || {
  printf '%s\n' "$dump" >&2
  exit 1
}
printf '%s\n' "$dump"
symbols=$(
  printf '%s\n' "$dump" |
    sed -n 's/^.*Files written to //p' |
    tail -n 1 |
    tr -d '\r'
)
if [ -z "$symbols" ] || [ ! -d "$symbols" ]; then
  echo "✘ dump-symbol-graph named no symbol graph folder: ${symbols:-none}" >&2
  exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
for target in $SWIFT_DOC_TARGETS; do
  graphs="$work/$target.symbolgraphs"
  mkdir -p "$graphs"
  cp "$symbols/$target.symbols.json" "$graphs/" 2>/dev/null || {
    echo "✘ no symbol graph for target $target in $symbols" >&2
    exit 1
  }
  cp "$symbols/$target@"*.symbols.json "$graphs/" 2>/dev/null || true
  catalog=()
  [ -d "Sources/$target/$target.docc" ] && catalog=("Sources/$target/$target.docc")
  echo "Documenting $target"
  "$docc" convert ${catalog[@]+"${catalog[@]}"} \
    --fallback-display-name "$target" \
    --fallback-bundle-identifier "$target" \
    --fallback-bundle-version 0 \
    --additional-symbol-graph-dir "$graphs" \
    --output-path "$work/$target.doccarchive" \
    --warnings-as-errors
done
