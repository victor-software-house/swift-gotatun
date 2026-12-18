# Changelog

## swift-gotatun [0.0.2](https://github.com/victor-software-house/swift-gotatun/compare/v0.0.1...v0.0.2) - 2026-12-18

- Add `x86_64-swift-linux-musl` and `aarch64-swift-linux-musl` to `CGotaTunLinux.artifactbundle` `supportedTriples` so Swift Static Linux SDK builds resolve `CGotaTunLinux` ([`aea91b8`](https://github.com/victor-software-house/swift-gotatun/commit/aea91b84b25311c0effcd8f28b37c9b16c4d245a)).

## swift-gotatun 0.0.1 - 2026-12-18

- Add initial `GotaTun` Swift package with prebuilt macOS `CGotaTun.xcframework` and Linux `CGotaTunLinux.artifactbundle` binaries backed by `gotatun-noise` and `smoltcp` ([`0335a24`](https://github.com/victor-software-house/swift-gotatun/commit/0335a247fb1981685cff576f2c338299eb132777)).
