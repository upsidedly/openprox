import Foundation

@main struct MobileHost {
    static func main() async throws {
        for path in ["ble", "nearby"] { try await run(path) }
    }

    static func run(_ path: String) async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        let device = try Handle(0).create("open", dir.appendingPathComponent("host").path)
        let host = try device.create("advertise", "mobile", "direct")
        let link = try host.create("link", path, "")
        let service = Service(host, nil)
        let invitation = try Data(service.invite().utf8)
        let input = Pipe(), output = Pipe()
        let child = Process()
        child.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        child.arguments = ["java", "-Djava.library.path=target", "-cp", "target/android-classes",
                           "org.openprox.MobileGuest", dir.appendingPathComponent("guest").path, path]
        child.standardInput = input
        child.standardOutput = output
        try child.run()
        defer { if child.isRunning { child.terminate() } }
        let tx = input.fileHandleForWriting, rx = output.fileHandleForReading
        try tx.write(contentsOf: Data([0, UInt8(invitation.count)]) + invitation)
        let expected = try host.bytes("hint")
        guard rx.readData(ofLength: 16) == expected else { throw OpenProxError("Discovery hint mismatch") }
        DispatchQueue.global().async {
            defer { link.close() }
            do {
                while let prefix = rx.readData(ofLength: 1).first {
                    if path == "nearby" {
                        guard let low = rx.readData(ofLength: 1).first else { break }
                        let count = Int(prefix) * 256 + Int(low)
                        if count > 0 { _ = try link.bytes("push", rx.readData(ofLength: count)) }
                        let packet = try link.bytes("poll")
                        try tx.write(contentsOf: Data([UInt8(packet.count >> 8), UInt8(packet.count & 255)]) + packet)
                        continue
                    }
                    let size = prefix
                    _ = try link.bytes("ingest", rx.readData(ofLength: Int(size)))
                    let part = try link.bytes("fragment", Data([20]))
                    try tx.write(contentsOf: Data([UInt8(part.count)]) + part)
                }
            } catch { service.close() }
        }
        let peer = try await service.accept()
        guard try peer.activePath() == path else { throw OpenProxError("Wrong path") }
        let id = try await peer.recv()
        guard try id == peer.peer() else { throw OpenProxError("Peer mismatch") }
        try await peer.send(device.bytes("id"))
        guard try await peer.recvDatagram() == Data([0, 255, 1]) else { throw OpenProxError("Datagram mismatch") }
        let stream = try await peer.acceptStream()
        var result = Data()
        while true {
            let part = try await stream.read()
            if part.isEmpty { break }
            result.append(part)
        }
        guard result == Data(count: 8192) else { throw OpenProxError("Stream mismatch") }
        let file = dir.appendingPathComponent("received")
        try Data().write(to: file)
        let fileOutput = try FileHandle(forWritingTo: file)
        let count = try await peer.receiveFile(into: fileOutput, maxBytes: 66000)
        try fileOutput.close()
        guard count == 65537, try Data(contentsOf: file) == Data(repeating: 219, count: 65537) else {
            throw OpenProxError("File mismatch")
        }
        try await peer.sendFile(file)
        // The receiver deliberately sets a smaller limit on the second copy.
        try await peer.sendFile(file)
        try await peer.send(Data("ok".utf8))
        child.waitUntilExit()
        guard child.terminationStatus == 0 else { throw OpenProxError("JVM failed") }
        print("Swift ↔ Java/JNI passed over \(path)")
    }
}
