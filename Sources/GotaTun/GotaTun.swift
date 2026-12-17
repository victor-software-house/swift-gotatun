#if os(macOS)
import CGotaTun
#elseif os(Linux)
import CGotaTunLinux
#endif
import Foundation

/// Errors thrown by `GotaTunTunnel` and `GotaTunStream`.
/// Error strings never contain private keys or preshared keys.
public struct GotaTunError: Error, Sendable, Equatable, CustomStringConvertible {
    public let description: String

    public init(_ description: String) {
        self.description = description
    }
}

/// Configuration for one userspace WireGuard tunnel backed by `gotatun` and `smoltcp`.
/// Printing a configuration never exposes private or preshared key material.
public struct GotaTunConfig: Sendable, Equatable, CustomStringConvertible, CustomDebugStringConvertible {
    public var privateKey: Data
    public var peerPublicKey: Data
    public var presharedKey: Data?
    public var endpointHost: String
    public var endpointPort: UInt16
    public var localIPv4: String?
    public var localIPv6: String?
    public var mtu: UInt16
    public var keepaliveSeconds: UInt16
    public var tcpBufferKiB: UInt32

    public init(
        privateKey: Data,
        peerPublicKey: Data,
        presharedKey: Data? = nil,
        endpointHost: String,
        endpointPort: UInt16,
        localIPv4: String? = nil,
        localIPv6: String? = nil,
        mtu: UInt16 = 1420,
        keepaliveSeconds: UInt16 = 0,
        tcpBufferKiB: UInt32 = 256
    ) {
        self.privateKey = privateKey
        self.peerPublicKey = peerPublicKey
        self.presharedKey = presharedKey
        self.endpointHost = endpointHost
        self.endpointPort = endpointPort
        self.localIPv4 = localIPv4
        self.localIPv6 = localIPv6
        self.mtu = mtu
        self.keepaliveSeconds = keepaliveSeconds
        self.tcpBufferKiB = tcpBufferKiB
    }

    public init(
        privateKeyBase64: String,
        peerPublicKeyBase64: String,
        presharedKeyBase64: String? = nil,
        endpointHost: String,
        endpointPort: UInt16,
        localIPv4: String? = nil,
        localIPv6: String? = nil,
        mtu: UInt16 = 1420,
        keepaliveSeconds: UInt16 = 0,
        tcpBufferKiB: UInt32 = 256
    ) throws {
        guard let priv = Data(base64Encoded: privateKeyBase64.trimmingCharacters(in: .whitespacesAndNewlines)),
              priv.count == 32
        else {
            throw GotaTunError("private key must decode to 32 bytes")
        }
        guard let pub = Data(base64Encoded: peerPublicKeyBase64.trimmingCharacters(in: .whitespacesAndNewlines)),
              pub.count == 32
        else {
            throw GotaTunError("peer public key must decode to 32 bytes")
        }
        var psk: Data?
        if let rawPsk = presharedKeyBase64?.trimmingCharacters(in: .whitespacesAndNewlines), !rawPsk.isEmpty {
            guard let decoded = Data(base64Encoded: rawPsk), decoded.count == 32 else {
                throw GotaTunError("preshared key must decode to 32 bytes")
            }
            psk = decoded
        }
        self.init(
            privateKey: priv,
            peerPublicKey: pub,
            presharedKey: psk,
            endpointHost: endpointHost,
            endpointPort: endpointPort,
            localIPv4: localIPv4,
            localIPv6: localIPv6,
            mtu: mtu,
            keepaliveSeconds: keepaliveSeconds,
            tcpBufferKiB: tcpBufferKiB
        )
    }

    public var description: String {
        let v4 = localIPv4 ?? "-"
        let v6 = localIPv6 ?? "-"
        return "GotaTunConfig(endpoint: \(endpointHost):\(endpointPort), ipv4: \(v4), ipv6: \(v6), mtu: \(mtu), hasPsk: \(presharedKey != nil))"
    }

    public var debugDescription: String { description }
}

/// Snapshot of live WireGuard tunnel counters.
public struct GotaTunStats: Sendable, Equatable {
    public var txBytes: UInt64
    public var rxBytes: UInt64
    public var lastHandshakeAgeMilliseconds: Int64?
    public var activeStreams: UInt32
    public var lastRTTMilliseconds: Int32?

    public init(
        txBytes: UInt64 = 0,
        rxBytes: UInt64 = 0,
        lastHandshakeAgeMilliseconds: Int64? = nil,
        activeStreams: UInt32 = 0,
        lastRTTMilliseconds: Int32? = nil
    ) {
        self.txBytes = txBytes
        self.rxBytes = rxBytes
        self.lastHandshakeAgeMilliseconds = lastHandshakeAgeMilliseconds
        self.activeStreams = activeStreams
        self.lastRTTMilliseconds = lastRTTMilliseconds
    }
}

/// Curve25519 helpers for WireGuard key handling.
public enum GotaTunKeys {
    /// Derives the 32-byte Curve25519 public key for a 32-byte private key.
    public static func publicKey(fromPrivateKey privateKey: Data) throws -> Data {
        guard privateKey.count == 32 else {
            throw GotaTunError("private key must be 32 bytes")
        }
        var out = Data(count: 32)
        unsafe privateKey.withUnsafeBytes { privRaw in
            unsafe out.withUnsafeMutableBytes { outRaw in
                let privPtr = unsafe privRaw.baseAddress!.assumingMemoryBound(to: UInt8.self)
                let outPtr = unsafe outRaw.baseAddress!.assumingMemoryBound(to: UInt8.self)
                unsafe gotatun_x25519_public_key(privPtr, outPtr)
            }
        }
        return out
    }
}

private final class DialFdContinuationBox: @unchecked Sendable {
    let continuation: CheckedContinuation<Int32, any Error>
    init(_ continuation: CheckedContinuation<Int32, any Error>) {
        self.continuation = continuation
    }
}

private final class UdpContinuationBox: @unchecked Sendable {
    let continuation: CheckedContinuation<Data, any Error>
    init(_ continuation: CheckedContinuation<Data, any Error>) {
        self.continuation = continuation
    }
}

private func dialFdTrampoline(
    ctx: UnsafeMutableRawPointer?,
    fd: Int32,
    errMsg: UnsafePointer<CChar>?
) {
    guard let ctx = unsafe ctx else { return }
    let box = unsafe Unmanaged<DialFdContinuationBox>.fromOpaque(ctx).takeRetainedValue()
    if fd >= 0 {
        box.continuation.resume(returning: fd)
    } else {
        let message = unsafe errMsg.map { unsafe String(cString: $0) } ?? "dial failed"
        box.continuation.resume(throwing: GotaTunError(message))
    }
}

private func udpTrampoline(
    ctx: UnsafeMutableRawPointer?,
    resp: UnsafePointer<UInt8>?,
    respLen: Int,
    errMsg: UnsafePointer<CChar>?
) {
    guard let ctx = unsafe ctx else { return }
    let box = unsafe Unmanaged<UdpContinuationBox>.fromOpaque(ctx).takeRetainedValue()
    if respLen >= 0 {
        if let ptr = unsafe resp, respLen > 0 {
            let data = unsafe Data(bytes: ptr, count: respLen)
            box.continuation.resume(returning: data)
        } else {
            box.continuation.resume(returning: Data())
        }
    } else {
        let message = unsafe errMsg.map { unsafe String(cString: $0) } ?? "udp exchange failed"
        box.continuation.resume(throwing: GotaTunError(message))
    }
}

/// Thread-safe handle to a userspace WireGuard tunnel backed by `gotatun` and `smoltcp`.
@safe public final class GotaTunTunnel: @unchecked Sendable {
    private let lock = NSLock()
    private var handle: OpaquePointer?

    public init(config: GotaTunConfig) throws {
        guard config.privateKey.count == 32 else {
            throw GotaTunError("private key must be 32 bytes")
        }
        guard config.peerPublicKey.count == 32 else {
            throw GotaTunError("peer public key must be 32 bytes")
        }
        if let psk = config.presharedKey, psk.count != 32 {
            throw GotaTunError("preshared key must be 32 bytes")
        }
        guard (config.localIPv4 != nil && !(config.localIPv4?.isEmpty ?? true))
            || (config.localIPv6 != nil && !(config.localIPv6?.isEmpty ?? true))
        else {
            throw GotaTunError("at least one local IPv4 or IPv6 address is required")
        }

        var cConfig = unsafe gotatun_config_t()
        unsafe withUnsafeMutableBytes(of: &cConfig.private_key) { dst in
            _ = unsafe config.privateKey.copyBytes(to: dst)
        }
        unsafe withUnsafeMutableBytes(of: &cConfig.peer_public_key) { dst in
            _ = unsafe config.peerPublicKey.copyBytes(to: dst)
        }
        if let psk = config.presharedKey {
            unsafe withUnsafeMutableBytes(of: &cConfig.preshared_key) { dst in
                _ = unsafe psk.copyBytes(to: dst)
            }
            unsafe cConfig.has_preshared_key = 1
        }
        unsafe cConfig.endpoint_port = config.endpointPort
        unsafe cConfig.mtu = config.mtu
        unsafe cConfig.keepalive_secs = config.keepaliveSeconds
        unsafe cConfig.tcp_buf_kb = config.tcpBufferKiB

        var errBuf = [CChar](repeating: 0, count: 256)
        let created: OpaquePointer? = config.endpointHost.withCString { hostPtr in
            unsafe withOptionalCString(config.localIPv4) { v4Ptr in
                unsafe withOptionalCString(config.localIPv6) { v6Ptr in
                    var cfg = unsafe cConfig
                    unsafe cfg.endpoint_host = hostPtr
                    unsafe cfg.local_ipv4 = v4Ptr
                    unsafe cfg.local_ipv6 = v6Ptr
                    return errBuf.withUnsafeMutableBufferPointer { buf in
                        unsafe gotatun_tunnel_new(&cfg, buf.baseAddress, buf.count)
                    }
                }
            }
        }

        guard let created = unsafe created else {
            let message = errBuf.withUnsafeBufferPointer { buf -> String in
                guard let base = buf.baseAddress else { return "failed to create tunnel" }
                return unsafe String(cString: base)
            }
            throw GotaTunError(message.isEmpty ? "failed to create tunnel" : message)
        }
        unsafe handle = created
    }

    deinit {
        close()
    }

    /// Closes the tunnel, stops the reactor thread, and releases tunnel memory.
    public func close() {
        let toFree: OpaquePointer?
        lock.lock()
        unsafe toFree = handle
        unsafe handle = nil
        lock.unlock()
        if let toFree = unsafe toFree {
            unsafe gotatun_tunnel_free(toFree)
        }
    }

    /// Reads current tunnel byte counters, active stream count, and handshake age.
    public func stats() -> GotaTunStats {
        lock.lock()
        defer { lock.unlock() }
        guard let handle = unsafe handle else { return GotaTunStats() }
        var raw = gotatun_stats_t()
        guard unsafe gotatun_tunnel_stats(handle, &raw) == 0 else { return GotaTunStats() }
        return GotaTunStats(
            txBytes: raw.tx_bytes,
            rxBytes: raw.rx_bytes,
            lastHandshakeAgeMilliseconds: raw.last_handshake_age_ms >= 0 ? raw.last_handshake_age_ms : nil,
            activeStreams: raw.active_streams,
            lastRTTMilliseconds: raw.last_rtt_ms >= 0 ? raw.last_rtt_ms : nil
        )
    }

    /// Dials a remote IP and port inside the tunnel and returns a connected non-blocking Unix
    /// stream file descriptor bridged directly to the inner TCP socket by the tunnel reactor.
    /// The caller owns the returned file descriptor and must close it (or hand it to SwiftNIO).
    public func dialTCPFileDescriptor(
        ip: String,
        port: UInt16,
        timeoutMilliseconds: UInt32 = 10_000
    ) async throws -> Int32 {
        try await withCheckedThrowingContinuation { continuation in
            lock.lock()
            guard let handle = unsafe handle else {
                lock.unlock()
                continuation.resume(throwing: GotaTunError("tunnel is closed"))
                return
            }
            let box = DialFdContinuationBox(continuation)
            let rawCtx = unsafe Unmanaged.passRetained(box).toOpaque()
            ip.withCString { ipPtr in
                unsafe gotatun_tunnel_dial_tcp_fd_async(
                    handle,
                    ipPtr,
                    port,
                    timeoutMilliseconds,
                    rawCtx,
                    dialFdTrampoline
                )
            }
            lock.unlock()
        }
    }

    /// Sends one UDP datagram inside the tunnel (such as a DNS query) and waits for one reply.
    public func exchangeUDP(
        ip: String,
        port: UInt16,
        payload: Data,
        timeoutMilliseconds: UInt32 = 5_000
    ) async throws -> Data {
        try await withCheckedThrowingContinuation { continuation in
            lock.lock()
            guard let handle = unsafe handle else {
                lock.unlock()
                continuation.resume(throwing: GotaTunError("tunnel is closed"))
                return
            }
            let box = UdpContinuationBox(continuation)
            let rawCtx = unsafe Unmanaged.passRetained(box).toOpaque()
            ip.withCString { ipPtr in
                unsafe payload.withUnsafeBytes { bytes in
                    let ptr = unsafe bytes.baseAddress?.assumingMemoryBound(to: UInt8.self)
                    unsafe gotatun_tunnel_udp_exchange_async(
                        handle,
                        ipPtr,
                        port,
                        ptr,
                        bytes.count,
                        timeoutMilliseconds,
                        rawCtx,
                        udpTrampoline
                    )
                }
            }
            lock.unlock()
        }
    }

    /// Opens a direct synchronous stream handle inside the tunnel for low-overhead benchmarks.
    public func dialTCPStream(
        ip: String,
        port: UInt16,
        timeoutMilliseconds: UInt32 = 10_000
    ) throws -> GotaTunStream {
        lock.lock()
        let current = unsafe handle
        lock.unlock()
        guard let current = unsafe current else { throw GotaTunError("tunnel is closed") }
        var errBuf = [CChar](repeating: 0, count: 256)
        let streamPtr: OpaquePointer? = ip.withCString { ipPtr in
            errBuf.withUnsafeMutableBufferPointer { buf in
                unsafe gotatun_tunnel_dial_tcp(current, ipPtr, port, timeoutMilliseconds, buf.baseAddress, buf.count)
            }
        }
        guard let streamPtr = unsafe streamPtr else {
            let message = errBuf.withUnsafeBufferPointer { buf -> String in
                guard let base = buf.baseAddress else { return "dial failed" }
                return unsafe String(cString: base)
            }
            throw GotaTunError(message.isEmpty ? "dial failed" : message)
        }
        return unsafe GotaTunStream(handle: streamPtr)
    }
}

/// Synchronous stream over a `GotaTunTunnel`.
@safe public final class GotaTunStream: @unchecked Sendable {
    private let lock = NSLock()
    private var handle: OpaquePointer?

    fileprivate init(handle: OpaquePointer) {
        unsafe self.handle = handle
    }

    deinit {
        close()
    }

    public func read(maxBytes: Int) throws -> Data {
        guard maxBytes > 0 else { return Data() }
        var data = Data(count: maxBytes)
        let n = try unsafe data.withUnsafeMutableBytes { raw in
            try unsafe read(into: raw)
        }
        if n < maxBytes {
            data.count = n
        }
        return data
    }

    public func write(_ data: Data) throws -> Int {
        try unsafe data.withUnsafeBytes { raw in
            try unsafe write(raw)
        }
    }

    public func read(into buffer: UnsafeMutableRawBufferPointer) throws -> Int {
        lock.lock()
        let current = unsafe handle
        lock.unlock()
        guard let current = unsafe current else { throw GotaTunError("stream is closed") }
        guard let base = buffer.baseAddress, buffer.count > 0 else { return 0 }
        let n = unsafe gotatun_stream_read(current, base.assumingMemoryBound(to: UInt8.self), buffer.count)
        if n < 0 { throw GotaTunError("stream read failed") }
        return n
    }

    public func write(_ buffer: UnsafeRawBufferPointer) throws -> Int {
        lock.lock()
        let current = unsafe handle
        lock.unlock()
        guard let current = unsafe current else { throw GotaTunError("stream is closed") }
        guard let base = buffer.baseAddress, buffer.count > 0 else { return 0 }
        let n = unsafe gotatun_stream_write(current, base.assumingMemoryBound(to: UInt8.self), buffer.count)
        if n < 0 { throw GotaTunError("stream write failed") }
        return n
    }

    public func closeWrite() throws {
        lock.lock()
        let current = unsafe handle
        lock.unlock()
        guard let current = unsafe current else { throw GotaTunError("stream is closed") }
        if unsafe gotatun_stream_close_write(current) != 0 {
            throw GotaTunError("stream closeWrite failed")
        }
    }

    public func close() {
        let toClose: OpaquePointer?
        lock.lock()
        unsafe toClose = handle
        unsafe handle = nil
        lock.unlock()
        if let toClose = unsafe toClose {
            unsafe gotatun_stream_close(toClose)
        }
    }
}

private func withOptionalCString<Result>(
    _ string: String?,
    _ body: (UnsafePointer<CChar>?) throws -> Result
) rethrows -> Result {
    if let string {
        return try string.withCString { try unsafe body($0) }
    }
    return try body(nil)
}
