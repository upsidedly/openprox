// swift-tools-version: 5.9
import PackageDescription

let googleNearby = Context.environment["OPENPROX_GOOGLE_NEARBY"] == "1"
let package = Package(
    name: "OpenProx",
    platforms: [.macOS(.v13), .iOS(.v16)],
    products: [.library(name: "OpenProx", targets: ["OpenProx"])],
    dependencies: googleNearby ? [
        .package(url: "https://github.com/google/nearby.git",
                 revision: "a704de5678cef82d7f7bd37a962e1bb4dda294b4")
    ] : [],
    targets: [
        .systemLibrary(name: "COpenProx", path: "native/include"),
        .target(name: "OpenProx", dependencies: googleNearby ? [
            "COpenProx", .product(name: "NearbyConnections", package: "nearby", condition: .when(platforms: [.iOS]))
        ] : ["COpenProx"], path: "apple",
                linkerSettings: [.linkedFramework("Security"), .linkedFramework("CoreBluetooth")])
    ]
)
