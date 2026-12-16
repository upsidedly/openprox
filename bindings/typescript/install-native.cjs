const { copyFileSync } = require("node:fs");
const { join } = require("node:path");
const name = { win32: "openprox_node.dll", darwin: "libopenprox_node.dylib" }[process.platform] ?? "libopenprox_node.so";
const target = process.env.CARGO_TARGET_DIR ?? join(__dirname, "../../target");
copyFileSync(join(target, "release", name), join(__dirname, "dist/openprox.node"));
