#!/usr/bin/env nu
# Shared test runner for `swift:testing` tasks.
# Reads `SWIFT_PACKAGE_PATH`, `SWIFT_BUILD_ARGS`, and `SWIFT_TEST_ARGS`.
# Takes `--filter` and `--skip` flags.

def split-words [raw: string]: nothing -> list<string> {
    let trimmed = $raw | str trim
    if ($trimmed | is-empty) {
        []
    } else {
        $trimmed | split row -r '\s+' | where {|w| not ($w | is-empty) }
    }
}

def main [] {
    let pkg_path = $env.SWIFT_PACKAGE_PATH? | default ""
    let pkg_args = if ($pkg_path | is-empty) { [] } else { ["--package-path" $pkg_path] }

    # Hash Swift inputs and dependencies so cached builds skip unchanged files
    # even after checkout resets timestamps.
    let build_args = ["-Xswiftc" "-enable-incremental-file-hashing"] ++ (split-words ($env.SWIFT_BUILD_ARGS? | default ""))
    let test_args = split-words ($env.SWIFT_TEST_ARGS? | default "")

    let usage_filter = $env.usage_filter? | default ""
    let usage_skip = $env.usage_skip? | default ""

    let filter_args = if ($usage_filter | is-empty) { [] } else { ["--filter" $usage_filter] }
    let skip_args = if ($usage_skip | is-empty) { [] } else { ["--skip" $usage_skip] }

    ^swift test ...$pkg_args ...$build_args ...$test_args ...$filter_args ...$skip_args
}
