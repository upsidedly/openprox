import Foundation

/// Network credentials and endpoint, received only inside an authenticated session.
struct HotspotDetails: Equatable {
    let ssid: String, passphrase: String, address: String
    let port: UInt16

    init(_ data: Data) throws {
        var bytes = [UInt8](data)[...]
        func take(_ count: Int) throws -> ArraySlice<UInt8> {
            guard bytes.count >= count else { throw OpenProxError("Invalid network details") }
            defer { bytes = bytes.dropFirst(count) }
            return bytes.prefix(count)
        }
        func text() throws -> String {
            let size = Int(try take(1).first!)
            guard (1...64).contains(size), let value = String(bytes: try take(size), encoding: .utf8)
            else { throw OpenProxError("Invalid network details") }
            return value
        }
        ssid = try text()
        passphrase = try text()
        let ip = [UInt8](try take(4))
        let end = [UInt8](try take(2))
        port = UInt16(end[0]) << 8 | UInt16(end[1])
        guard bytes.isEmpty, port != 0, ip[0] == 10 || ip[0] == 192 && ip[1] == 168
            || ip[0] == 172 && (16...31).contains(ip[1]) else { throw OpenProxError("Invalid network details") }
        address = ip.map(String.init).joined(separator: ".")
    }
}

#if os(iOS)
import Network
import NetworkExtension

/// Joins an Android host's local-only hotspot. iOS asks the user to approve it.
/// The app needs the Hotspot Configuration capability.
enum Hotspot {
    static func join(_ session: Handle, link: Handle) async throws -> (WiFiPath, String) {
        let details = try await background { try HotspotDetails(session.call("request_path", Data(), "hotspot").1) }
        let config = NEHotspotConfiguration(ssid: details.ssid, passphrase: details.passphrase, isWEP: false)
        config.joinOnce = true
        try await NEHotspotConfigurationManager.shared.apply(config)
        let parameters = NWParameters.udp
        parameters.requiredInterfaceType = .wifi
        let connection = NWConnection(host: .init(details.address), port: .init(rawValue: details.port)!, using: parameters)
        let path = WiFiPath(connection, link)
        path.begin()
        return (path, details.ssid)
    }
    static func leave(_ ssid: String) {
        NEHotspotConfigurationManager.shared.removeConfiguration(forSSID: ssid)
    }
}
#endif
