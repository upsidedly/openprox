#if os(iOS) && canImport(NearbyConnections)
import Foundation
@preconcurrency import NearbyConnections

/// Share one provider across the app. Google delivers all delegates on the main queue.
@MainActor public final class GoogleNearby: @preconcurrency AdvertiserDelegate,
    @preconcurrency DiscovererDelegate, @preconcurrency ConnectionManagerDelegate {
    public static let serviceID = "org.openprox.link.v1"
    public typealias Verifier = @MainActor (_ endpoint: String, _ digits: String) async -> Bool
    private let device: Handle
    private let manager: ConnectionManager
    private let advertiser: Advertiser
    private let discoverer: Discoverer
    private let mediums: Set<Medium>
    private let verify: Verifier
    private var host: Handle?
    private var advertised = Data()
    private var pending: Dial?
    private var peers: [EndpointID: Peer] = [:]
    private var closed = false

    public init(_ device: Nearby, strategy: Strategy = .pointToPoint,
                mediums: Set<Medium> = [.bluetooth, .ble, .wifiLAN, .wifiAware, .wifiHotspot,
                                        .wifiDirect, .awdl, .webRTC],
                enableBLEV2: Bool = false, enableWiFiAware: Bool = false,
                verify: @escaping Verifier) {
        self.device = device.device
        self.mediums = mediums
        self.verify = verify
        manager = ConnectionManager(serviceID: Self.serviceID, strategy: strategy, queue: .main)
        advertiser = Advertiser(connectionManager: manager)
        discoverer = Discoverer(connectionManager: manager)
        if enableBLEV2 { manager.enableBLEV2() }
        if enableWiFiAware { manager.enableWifiAware() }
        manager.delegate = self
        advertiser.delegate = self
        discoverer.delegate = self
    }

    private struct Lifetime: LinkLifetime {
        let stop: @MainActor @Sendable () -> Void
        func close() { Task { @MainActor in stop() } }
    }

    @MainActor private final class Peer {
        let id: EndpointID
        let link: Handle
        let incoming: Bool
        var approved = false
        var connected = false
        var reading = false
        var sending = Set<PayloadID>()
        init(_ id: EndpointID, _ owner: Handle, incoming: Bool) throws {
            self.id = id
            self.incoming = incoming
            link = try owner.create("link", "nearby")
        }
    }

    @MainActor private final class Dial {
        let hint: Data
        var peer: Peer?
        var result: CheckedContinuation<Peer, Error>?
        init(_ hint: Data) { self.hint = hint }
    }

    public func advertise(_ name: String) async throws -> Service {
        guard !closed, host == nil else { throw OpenProxError("Closed or already advertising") }
        let service = try device.create("advertise", name, "direct")
        advertised = try service.bytes("hint")
        host = service
        do {
            try await withCheckedThrowingContinuation { (result: CheckedContinuation<Void, Error>) in
                advertiser.startAdvertising(using: advertised, mediums: mediums) { error in
                    if let error { result.resume(throwing: error) } else { result.resume() }
                }
            }
            try Task.checkCancellation()
            guard host === service else { throw OpenProxError("Advertising stopped") }
            return Service(service, Lifetime { self.stopHost(service) })
        } catch {
            stopHost(service)
            throw error
        }
    }

    private func stopHost(_ service: Handle) {
        guard host === service else { return }
        host = nil
        advertiser.stopAdvertising()
        for peer in peers.values where peer.incoming { end(peer) }
        service.close()
    }

    public func pair(_ invitation: String) async throws -> Session { try await dial("pair", invitation) }
    public func connect(_ name: String) async throws -> Session { try await dial("connect", name) }

    private func dial(_ op: String, _ input: String) async throws -> Session {
        guard !closed, pending == nil else { throw OpenProxError("Closed or already discovering") }
        let dial = try Dial(device.bytes("hint", Data(input.utf8)))
        pending = dial
        let peer = try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { result in
                dial.result = result
                discoverer.startDiscovery(mediums: mediums) { [weak self] error in
                    if let error { Task { @MainActor in self?.fail(dial, error) } }
                }
                DispatchQueue.main.asyncAfter(deadline: .now() + 60) { [weak self, weak dial] in
                    if let dial { self?.fail(dial, OpenProxError("Nearby discovery or verification timed out")) }
                }
            }
        } onCancel: {
            Task { @MainActor in self.fail(dial, CancellationError()) }
        }
        do {
            try Task.checkCancellation()
            let session = try await background { [link = peer.link] in try link.create(op, input) }
            try Task.checkCancellation()
            return Session(session, Lifetime { self.end(peer) })
        } catch {
            end(peer)
            throw error
        }
    }

    private func fail(_ dial: Dial, _ error: Error) {
        guard pending === dial else { return }
        pending = nil
        if let peer = dial.peer { end(peer) } else { discoverer.stopDiscovery() }
        dial.result?.resume(throwing: error)
        dial.result = nil
    }

    private func end(_ peer: Peer, disconnect: Bool = true) {
        guard peers[peer.id] === peer else { return }
        peers.removeValue(forKey: peer.id)
        peer.link.close()
        if disconnect { manager.disconnect(from: peer.id) }
        if let dial = pending, dial.peer === peer { fail(dial, OpenProxError("Nearby connection ended")) }
    }

    public func close() {
        closed = true
        if let pending { fail(pending, CancellationError()) }
        if let host { stopHost(host) }
        for peer in peers.values { end(peer) }
    }

    public func discoverer(_ discoverer: Discoverer, didFind id: EndpointID, with context: Data) {
        guard let dial = pending, dial.peer == nil, dial.hint == context, peers[id] == nil else { return }
        do {
            let peer = try Peer(id, device, incoming: false)
            dial.peer = peer
            peers[id] = peer
            discoverer.stopDiscovery()
            discoverer.requestConnection(to: id, using: context, mediums: mediums) { [weak self] error in
                if let error { Task { @MainActor in self?.fail(dial, error) } }
            }
        } catch { fail(dial, error) }
    }
    public func discoverer(_ discoverer: Discoverer, didLose id: EndpointID) {}

    public func advertiser(_ advertiser: Advertiser, didReceiveConnectionRequestFrom id: EndpointID,
                           with context: Data, connectionRequestHandler reply: @escaping (Bool) -> Void) {
        guard let host, peers[id] == nil, peers.count < 32, advertised == context,
              let peer = try? Peer(id, host, incoming: true) else { reply(false); return }
        peers[id] = peer
        DispatchQueue.main.asyncAfter(deadline: .now() + 60) { [weak self, weak peer] in
            if let peer, !peer.connected { self?.end(peer) }
        }
        reply(true)
    }

    public func connectionManager(_ manager: ConnectionManager, didReceive code: String,
                                  from id: EndpointID, verificationHandler reply: @escaping (Bool) -> Void) {
        guard let peer = peers[id], !code.isEmpty else { reply(false); return }
        Task { @MainActor in
            let approved = await verify(id, code)
            guard peers[id] === peer else { reply(false); return }
            peer.approved = approved
            reply(approved)
            if !approved { end(peer, disconnect: false) }
        }
    }

    public func connectionManager(_ manager: ConnectionManager, didChangeTo state: ConnectionState,
                                  for id: EndpointID) {
        guard let peer = peers[id] else { return }
        switch state {
        case .connecting: break
        case .connected:
            guard peer.approved else { end(peer); return }
            peer.connected = true
            pump(peer)
            if let dial = pending, dial.peer === peer {
                pending = nil
                dial.result?.resume(returning: peer)
                dial.result = nil
            }
        case .disconnected, .rejected: end(peer, disconnect: false)
        @unknown default: end(peer)
        }
    }

    // Bound outstanding payloads and return to the main queue for all SDK calls.
    private func pump(_ peer: Peer) {
        guard peer.connected, !peer.reading, peer.sending.count < 16, peers[peer.id] === peer else { return }
        peer.reading = true
        Task { [weak self, link = peer.link] in
            let packet = try? await background { try link.bytes("pull") }
            guard let self, self.peers[peer.id] === peer else { return }
            peer.reading = false
            guard let packet else { self.end(peer); return }
            let id = PayloadID.unique()
            peer.sending.insert(id)
            _ = self.manager.send(packet, to: [peer.id], id: id) { [weak self] error in
                if error != nil { Task { @MainActor in self?.end(peer) } }
            }
            self.pump(peer)
        }
    }

    public func connectionManager(_ manager: ConnectionManager, didReceiveTransferUpdate update: TransferUpdate,
                                  from id: EndpointID, forPayload payload: PayloadID) {
        guard let peer = peers[id] else { return }
        if case .progress = update { return }
        if peer.sending.remove(payload) != nil { pump(peer) }
    }

    public func connectionManager(_ manager: ConnectionManager, didReceive data: Data,
                                  withID payload: PayloadID, from id: EndpointID) {
        guard let peer = peers[id], peer.approved else { return }
        do { _ = try peer.link.bytes("push", data) } catch { end(peer) }
    }

    public func connectionManager(_ manager: ConnectionManager, didReceive stream: InputStream,
                                  withID payload: PayloadID, from id: EndpointID,
                                  cancellationToken token: CancellationToken) {
        token.cancel()
        if let peer = peers[id] { end(peer) }
    }

    public func connectionManager(_ manager: ConnectionManager, didStartReceivingResourceWithID payload: PayloadID,
                                  from id: EndpointID, at url: URL, withName name: String,
                                  cancellationToken token: CancellationToken) {
        token.cancel()
        if let peer = peers[id] { end(peer) }
    }
}
#endif
