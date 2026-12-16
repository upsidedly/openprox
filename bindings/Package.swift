// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "OpenProx",
    platforms: [.macOS(.v13), .iOS(.v16)],
    products: [.library(name: "OpenProx", targets: ["OpenProx"])],
    targets: [
        .systemLibrary(name: "COpenProx", path: "native/include"),
        .target(name: "OpenProx", dependencies: ["COpenProx"], path: "apple",
                linkerSettings: [.linkedFramework("Security"), .linkedFramework("CoreBluetooth"),
                                 .linkedFramework("NetworkExtension", .when(platforms: [.iOS]))])
    ]
)
