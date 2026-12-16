package org.openprox;

import android.bluetooth.*;
import android.bluetooth.le.*;
import android.content.Context;
import android.os.ParcelUuid;
import java.io.IOException;
import java.util.*;
import java.util.concurrent.*;
import static android.bluetooth.BluetoothGatt.*;
import static android.bluetooth.BluetoothGattCharacteristic.*;
import static org.openprox.OpenProx.Handle;

/** A central serializes ATT operations. A peripheral has one packet link per central. */
@SuppressWarnings("deprecation") // API 29-compatible read and write callbacks.
final class Bluetooth extends Nearby.Radio {
    static final UUID SERVICE = UUID.fromString("d1775ac0-b855-4ea7-b48e-237d631e9a01");
    static final UUID ID = UUID.fromString("d1775ac0-b855-4ea7-b48e-237d631e9a02");
    static final UUID DATA = UUID.fromString("d1775ac0-b855-4ea7-b48e-237d631e9a03");
    private final Map<BluetoothDevice, Client> peers = new HashMap<>();
    private final BlockingQueue<BluetoothDevice> candidates = new ArrayBlockingQueue<>(16);
    private BluetoothLeScanner scanner;
    private BluetoothLeAdvertiser advertiser;
    private BluetoothGattServer server;
    private BluetoothGatt connection;
    private Thread worker;

    Bluetooth(Context context, Handle host, Handle link, byte[] hint) { super(context, host, link, hint); }

    @Override synchronized void start() throws IOException {
        BluetoothManager manager = context.getSystemService(BluetoothManager.class);
        BluetoothAdapter adapter = manager == null ? null : manager.getAdapter();
        if (adapter == null || !adapter.isEnabled()) throw new IOException("Bluetooth unavailable");
        if (host == null) {
            scanner = adapter.getBluetoothLeScanner();
            if (scanner == null) throw new IOException("BLE scanning unavailable");
            scanner.startScan(Collections.singletonList(new ScanFilter.Builder()
                    .setServiceUuid(new ParcelUuid(SERVICE)).build()),
                new ScanSettings.Builder().setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY).build(), results);
            worker = new Thread(this::run, "OpenProx GATT");
            worker.start();
        } else {
            advertiser = adapter.getBluetoothLeAdvertiser();
            if (advertiser == null) throw new IOException("BLE advertising unavailable");
            server = manager.openGattServer(context, callbacks);
            BluetoothGattService profile = new BluetoothGattService(SERVICE, BluetoothGattService.SERVICE_TYPE_PRIMARY);
            profile.addCharacteristic(new BluetoothGattCharacteristic(ID, PROPERTY_READ, PERMISSION_READ));
            profile.addCharacteristic(new BluetoothGattCharacteristic(DATA, PROPERTY_READ | PROPERTY_WRITE,
                PERMISSION_READ | PERMISSION_WRITE));
            if (server == null || !server.addService(profile)) throw new IOException("GATT service failed");
        }
    }

    private static final class Client {
        final Handle packets;
        final byte[] size;
        Client(Handle packets, byte limit) { this.packets = packets; size = new byte[]{limit}; }
    }

    private final AdvertiseCallback advertising = new AdvertiseCallback() {
        @Override public void onStartSuccess(AdvertiseSettings settings) { ready.complete(null); }
        @Override public void onStartFailure(int code) { fail("BLE advertising error " + code); }
    };

    private final BluetoothGattServerCallback callbacks = new BluetoothGattServerCallback() {
        @Override public void onServiceAdded(int status, BluetoothGattService service) {
            synchronized (Bluetooth.this) {
                if (closed) return;
                if (status != GATT_SUCCESS) { fail("Cannot register GATT service"); return; }
                try {
                    advertiser.startAdvertising(new AdvertiseSettings.Builder().setConnectable(true)
                        .setAdvertiseMode(AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY).build(),
                        new AdvertiseData.Builder().addServiceUuid(new ParcelUuid(SERVICE)).build(), advertising);
                } catch (RuntimeException e) { fail(e.toString()); }
            }
        }
        @Override public void onConnectionStateChange(BluetoothDevice peer, int status, int state) {
            if (state == BluetoothProfile.STATE_DISCONNECTED) synchronized (Bluetooth.this) {
                Client c = peers.remove(peer);
                if (c != null) c.packets.close();
            }
        }
        @Override public void onCharacteristicReadRequest(BluetoothDevice peer, int request, int offset,
                                                         BluetoothGattCharacteristic ch) {
            synchronized (Bluetooth.this) {
                if (closed) return;
                byte[] data = null;
                try {
                    Client c = peers.get(peer);
                    if (offset == 0 && ID.equals(ch.getUuid())) data = hint;
                    if (offset == 0 && DATA.equals(ch.getUuid()) && c != null)
                        data = c.packets.bytes("fragment", c.size);
                } catch (IOException ignored) { /* report a GATT failure below */ }
                server.sendResponse(peer, request, data == null ? GATT_FAILURE : GATT_SUCCESS, 0, data);
            }
        }
        @Override public void onCharacteristicWriteRequest(BluetoothDevice peer, int request,
                BluetoothGattCharacteristic ch, boolean prepared, boolean response, int offset, byte[] data) {
            synchronized (Bluetooth.this) {
                if (closed) return;
                int status = GATT_FAILURE;
                if (response && !prepared && offset == 0 && DATA.equals(ch.getUuid()) && data.length > 0) {
                    try {
                        Client c = peers.get(peer);
                        int limit = data[0] & 255;
                        if (data.length == 1 && limit >= 20 && limit <= 180 && (c != null || peers.size() < 8)) {
                            if (c != null) c.packets.close();
                            peers.put(peer, new Client(host.create("link", "ble", ""), data[0]));
                            status = GATT_SUCCESS;
                        } else if (c != null && data.length > 1 && data.length <= (c.size[0] & 255)) {
                            c.packets.bytes("ingest", data);
                            status = GATT_SUCCESS;
                        }
                    } catch (IOException ignored) { /* reject the request */ }
                }
                if (response) server.sendResponse(peer, request, status, 0, null);
            }
        }
    };

    private final ScanCallback results = new ScanCallback() {
        @Override public void onScanResult(int type, ScanResult result) {
            if (!closed && !candidates.contains(result.getDevice())) candidates.offer(result.getDevice());
        }
        @Override public void onScanFailed(int error) { fail("BLE scan failed " + error); }
    };

    private static final class Central extends BluetoothGattCallback {
        private final BlockingQueue<byte[]> replies = new ArrayBlockingQueue<>(4);
        private static final byte[] ERROR = new byte[0], OK = {1};
        int limit = 20;

        @Override public void onConnectionStateChange(BluetoothGatt gatt, int status, int state) {
            replies.offer(status == GATT_SUCCESS && state == BluetoothProfile.STATE_CONNECTED ? OK : ERROR);
        }
        @Override public void onServicesDiscovered(BluetoothGatt gatt, int status) {
            replies.offer(status == GATT_SUCCESS ? OK : ERROR);
        }
        @Override public void onMtuChanged(BluetoothGatt gatt, int mtu, int status) {
            if (status == GATT_SUCCESS) limit = Math.min(180, Math.max(20, mtu - 3));
            replies.offer(OK);
        }
        @Override public void onCharacteristicRead(BluetoothGatt gatt, BluetoothGattCharacteristic c, int status) {
            replies.offer(status == GATT_SUCCESS && c.getValue() != null ? c.getValue().clone() : ERROR);
        }
        @Override public void onCharacteristicWrite(BluetoothGatt gatt, BluetoothGattCharacteristic c, int status) {
            replies.offer(status == GATT_SUCCESS ? OK : ERROR);
        }

        byte[] await(boolean started) throws IOException, InterruptedException {
            byte[] result = started ? replies.poll(6, TimeUnit.SECONDS) : null;
            if (result == null || result.length == 0) throw new IOException("GATT operation failed");
            return result;
        }
        void write(BluetoothGatt gatt, BluetoothGattCharacteristic ch, byte[] data) throws IOException, InterruptedException {
            ch.setWriteType(WRITE_TYPE_DEFAULT);
            await(ch.setValue(data) && gatt.writeCharacteristic(ch));
        }
    }

    private void run() {
        try {
            while (!closed) {
                BluetoothDevice peer = candidates.take();
                Central client = new Central();
                BluetoothGatt gatt;
                synchronized (this) {
                    if (closed) return;
                    connection = gatt = peer.connectGatt(context, false, client, BluetoothDevice.TRANSPORT_LE);
                }
                if (gatt == null) continue;
                try {
                    client.await(true);
                    client.await(gatt.discoverServices());
                    BluetoothGattService service = gatt.getService(SERVICE);
                    if (service == null) continue;
                    BluetoothGattCharacteristic id = service.getCharacteristic(ID);
                    BluetoothGattCharacteristic data = service.getCharacteristic(DATA);
                    if (id == null || data == null || !Arrays.equals(hint, client.await(gatt.readCharacteristic(id)))) continue;
                    synchronized (this) {
                        if (closed) return;
                        scanner.stopScan(results);
                        scanner = null;
                    }
                    if (gatt.requestMtu(183)) client.await(true);
                    byte[] size = {(byte)client.limit};
                    client.write(gatt, data, size);
                    ready.complete(null);
                    while (!closed) {
                        byte[] frame = link.bytes("fragment", size);
                        if (frame.length > 1) client.write(gatt, data, frame);
                        byte[] received = client.await(gatt.readCharacteristic(data));
                        link.bytes("ingest", received);
                        if (frame.length == 1 && received.length == 1) Thread.sleep(15);
                    }
                } catch (IOException e) {
                    if (scanner == null) { fail(e.toString()); return; }
                } finally {
                    synchronized (this) {
                        if (connection == gatt) { gatt.close(); connection = null; }
                    }
                }
            }
        } catch (InterruptedException e) { Thread.currentThread().interrupt(); }
          catch (RuntimeException e) { fail(e.toString()); }
    }

    @Override void stop() {
        if (worker != null) worker.interrupt();
        for (Client client : peers.values()) client.packets.close();
        peers.clear();
        if (scanner != null) scanner.stopScan(results);
        if (connection != null) { connection.close(); connection = null; }
        if (advertiser != null) advertiser.stopAdvertising(advertising);
        if (server != null) server.close();
    }
}
