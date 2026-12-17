# AGENTS.md

`swift-gotatun` packages Rust `gotatun-noise` (`aws-lc-rs`) and `smoltcp` behind a C interface (`core/`) and a Swift 6.4 strict-memory-safety wrapper (`Sources/GotaTun/`).

## Build and verify

- `mise run check` runs `swift:build`, `swift:test`, `release:check`, and `check:repo`.
- `mise run rust-xcframework:build` builds `build/core/CGotaTun.xcframework.zip` on macOS arm64.
- `core/` builds with `cargo build --release --locked` under Rust `1.100.0`.
- Keep `GotaTunConfig` redacted: private keys and preshared keys must never appear in `description`, `debugDescription`, or error messages.
