#!/usr/bin/env bash
set -euo pipefail

paths=()
for path in Package.swift Sources Tests; do
  [ -e "$path" ] && paths+=("$path")
done
if [ -z "${paths[*]-}" ]; then
  echo "✘ none of Package.swift, Sources and Tests exists in $PWD" >&2
  exit 1
fi
swift format format --in-place --parallel --recursive "${paths[@]}"
