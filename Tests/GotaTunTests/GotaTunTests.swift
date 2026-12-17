import Foundation
import GotaTun
import Testing

@Suite("GotaTun")
struct GotaTunTests {
    @Test("Config description never exposes private or preshared keys")
    func configRedactsSecrets() throws {
        let priv = Data(repeating: 0x41, count: 32)
        let pub = try GotaTunKeys.publicKey(fromPrivateKey: priv)
        let psk = Data(repeating: 0x55, count: 32)
        let cfg = GotaTunConfig(
            privateKey: priv,
            peerPublicKey: pub,
            presharedKey: psk,
            endpointHost: "127.0.0.1",
            endpointPort: 51820,
            localIPv4: "198.51.100.2",
            localIPv6: "2001:db8::2",
            mtu: 1320
        )
        let privB64 = priv.base64EncodedString()
        let pskB64 = psk.base64EncodedString()
        #expect(!cfg.description.contains(privB64))
        #expect(!cfg.description.contains(pskB64))
        #expect(!cfg.debugDescription.contains(privB64))
        #expect(!cfg.debugDescription.contains(pskB64))
        #expect(cfg.description.contains("127.0.0.1:51820"))
        #expect(cfg.description.contains("hasPsk: true"))
    }

    @Test("Curve25519 public key derivation is deterministic")
    func keyDerivation() throws {
        let priv = Data((0..<32).map { UInt8($0 + 1) })
        let pub1 = try GotaTunKeys.publicKey(fromPrivateKey: priv)
        let pub2 = try GotaTunKeys.publicKey(fromPrivateKey: priv)
        #expect(pub1.count == 32)
        #expect(pub1 == pub2)
        #expect(pub1 != priv)
    }

    @Test("Invalid base64 key throws clear error")
    func invalidBase64Throws() {
        #expect(throws: GotaTunError.self) {
            _ = try GotaTunConfig(
                privateKeyBase64: "not-a-key",
                peerPublicKeyBase64: Data(repeating: 1, count: 32).base64EncodedString(),
                endpointHost: "127.0.0.1",
                endpointPort: 51820,
                localIPv4: "198.51.100.2"
            )
        }
    }

    @Test("Dialing an unreachable WireGuard peer fails closed on timeout and closes cleanly")
    func failClosedOnUnreachablePeer() async throws {
        let clientPriv = Data(repeating: 0x11, count: 32)
        let serverPriv = Data(repeating: 0x22, count: 32)
        let serverPub = try GotaTunKeys.publicKey(fromPrivateKey: serverPriv)

        let cfg = GotaTunConfig(
            privateKey: clientPriv,
            peerPublicKey: serverPub,
            endpointHost: "127.0.0.1",
            endpointPort: 1,
            localIPv4: "198.51.100.2",
            mtu: 1420
        )
        let tunnel = try GotaTunTunnel(config: cfg)
        defer { tunnel.close() }

        await #expect(throws: GotaTunError.self) {
            _ = try await tunnel.dialTCPFileDescriptor(ip: "198.51.100.1", port: 80, timeoutMilliseconds: 200)
        }

        await #expect(throws: GotaTunError.self) {
            _ = try await tunnel.exchangeUDP(
                ip: "198.51.100.1",
                port: 53,
                payload: Data([0, 1, 2, 3]),
                timeoutMilliseconds: 200
            )
        }

        let stats = tunnel.stats()
        #expect(stats.activeStreams == 0)
        #expect(stats.lastHandshakeAgeMilliseconds == nil)

        tunnel.close()
        tunnel.close() // idempotent
    }
}
