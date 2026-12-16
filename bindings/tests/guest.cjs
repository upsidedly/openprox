const assert = require("node:assert/strict");
const { createInterface } = require("node:readline");
const { Nearby } = require("../typescript");

async function run() {
  const [, , directory, address] = process.argv;
  const lines = createInterface({ input: process.stdin });
  const invitation = (await lines[Symbol.asyncIterator]().next()).value;
  lines.close();
  const device = await Nearby.open(directory);
  const direct = await device.advertise("direct", "direct");
  assert.deepEqual(await device.discoveryHint(await direct.invite()), await direct.discoveryHint());
  const packetLink = await direct.openNearbyLink();
  await assert.rejects(packetLink.push(Buffer.alloc(1201)), /packet/i);
  packetLink.close();
  direct.close();
  const local = await device.advertise("local", "127.0.0.1:0");
  const pending = local.accept();
  assert.equal(await local.hasBluetooth(), false);
  assert.ok(await local.invite());
  assert.ok(await local.address());
  local.close();
  await assert.rejects(pending, /closed handle/);
  const first = await device.pair(invitation, address);
  await first.send(await device.id());
  assert.equal(await first.path(), "lan");
  assert.deepEqual(await first.recv(), await first.peer());
  first.close();
  const loop = await device.follow("interop", address);
  const s = await loop.next();
  const data = Buffer.from([0, 255, 128, 1]);
  await assert.rejects(s.sendDatagram(Buffer.alloc(1101)));
  await s.send(data);
  assert.deepEqual(await s.recv(), data);
  await s.sendDatagram(data);
  assert.deepEqual(await s.recvDatagram(), data);
  const bulk = Buffer.alloc(4 * 32769, data);
  const w = await s.openStream();
  await w.write(bulk);
  await w.finish();
  const r = await s.acceptStream();
  const chunks = [];
  for await (const chunk of r) chunks.push(chunk);
  assert.deepEqual(Buffer.concat(chunks), bulk);
  r.close();
  await s.send("ok");
  assert.equal((await s.recv()).toString(), "done");
  s.close();
  loop.close();
  device.close();
  console.log("ok");
}

run().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
