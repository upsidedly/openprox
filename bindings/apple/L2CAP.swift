@preconcurrency import CoreBluetooth
import Foundation

private let service = CBUUID(string: "d1775ac0-b855-4ea7-b48e-237d631e9b01")
private let identifier = CBUUID(string: "d1775ac0-b855-4ea7-b48e-237d631e9b02")
private let port = CBUUID(string: "d1775ac0-b855-4ea7-b48e-237d631e9b03")
private let queue = DispatchQueue(label: "org.openprox.l2cap")

// Carries packets over a byte stream, each after a two-byte big-endian length.
// Stream state belongs to one run-loop thread. A second thread blocks in Rust.
final class StreamPath: NSObject, StreamDelegate, LinkLifetime, @unchecked Sendable {
    let link: Handle
    private let input: InputStream
    private let output: OutputStream
    private let owner: AnyObject?
    private let ended: @Sendable () -> Void
    private let slots = DispatchSemaphore(value: 8)
    private let lock = NSLock()
    private var loop: CFRunLoop?
    private var stopped = false
    private var received = [UInt8]()
    private var pending = [UInt8]()
    private var queued = 0

    /// `owner` keeps the CoreBluetooth channel alive for as long as its streams.
    init(_ input: InputStream, _ output: OutputStream, _ link: Handle, owner: AnyObject? = nil,
         ended: @escaping @Sendable () -> Void = {}) {
        self.input = input; self.output = output; self.link = link; self.owner = owner; self.ended = ended
    }

    func start() {
        Thread { [self] in
            let current = CFRunLoopGetCurrent()!
            lock.withLock { loop = current }
            for stream in [input, output] as [Stream] {
                stream.delegate = self
                stream.schedule(in: .current, forMode: .default)
                stream.open()
            }
            Thread { [self] in pump(current) }.start()
            while !lock.withLock({ stopped }) {
                _ = RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: 5))
            }
            for stream in [input, output] as [Stream] {
                stream.delegate = nil
                stream.close()
                stream.remove(from: .current, forMode: .default)
            }
            link.close()
            ended()
        }.start()
    }

    private func pump(_ loop: CFRunLoop) {
        while let packet = try? link.bytes("pull") {
            slots.wait()
            if lock.withLock({ stopped }) { return }
            CFRunLoopPerformBlock(loop, CFRunLoopMode.defaultMode.rawValue) { [self] in
                pending += [UInt8(packet.count >> 8), UInt8(packet.count & 255)] + packet
                queued += 1
                flush()
            }
            CFRunLoopWakeUp(loop)
        }
        close()
    }

    private func flush() {
        while !pending.isEmpty, output.hasSpaceAvailable {
            let count = output.write(pending, maxLength: pending.count)
            guard count > 0 else { close(); return }
            pending.removeFirst(count)
        }
        if pending.isEmpty {
            for _ in 0..<queued { slots.signal() }
            queued = 0
        }
    }

    func stream(_ stream: Stream, handle event: Stream.Event) {
        switch event {
        case .hasSpaceAvailable: flush()
        case .hasBytesAvailable:
            var buffer = [UInt8](repeating: 0, count: 4096)
            let count = input.read(&buffer, maxLength: buffer.count)
            guard count > 0 else { if count < 0 { close() }; return }
            received += buffer[..<count]
            var start = 0
            while received.count - start >= 2 {
                let size = Int(received[start]) << 8 | Int(received[start + 1])
                guard (1...1200).contains(size) else { close(); return }
                guard received.count - start >= size + 2 else { break }
                do { _ = try link.bytes("push", Data(received[(start + 2)..<(start + 2 + size)])) }
                catch { close(); return }
                start += size + 2
            }
            received.removeFirst(start)
        case .endEncountered, .errorOccurred: close()
        default: break
        }
    }

    func close() {
        let current: CFRunLoop? = lock.withLock {
            guard !stopped else { return nil }
            stopped = true
            return loop
        }
        link.close()
        slots.signal()
        if let current { CFRunLoopStop(current); CFRunLoopWakeUp(current) }
    }
}

// Delegate state is confined to queue.
final class L2CAPClient: NSObject, CBCentralManagerDelegate, CBPeripheralDelegate, @unchecked Sendable {
    private let hint: Data
    private let link: Handle
    private var central: CBCentralManager?
    private var peripheral: CBPeripheral?
    private var rejected = Set<UUID>()
    private var result: CheckedContinuation<StreamPath, Error>?

    private init(_ hint: Data, _ link: Handle) { self.hint = hint; self.link = link }

    static func find(_ hint: Data, link: Handle, timeout: Int) async throws -> StreamPath {
        let client = L2CAPClient(hint, link)
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                queue.async {
                    client.result = continuation
                    client.central = CBCentralManager(delegate: client, queue: queue)
                    queue.asyncAfter(deadline: .now() + .seconds(timeout)) {
                        client.finish(.failure(OpenProxError("L2CAP discovery timed out")))
                    }
                }
            }
        } onCancel: {
            queue.async { client.finish(.failure(CancellationError())) }
        }
    }

    private func finish(_ value: Result<StreamPath, Error>) {
        guard let result else { return }
        self.result = nil
        central?.stopScan()
        if case .failure = value {
            if let peripheral { central?.cancelPeripheralConnection(peripheral) }
            link.close()
        }
        result.resume(with: value)
    }

    private func scan() { central?.scanForPeripherals(withServices: [service]) }

    private func reject(_ peer: CBPeripheral) {
        guard result != nil, peer === peripheral else { return }
        rejected.insert(peer.identifier)
        peripheral = nil
        central?.cancelPeripheralConnection(peer)
        scan()
    }

    func centralManagerDidUpdateState(_ central: CBCentralManager) {
        switch central.state {
        case .poweredOn: if result != nil { scan() }
        case .unauthorized, .unsupported, .poweredOff: finish(.failure(OpenProxError("Bluetooth unavailable")))
        default: break
        }
    }

    func centralManager(_ central: CBCentralManager, didDiscover peer: CBPeripheral,
                        advertisementData: [String: Any], rssi: NSNumber) {
        guard peripheral == nil, !rejected.contains(peer.identifier) else { return }
        peripheral = peer
        peer.delegate = self
        central.stopScan()
        central.connect(peer)
    }
    func centralManager(_ central: CBCentralManager, didConnect peer: CBPeripheral) { peer.discoverServices([service]) }
    func centralManager(_ central: CBCentralManager, didFailToConnect peer: CBPeripheral, error: Error?) { reject(peer) }
    func centralManager(_ central: CBCentralManager, didDisconnectPeripheral peer: CBPeripheral, error: Error?) { reject(peer) }

    func peripheral(_ peer: CBPeripheral, didDiscoverServices error: Error?) {
        guard let match = peer.services?.first(where: { $0.uuid == service }) else { reject(peer); return }
        peer.discoverCharacteristics([identifier, port], for: match)
    }
    func peripheral(_ peer: CBPeripheral, didDiscoverCharacteristicsFor match: CBService, error: Error?) {
        guard let id = match.characteristics?.first(where: { $0.uuid == identifier }) else { reject(peer); return }
        peer.readValue(for: id)
    }
    func peripheral(_ peer: CBPeripheral, didUpdateValueFor item: CBCharacteristic, error: Error?) {
        guard error == nil, let value = item.value else { reject(peer); return }
        if item.uuid == identifier {
            guard value == hint, let next = item.service?.characteristics?.first(where: { $0.uuid == port })
            else { reject(peer); return }
            peer.readValue(for: next)
        } else {
            let bytes = [UInt8](value)
            guard bytes.count == 2 else { reject(peer); return }
            peer.openL2CAPChannel(CBL2CAPPSM(bytes[0]) << 8 | CBL2CAPPSM(bytes[1]))
        }
    }
    func peripheral(_ peer: CBPeripheral, didOpen channel: CBL2CAPChannel?, error: Error?) {
        guard result != nil, let channel, let input = channel.inputStream, let output = channel.outputStream
        else { reject(peer); return }
        // Retain this object as well. Releasing the central drops the connection.
        let path = StreamPath(input, output, link, owner: [self, channel] as NSArray) {
            queue.async { self.central?.cancelPeripheralConnection(peer) }
        }
        path.start()
        finish(.success(path))
    }
}

final class L2CAPHost: NSObject, CBPeripheralManagerDelegate, LinkLifetime, @unchecked Sendable {
    private let host: Handle
    private let hint: Data
    private let optional: Bool
    private var manager: CBPeripheralManager?
    private var paths = [UUID: StreamPath]()
    private var psm: CBL2CAPPSM = 0
    private var ready: CheckedContinuation<Void, Error>?
    private var closed = false

    private init(_ host: Handle, _ hint: Data, _ optional: Bool) {
        self.host = host; self.hint = hint; self.optional = optional
    }

    static func start(_ host: Handle, optional: Bool = false) async throws -> L2CAPHost {
        let owner = try L2CAPHost(host, host.bytes("hint"), optional)
        do {
            try await withCheckedThrowingContinuation { continuation in
                queue.async {
                    owner.ready = continuation
                    owner.manager = CBPeripheralManager(delegate: owner, queue: queue)
                    queue.asyncAfter(deadline: .now() + (optional ? 5 : 20)) { owner.fail("L2CAP setup timed out") }
                }
            }
        } catch {
            owner.close()
            throw error
        }
        return owner
    }

    private func fail(_ message: String) {
        ready?.resume(throwing: OpenProxError(message))
        ready = nil
    }

    func peripheralManagerDidUpdateState(_ manager: CBPeripheralManager) {
        guard !closed else { return }
        switch manager.state {
        case .poweredOn where psm == 0: manager.publishL2CAPChannel(withEncryption: false)
        case .unauthorized, .unsupported, .poweredOff:
            // Turning the radio off invalidates the PSM and every channel.
            let started = ready == nil
            psm = 0
            fail("Bluetooth unavailable")
            if started && !optional { host.close() }
        default: break
        }
    }
    func peripheralManager(_ manager: CBPeripheralManager, didPublishL2CAPChannel value: CBL2CAPPSM, error: Error?) {
        guard error == nil, !closed else { fail("Cannot publish an L2CAP channel"); return }
        psm = value
        let profile = CBMutableService(type: service, primary: true)
        profile.characteristics = [(identifier, hint), (port, Data([UInt8(value >> 8), UInt8(value & 255)]))].map {
            CBMutableCharacteristic(type: $0.0, properties: .read, value: $0.1, permissions: .readable)
        }
        manager.removeAllServices()
        manager.add(profile)
    }
    func peripheralManager(_ manager: CBPeripheralManager, didAdd item: CBService, error: Error?) {
        guard error == nil, !closed else { fail("Cannot register the L2CAP service"); return }
        manager.startAdvertising([CBAdvertisementDataServiceUUIDsKey: [service]])
    }
    func peripheralManagerDidStartAdvertising(_ manager: CBPeripheralManager, error: Error?) {
        guard error == nil else { fail("BLE advertising failed"); return }
        ready?.resume()
        ready = nil
    }
    func peripheralManager(_ manager: CBPeripheralManager, didOpen channel: CBL2CAPChannel?, error: Error?) {
        guard !closed, paths.count < 8, let channel, let input = channel.inputStream,
              let output = channel.outputStream, let link = try? host.create("link", "l2cap") else { return }
        let id = UUID()
        let path = StreamPath(input, output, link, owner: channel) { [weak self] in
            queue.async { [weak self] in self?.paths[id] = nil }
        }
        paths[id] = path
        path.start()
    }

    func close() {
        queue.async { [self] in
            guard !closed else { return }
            closed = true
            manager?.stopAdvertising()
            if psm != 0 { manager?.unpublishL2CAPChannel(psm) }
            manager?.removeAllServices()
            for path in paths.values { path.close() }
            paths.removeAll()
        }
    }
}
