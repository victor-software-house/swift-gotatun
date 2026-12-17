#!/usr/bin/env nu

def frontmatter-matches [content: string, levels_re: string]: nothing -> list<string> {
    mut fence = 0
    mut hits = []
    for line in ($content | lines) {
        if $line =~ '^---\s*$' {
            $fence += 1
            continue
        }
        if $fence == 1 and ($line =~ $levels_re) {
            $hits = ($hits | append $line)
        }
    }
    $hits
}

def main [] {
    if (^git rev-parse --is-shallow-repository | str trim) == "true" {
        ^git fetch --quiet --unshallow --tags origin
    }

    let tags = (
        ^git tag --list 'v[0-9]*.[0-9]*.[0-9]*' --sort=-v:refname
        | lines
        | where {|t| $t =~ '^v[0-9]+\.[0-9]+\.[0-9]+$' }
    )
    if ($tags | is-empty) {
        print "notice: no v<major>.<minor>.<patch> tag exists; nothing to compare"
        exit 0
    }
    let tag = $tags | first

    print $"Comparing the API with ($tag)"
    let diag = ^swift package diagnose-api-breaking-changes $tag | complete
    if not ($diag.stdout | is-empty) {
        print --no-newline $diag.stdout
    }
    if not ($diag.stderr | is-empty) {
        print --stderr --no-newline $diag.stderr
    }
    if $diag.exit_code == 0 {
        exit 0
    }
    let combined = $diag.stdout + $diag.stderr
    if not ($combined | str contains "API breakage") {
        print --stderr "✘ diagnose-api-breaking-changes failed without reporting an API breakage"
        exit 1
    }

    let parsed = $tag | parse -r '^v(?<major>[0-9]+)\.(?<minor>[0-9]+)\.(?<patch>[0-9]+)$' | first
    let tag_major = $parsed.major | into int
    let tag_minor = $parsed.minor | into int
    let levels = if $tag_major == 0 { "minor|major" } else { "major" }
    let levels_re = ':\s*"?(' + $levels + ')"?\s*$'

    let fragments = ^git ls-files -- '.changeset/*.md' | lines | where {|f| not ($f | is-empty) and ($f | path exists) }
    mut declared = []
    for fragment in $fragments {
        for matched in (frontmatter-matches (open --raw $fragment) $levels_re) {
            $declared = ($declared | append $"($fragment): ($matched)")
        }
    }
    if not ($declared | is-empty) {
        print "The next release allows the break, by:"
        for line in $declared {
            print $line
        }
        exit 0
    }

    if ("VERSION" | path exists) {
        let version = open --raw "VERSION" | str trim
        let v_parsed = $version | parse -r '^(?<major>[0-9]+)\.(?<minor>[0-9]+)\.'
        if ($v_parsed | is-empty) {
            print --stderr $"✘ VERSION does not start with <major>.<minor>.: ($version)"
            exit 1
        }
        let v = $v_parsed | first
        let major = $v.major | into int
        let minor = $v.minor | into int
        if ($major > $tag_major) or ($tag_major == 0 and $major == 0 and $minor > $tag_minor) {
            print $"The next release allows the break: VERSION is ($version), past ($tag)"
            exit 0
        }
    }

    print --stderr $"✘ API breaks since ($tag); add a .changeset fragment at ($levels) or restore the API"
    exit 1
}
