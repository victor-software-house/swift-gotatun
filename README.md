# swift-gotatun

Userspace WireGuard and TCP/IP stack for Swift on macOS arm64 and Linux x86_64.
The core static library compiles Mullvad's `gotatun-noise` (`aws-lc-rs` crypto) and `smoltcp` (`Medium::Ip`, TCP CUBIC, UDP) with a minimal C interface (`CGotaTun`).

## Features

- Zero virtual network interfaces (`utun`), route mutations, or global DNS changes.
- Non-blocking `socketpair` file descriptor bridge (`dialTCPFileDescriptor`) for SwiftNIO.
- Async in-tunnel UDP exchange (`exchangeUDP`) for in-tunnel DNS queries.
- Dual-stack IPv4 and IPv6 inner tunnel addresses plus preshared key support.
- Prebuilt static archives for macOS arm64 (`CGotaTun.xcframework.zip`) and Linux (`CGotaTunLinux.artifactbundle.zip`) so consumers need no Rust toolchain.

## License

MPL-2.0.
