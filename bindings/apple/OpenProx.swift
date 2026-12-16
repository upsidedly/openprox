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
    case l2cap = "l2cap"
}

/// Paths that `.automatic` may add to a live session. Use the same set on both devices.
public struct Upgrades: OptionSet, Sendable {
    public let rawValue: Int
    public init(rawValue: Int) { self.rawValue = rawValue }
    public static let peerWiFi = Upgrades(rawValue: 1)
    public static let l2cap = Upgrades(rawValue: 2)
    /// An iOS client joining an Android host. The user approves each network.
    public static let hotspot = Upgrades(rawValue: 4)
    public static let webRTC = Upgrades(rawValue: 8)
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
    private let upgrades: Upgrades
    private let ice: String
    /// `iceServers` lists STUN URLs for WebRTC. Without any, only directly
    /// reachable addresses are offered.
    public init(directory: URL, upgrades: Upgrades = [.peerWiFi, .l2cap], iceServers: [String] = []) throws {
        self.upgrades = upgrades
        ice = iceServers.joined(separator: "\n")
        device = try Handle(0).create("open", directory.path)
    }
    public func close() { device.close() }
    public func id() throws -> Data { try device.bytes("id") }
    public func forget(_ name: String) throws { _ = try device.bytes("forget", Data(name.utf8)) }
    public func revoke(_ peer: Data, for name: String) throws { _ = try device.call("revoke", peer, name) }

    public func advertise(_ name: String, via mode: Transport = .lan) async throws -> Service {
        let host = try await background { [device] in try device.create("advertise", name, mode == .l2cap ? "direct" : mode.rawValue) }
        switch mode {
        case .peerToPeer: return try await Service(host, [WiFiHost.start(host)])
        case .l2cap: return try await Service(host, [L2CAPHost.start(host)])
        case .automatic:
            var listeners = [any LinkLifetime]()
            if let wifi = try? await WiFiHost.start(host, optional: true) { listeners.append(wifi) }
            if upgrades.contains(.l2cap), let l2cap = try? await L2CAPHost.start(host, optional: true) {
                listeners.append(l2cap)
            }
            if Task.isCancelled { listeners.forEach { $0.close() }; host.close(); throw CancellationError() }
            return Service(host, listeners, ice: upgrades.contains(.webRTC) ? ice : nil)
        default: return Service(host, [])
        }
    }

    public func pair(_ invitation: String, via mode: Transport = .lan) async throws -> Session {
        try await dial("pair", invitation, mode)
    }

    public func connect(_ name: String, via mode: Transport = .lan) async throws -> Session {
        try await dial("connect", name, mode)
    }

    private func dial(_ op: String, _ input: String, _ mode: Transport) async throws -> Session {
        if mode == .l2cap {
            let link = try device.create("link", "l2cap")
            let path = try await L2CAPClient.find(device.bytes("hint", Data(input.utf8)), link: link, timeout: 20)
            do { return try await Session(background { try link.create(op, input) }, path) }
            catch { path.close(); throw error }
        }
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
        return try Session(connection, upgrades: upgrade(connection, device.bytes("hint", Data(input.utf8))))
    }

    // A selected path occupies its task. Two tasks let a session on L2CAP keep
    // looking for Wi-Fi. A faster selection ends the slower one.
    private func upgrade(_ session: Handle, _ hint: Data) throws -> [Task<Void, Never>] {
        let bluetooth = try session.bytes("path") == Data("ble".utf8)
        let groups: [[Upgrades]] = [[.peerWiFi, .hotspot, .webRTC], bluetooth ? [.l2cap] : []]
        return groups.map { $0.filter(upgrades.contains) }.filter { !$0.isEmpty }.map { methods in
            Task { [self] in
                while !Task.isCancelled {
                    for method in methods {
                        guard (try? session.bytes("live").first) == 1 else { return }
                        // An unsuccessful attempt leaves the active path intact.
                        try? await attempt(method, session, hint)
                        if Task.isCancelled { return }
                    }
                    try? await Task.sleep(for: .seconds(15))
                }
            }
        }
    }

    /// Returns when a candidate is rejected, lost or replaced.
    private func attempt(_ method: Upgrades, _ session: Handle, _ hint: Data) async throws {
        if method == .webRTC {
            return try await background { [device, ice] in
                _ = try device.call("webrtc", Data(ice.utf8), String(session.id))
            }
        }
        func hold(_ path: any LinkLifetime, _ link: Handle) async throws {
            defer { path.close() }
            try Task.checkCancellation()
            _ = try await background { try session.call("upgrade", Data(), String(link.id)).1 }
        }
        switch method {
        case .l2cap:
            let link = try device.create("link", "l2cap")
            try await hold(L2CAPClient.find(hint, link: link, timeout: 12), link)
        case .hotspot:
            #if os(iOS)
            let link = try device.create("link", "hotspot")
            defer { link.close() }
            let (path, ssid) = try await Hotspot.join(session, link: link)
            defer { Hotspot.leave(ssid) }
            try await hold(path, link)
            #else
            throw OpenProxError("Hotspot upgrades require iOS")
            #endif
        default:
            let link = try device.create("link")
            try await hold(WiFiPath.find(hint, link: link, timeout: 5), link)
        }
    }
}

protocol LinkLifetime: Sendable { func close() }
extension WiFiHost: LinkLifetime {}
extension WiFiPath: LinkLifetime {}

public final class Service: Sendable {
    private let host: Handle
    private let listeners: [any LinkLifetime]
    private let ice: String?
    init(_ host: Handle, _ listeners: [any LinkLifetime], ice: String? = nil) {
        self.host = host; self.listeners = listeners; self.ice = ice
    }
    public func close() { listeners.forEach { $0.close() }; host.close() }
    deinit { close() }
    public func invite() throws -> String { try String(decoding: host.bytes("invite"), as: UTF8.self) }
    public func hasBluetooth() throws -> Bool { try host.bytes("bluetooth").first == 1 }
    public func accept() async throws -> Session {
        let session = try await background { [host] in try host.create("accept") }
        if let ice {
            // Answers WebRTC offers until the session or service closes.
            Thread { [host] in _ = try? host.call("webrtc", Data(ice.utf8), String(session.id)) }.start()
        }
        return Session(session)
    }
}

public final class Session: Sendable {
    private let session: Handle
    private let path: (any LinkLifetime)?
    private let upgrades: [Task<Void, Never>]
    init(_ session: Handle, _ path: (any LinkLifetime)? = nil, upgrades: [Task<Void, Never>] = []) {
        self.session = session
        self.path = path
        self.upgrades = upgrades
    }
    public func activePath() throws -> String { try String(decoding: session.bytes("path"), as: UTF8.self) }
    public func close() { upgrades.forEach { $0.cancel() }; session.close(); path?.close() }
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
