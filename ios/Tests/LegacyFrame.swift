import CryptoKit
import Foundation
@testable import Slipstream

// Compatibility reader for the retired CWND container. Live LAN files use pinned TLS.
enum LegacyFrame {
    private static func quarter(_ state: inout [UInt32], _ a: Int, _ b: Int, _ c: Int, _ d: Int) {
        func rotate(_ value: UInt32, _ bits: Int) -> UInt32 { (value << bits) | (value >> (32 - bits)) }
        state[a] = state[a] &+ state[b]; state[d] = rotate(state[d] ^ state[a], 16)
        state[c] = state[c] &+ state[d]; state[b] = rotate(state[b] ^ state[c], 12)
        state[a] = state[a] &+ state[b]; state[d] = rotate(state[d] ^ state[a], 8)
        state[c] = state[c] &+ state[d]; state[b] = rotate(state[b] ^ state[c], 7)
    }

    static func hChaCha(_ key: Data, _ nonce: Data) -> Data {
        let words = [UInt8](key + nonce)
        var state: [UInt32] = [0x61707865, 0x3320646e, 0x79622d32, 0x6b206574]
        for i in stride(from: 0, to: words.count, by: 4) {
            state.append(UInt32(words[i]) | UInt32(words[i + 1]) << 8 |
                         UInt32(words[i + 2]) << 16 | UInt32(words[i + 3]) << 24)
        }
        for _ in 0..<10 {
            quarter(&state, 0, 4, 8, 12)
            quarter(&state, 1, 5, 9, 13)
            quarter(&state, 2, 6, 10, 14)
            quarter(&state, 3, 7, 11, 15)
            quarter(&state, 0, 5, 10, 15)
            quarter(&state, 1, 6, 11, 12)
            quarter(&state, 2, 7, 8, 13)
            quarter(&state, 3, 4, 9, 14)
        }
        return Data((Array(state.prefix(4)) + Array(state.suffix(4))).flatMap { word in
            [0, 8, 16, 24].map { UInt8(truncatingIfNeeded: word >> $0) }
        })
    }

    struct Metadata: Decodable {
        var name: String
        var modified: Int64?
        var size: Int
        var sha256: String
    }

    static func decode(_ bytes: Data, key: Data) throws -> (Metadata, Data) {
        let bad = CocoaError(.fileReadCorruptFile)
        guard key.count == 32, bytes.count > 28, bytes.prefix(5) == Data([67, 87, 78, 68, 1]) else { throw bad }
        func number(_ bytes: Data.SubSequence) -> Int { bytes.reduce(0) { ($0 << 8) | Int($1) } }
        let chunk = number(bytes[5..<9])
        guard (1...(64 * 1024 * 1024)).contains(chunk) else { throw bad }
        let subkey = SymmetricKey(data: hChaCha(key, Data(bytes[9..<25])))
        var plain = Data()
        for (index, start) in stride(from: 28, to: bytes.count, by: chunk + 16).enumerated() {
            let end = min(bytes.count, start + chunk + 16)
            guard end - start >= 16 else { throw bad }
            let counter: [UInt8] = [24, 16, 8, 0].map { UInt8(truncatingIfNeeded: index >> $0) }
            let final: UInt8 = end == bytes.count ? 1 : 0
            let iv = Data(repeating: 0, count: 4) + bytes[25..<28] + Data(counter + [final])
            let box = try ChaChaPoly.SealedBox(nonce: ChaChaPoly.Nonce(data: iv),
                                             ciphertext: bytes[start..<(end - 16)], tag: bytes[(end - 16)..<end])
            plain.append(try ChaChaPoly.open(box, using: subkey))
        }
        guard plain.count >= 4 else { throw bad }
        let length = number(plain.prefix(4))
        guard length <= 1024 * 1024, plain.count >= length + 4 else { throw bad }
        let meta = try JSONDecoder().decode(Metadata.self, from: plain[4..<(length + 4)])
        let contents = Data(plain.dropFirst(length + 4))
        guard contents.count == meta.size, hex(SHA256.hash(data: contents)) == meta.sha256 else { throw bad }
        return (meta, contents)
    }
}
