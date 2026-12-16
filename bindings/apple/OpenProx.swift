import COpenProx
import Foundation

public struct OpenProxError: LocalizedError {
    public let message: String
    public var errorDescription: String? { message }
    init(_ message: String) { self.message = message }
}

public enum Transport: String, Sendable {
    case lan = ""
    case bluetooth = "ble"
    case automatic = "auto"
    case peerToPeer = "direct"
}

// Rust handles are immutable, process-local IDs. Closing wakes outstanding calls.
final class Handle: @unchecked Sendable {
    let id: UInt32
    init(_ id: UInt32) { self.id = id }
    func close() { opx_close(id) }
    deinit { close() }

    func call(_ op: String, _ input: Data = Data(), _ option: String = "") throws -> (UInt32, Data) {
        guard !option.utf8.contains(0) else { throw OpenProxError("Invalid option") }
        let reply = input.withUnsafeBytes {
            opx_call(id, op, $0.bindMemory(to: UInt8.self).baseAddress, $0.count, option)
        }
        defer { opx_free(reply) }
        let bytes = reply.len == 0 ? Data() : Data(bytes: reply.data, count: reply.len)
        guard reply.value >= 0 else { throw OpenProxError(String(decoding: bytes, as: UTF8.self)) }
        return (UInt32(reply.value), bytes)
    }

    func create(_ op: String, _ input: String = "", _ option: String = "") throws -> Handle {
        try Handle(call(op, Data(input.utf8), option).0)
    }

    func bytes(_ op: String, _ data: Data = Data()) throws -> Data {
        try call(op, data).1
    }
}

func background<T>(_ operation: @escaping @Sendable () throws -> T) async throws -> T {
    try await withCheckedThrowingContinuation { continuation in
        DispatchQueue.global(qos: .userInitiated).async {
            continuation.resume(with: Result(catching: operation))
        }
    }
}

public final class Nearby: Sendable {
    let device: Handle
    public init(directory: URL) throws {
        device = try Handle(0).create("open", directory.path)
    }
    public func close() { device.close() }
    public func id() throws -> Data { try device.bytes("id") }
    public func forget(_ name: String) throws { _ = try device.bytes("forget", Data(name.utf8)) }
    public func revoke(_ peer: Data, for name: String) throws { _ = try device.call("revoke", peer, name) }

    public func advertise(_ name: String, via mode: Transport = .lan) async throws -> Service {
        let host = try await background { [device] in try device.create("advertise", name, mode.rawValue) }
        switch mode {
        case .peerToPeer: return try await Service(host, WiFiHost.start(host))
        case .automatic:
            let listener = try? await WiFiHost.start(host, optional: true)
            if Task.isCancelled { listener?.close(); host.close(); throw CancellationError() }
            return Service(host, listener)
        default: return Service(host, nil)
        }
    }

    public func pair(_ invitation: String, via mode: Transport = .lan) async throws -> Session {
        try await dial("pair", invitation, mode)
    }

    public func connect(_ name: String, via mode: Transport = .lan) async throws -> Session {
        try await dial("connect", name, mode)
    }

    private func dial(_ op: String, _ input: String, _ mode: Transport) async throws -> Session {
        var selected: WiFiPath?
        if mode == .peerToPeer || mode == .automatic {
            let hint = try device.bytes("hint", Data(input.utf8))
            do {
                selected = try await WiFiPath.find(hint, link: device.create("link", "", mode.rawValue),
                                                   timeout: mode == .automatic ? 4 : 20)
            } catch {
                try Task.checkCancellation()
                if mode == .peerToPeer { throw error }
            }
        }
        if let path = selected {
            do {
                let connection = try await background { try path.link.create(op, input) }
                return Session(connection, path)
            } catch {
                path.close()
                throw error
            }
        }
        let connection = try await background { [device] in try device.create(op, input, mode.rawValue) }
        guard mode == .automatic else { return Session(connection) }
        let hint = try device.bytes("hint", Data(input.utf8))
        return Session(connection, upgrades: Task { [device] in
            while !Task.isCancelled {
                do {
                    guard try connection.bytes("live").first == 1 else { break }
                    let candidate = try await WiFiPath.find(hint, link: device.create("link"), timeout: 5)
                    defer { candidate.close() }
                    try Task.checkCancellation()
                    // The bridge holds a winning link until loss or replacement.
                    _ = try await background {
                        try connection.call("upgrade", Data(), String(candidate.link.id)).1
                    }
                } catch {
                    if Task.isCancelled { break }
                }
                try? await Task.sleep(for: .seconds(15))
            }
        })
    }
}

protocol LinkLifetime: Sendable { func close() }
extension WiFiHost: LinkLifetime {}
extension WiFiPath: LinkLifetime {}

public final class Service: Sendable {
    private let host: Handle
    private let listener: (any LinkLifetime)?
    init(_ host: Handle, _ listener: (any LinkLifetime)?) { self.host = host; self.listener = listener }
    public func close() { listener?.close(); host.close() }
    deinit { close() }
    public func invite() throws -> String { try String(decoding: host.bytes("invite"), as: UTF8.self) }
    public func hasBluetooth() throws -> Bool { try host.bytes("bluetooth").first == 1 }
    public func accept() async throws -> Session {
        try await background { [host] in try Session(host.create("accept")) }
    }
}

public final class Session: Sendable {
    private let session: Handle
    private let path: (any LinkLifetime)?
    private let upgrades: Task<Void, Never>?
    init(_ session: Handle, _ path: (any LinkLifetime)? = nil, upgrades: Task<Void, Never>? = nil) {
        self.session = session
        self.path = path
        self.upgrades = upgrades
    }
    public func activePath() throws -> String { try String(decoding: session.bytes("path"), as: UTF8.self) }
    public func close() { upgrades?.cancel(); session.close(); path?.close() }
    deinit { close() }
    public func peer() throws -> Data { try session.bytes("peer") }
    public func send(_ data: Data) async throws {
        _ = try await background { [session] in try session.bytes("send", data) }
    }
    public func recv() async throws -> Data {
        try await background { [session] in try session.bytes("recv") }
    }
    public func sendDatagram(_ data: Data) throws { _ = try session.bytes("send_datagram", data) }
    public func recvDatagram() async throws -> Data {
        try await background { [session] in try session.bytes("recv_datagram") }
    }
    /// A file occupies one stream. The length prefix also covers empty files.
    public func sendFile(_ source: URL, progress: @Sendable (UInt64) -> Void = { _ in }) async throws {
        let file = try FileHandle(forReadingFrom: source)
        defer { try? file.close() }
        let size = try file.seekToEnd()
        try file.seek(toOffset: 0)
        let stream = try await openStream()
        defer { stream.close() }
        try await stream.write(withUnsafeBytes(of: size.bigEndian) { Data($0) })
        var total: UInt64 = 0
        while total < size {
            try Task.checkCancellation()
            let count = Int(min(65536, size - total))
            guard let data = try file.read(upToCount: count), !data.isEmpty else {
                throw OpenProxError("File shortened during transfer")
            }
            try await stream.write(data)
            total += UInt64(data.count)
            progress(total)
        }
        try stream.finish()
    }

    /// The caller owns the output and commits it only on success.
    public func receiveFile(into output: FileHandle, maxBytes: UInt64,
                            progress: @Sendable (UInt64) -> Void = { _ in }) async throws -> UInt64 {
        let stream = try await acceptStream()
        defer { stream.close() }
        var header = Data(), total: UInt64 = 0
        var expected: UInt64?
        while true {
            try Task.checkCancellation()
            let chunk = try await stream.read()
            if chunk.isEmpty { break }
            let offset = min(8 - header.count, chunk.count)
            header.append(chunk.prefix(offset))
            guard header.count == 8 else { continue }
            if expected == nil {
                let size = header.reduce(UInt64(0)) { ($0 << 8) | UInt64($1) }
                guard size <= maxBytes else { throw OpenProxError("File exceeds limit") }
                expected = size
            }
            let data = chunk.dropFirst(offset)
            guard let expected, UInt64(data.count) <= expected - total else {
                throw OpenProxError("Excess file data")
            }
            try output.write(contentsOf: data)
            total += UInt64(data.count)
            progress(total)
        }
        guard expected == total else { throw OpenProxError("Truncated file") }
        return total
    }

    public func openStream() async throws -> SendStream {
        try await background { [session] in try SendStream(session.create("open_stream")) }
    }
    public func acceptStream() async throws -> ReceiveStream {
        try await background { [session] in try ReceiveStream(session.create("accept_stream")) }
    }
}

public final class SendStream: Sendable {
    private let stream: Handle
    init(_ stream: Handle) { self.stream = stream }
    public func write(_ bytes: Data) async throws {
        _ = try await background { [stream] in try stream.bytes("write", bytes) }
    }
    public func finish() throws { _ = try stream.bytes("finish"); stream.close() }
    public func close() { stream.close() }
}

public final class ReceiveStream: Sendable {
    private let stream: Handle
    init(_ stream: Handle) { self.stream = stream }
    public func read() async throws -> Data {
        try await background { [stream] in try stream.bytes("read") }
    }
    public func close() { stream.close() }
}
