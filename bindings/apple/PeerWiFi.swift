import Foundation
import Network

private let type = "_opx-link._udp"
private let queue = DispatchQueue(label: "org.openprox.peer-wifi")
private func parameters() -> NWParameters {
    let p = NWParameters.udp
    p.includePeerToPeer = true
    return p
}
private func label(_ hint: Data) -> String {
    "opx-" + hint.map { String(format: "%02x", $0) }.joined()
}

// All mutable connection state is confined to queue. Rust packet reads block
// on a separate worker and each send completion schedules at most one read.
final class WiFiPath: @unchecked Sendable {
    let link: Handle
    private let connection: NWConnection
    private var lastPacket = DispatchTime.now()
    private var closed = false
    private let ended: @Sendable () -> Void

    init(_ connection: NWConnection, _ link: Handle, ended: @escaping @Sendable () -> Void = {}) {
        self.connection = connection
        self.link = link
        self.ended = ended
    }

    static func find(_ hint: Data, link: Handle, timeout: Int) async throws -> WiFiPath {
        let browser = NWBrowser(for: .bonjour(type: type, domain: nil), using: parameters())
        let matches = AsyncThrowingStream<NWEndpoint, Error> { result in
            browser.browseResultsChangedHandler = { entries, _ in
                for entry in entries {
                    if case .service(let name, _, _, _) = entry.endpoint, name == label(hint) {
                        result.yield(entry.endpoint)
                        result.finish()
                        return
                    }
                }
            }
            browser.stateUpdateHandler = { state in
                if case .failed(let error) = state { result.finish(throwing: error) }
            }
            queue.asyncAfter(deadline: .now() + .seconds(timeout)) {
                result.finish(throwing: OpenProxError("Peer Wi-Fi discovery timed out"))
            }
            browser.start(queue: queue)
        }
        defer { browser.cancel() }
        for try await endpoint in matches {
            let path = WiFiPath(NWConnection(to: endpoint, using: parameters()), link)
            path.begin()
            return path
        }
        throw CancellationError()
    }

    func begin() { queue.async { self.start() } }
    func start() {
        connection.stateUpdateHandler = { [weak self] state in
            switch state {
            case .failed, .cancelled: self?.stop()
            default: break
            }
        }
        connection.start(queue: queue)
        receive()
        send()
        checkIdle()
    }

    private func checkIdle() {
        queue.asyncAfter(deadline: .now() + 75) { [weak self] in
            guard let self, !self.closed else { return }
            if self.lastPacket + 75 <= .now() { self.stop() } else { self.checkIdle() }
        }
    }

    private func receive() {
        connection.receiveMessage { [weak self] data, _, _, error in
            guard let self, !self.closed else { return }
            guard error == nil else { self.stop(); return }
            if let data, (1...1200).contains(data.count) {
                do { _ = try self.link.bytes("push", data) }
                catch { self.stop(); return }
                self.lastPacket = .now()
            }
            self.receive()
        }
    }

    private func send() {
        DispatchQueue.global(qos: .userInitiated).async { [weak self, link] in
            guard let packet = try? link.bytes("pull") else { self?.close(); return }
            self?.connection.send(content: packet, completion: .contentProcessed { [weak self] error in
                guard let self, !self.closed else { return }
                if error != nil { self.stop() } else { self.send() }
            })
        }
    }

    func close() { queue.async { self.stop() } }
    private func stop() {
        guard !closed else { return }
        closed = true
        link.close()
        connection.cancel()
        ended()
    }
}

final class WiFiHost: @unchecked Sendable {
    private let listener: NWListener
    private var paths = [UUID: WiFiPath]()
    private var stopped = false
    private init(_ listener: NWListener) { self.listener = listener }

    static func start(_ host: Handle, optional: Bool = false) async throws -> WiFiHost {
        let listener = try NWListener(using: parameters())
        let owner = WiFiHost(listener)
        listener.service = .init(name: label(try host.bytes("hint")), type: type)
        listener.newConnectionHandler = { [weak owner] connection in
            guard let owner, !owner.stopped, owner.paths.count < 8,
                  let link = try? host.create("link") else { connection.cancel(); return }
            let id = UUID()
            let path = WiFiPath(connection, link) { [weak owner] in owner?.paths[id] = nil }
            owner.paths[id] = path
            path.start()
        }
        let ready = AsyncThrowingStream<Bool, Error> { result in
            listener.stateUpdateHandler = { state in
                switch state {
                case .ready: result.yield(true); result.finish()
                case .failed(let error):
                    result.finish(throwing: error)
                    if !optional { host.close() }
                default: break
                }
            }
            queue.asyncAfter(deadline: .now() + (optional ? 4 : 20)) {
                result.finish(throwing: OpenProxError("Peer Wi-Fi listener timed out"))
            }
            listener.start(queue: queue)
        }
        do {
            for try await _ in ready { return owner }
            throw CancellationError()
        } catch {
            owner.close()
            throw error
        }
    }

    func close() {
        queue.async {
            self.stopped = true
            self.listener.cancel()
            for path in self.paths.values { path.close() }
            self.paths.removeAll()
        }
    }
}
