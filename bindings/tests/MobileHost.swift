import Foundation

@main struct MobileHost {
    static func main() async throws {
        try parse()
        for path in ["ble", "l2cap"] { try await run(path) }
    }

    static func parse() throws {
        // The same bytes are produced by the Java encoder in MobileGuest.
        let bytes = Data([4]) + Data("room".utf8) + Data([8]) + Data("password".utf8) + Data([192, 168, 49, 1, 1, 2])
        let details = try HotspotDetails(bytes)
        guard details.ssid == "room", details.passphrase == "password", details.address == "192.168.49.1",
              details.port == 258 else { throw OpenProxError("Network details mismatch") }
        for bad in [bytes.dropLast(), bytes + Data([0]), Data([0])] where (try? HotspotDetails(Data(bad))) != nil {
            throw OpenProxError("Malformed network details accepted")
        }
    }

    static func run(_ path: String) async throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: dir) }
        let device = try Handle(0).create("open", dir.appendingPathComponent("host").path)
        let host = try device.create("advertise", "mobile", "direct")
        let link = try host.create("link", path, "")
        let service = Service(host, [])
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
        if path == "l2cap" {
            // A loopback TCP stream stands in for the radio channel beneath the real framing.
            let port = [UInt8](rx.readData(ofLength: 2))
            var input: InputStream?, output: OutputStream?
            Stream.getStreamsToHost(withName: "127.0.0.1", port: Int(port[0]) << 8 | Int(port[1]),
                                    inputStream: &input, outputStream: &output)
            StreamPath(input!, output!, link).start()
        } else { DispatchQueue.global().async {
            defer { link.close() }
            do {
                while let prefix = rx.readData(ofLength: 1).first {
                    let size = prefix
                    _ = try link.bytes("ingest", rx.readData(ofLength: Int(size)))
                    let part = try link.bytes("fragment", Data([20]))
                    try tx.write(contentsOf: Data([UInt8(part.count)]) + part)
                }
            } catch { service.close() }
        } }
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
