package org.openprox;

import android.bluetooth.*;
import android.bluetooth.le.*;
import android.content.*;
import android.os.ParcelUuid;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.*;
import java.util.concurrent.*;
import static android.bluetooth.BluetoothGatt.GATT_SUCCESS;
import static org.openprox.OpenProx.Handle;

/**
 * Connection-oriented Bluetooth. Classic uses an RFCOMM service record whose UUID
 * derives from the discovery identifier. L2CAP uses a BLE advertisement and two
 * readable attributes to publish its dynamically assigned port (PSM).
 * Neither asks the OS to bond. The QUIC handshake authenticates both peers.
 */
final class Streams extends Nearby.Radio {
    static final UUID SERVICE = UUID.fromString("d1775ac0-b855-4ea7-b48e-237d631e9b01");
    static final UUID ID = UUID.fromString("d1775ac0-b855-4ea7-b48e-237d631e9b02");
    static final UUID PSM = UUID.fromString("d1775ac0-b855-4ea7-b48e-237d631e9b03");

    private final boolean classic;
    private final BlockingQueue<BluetoothDevice> candidates = new LinkedBlockingQueue<>(32);
    private final Set<BluetoothSocket> sockets = new HashSet<>();
    private BluetoothAdapter adapter;
    private BluetoothServerSocket listener;
    private BluetoothGattServer server;
    private BluetoothLeAdvertiser advertiser;
    private BluetoothLeScanner scanner;
    private BluetoothGatt gatt;
    private Thread worker;
    private boolean receiving;

    Streams(Context context, Handle host, Handle link, byte[] hint, boolean classic) {
        super(context, host, link, hint);
        this.classic = classic;
    }

    /** Formats the 16-byte identifier as an RFC 9562 version 8 UUID. */
    static UUID uuid(byte[] hint) {
        ByteBuffer value = ByteBuffer.wrap(hint);
        long high = value.getLong() & ~0xF000L | 0x8000L;
        long low = value.getLong() & 0x3FFFFFFFFFFFFFFFL | 0x8000000000000000L;
        return new UUID(high, low);
    }

    @Override synchronized void start() throws IOException {
        BluetoothManager manager = context.getSystemService(BluetoothManager.class);
        adapter = manager == null ? null : manager.getAdapter();
        if (adapter == null || !adapter.isEnabled()) throw new IOException("Bluetooth unavailable");
        if (host != null) {
            listener = classic ? adapter.listenUsingInsecureRfcommWithServiceRecord("OpenProx", uuid(hint))
                : adapter.listenUsingInsecureL2capChannel();
            if (classic) ready.complete(null);
            else publish(manager);
            worker = new Thread(this::accept, "OpenProx Bluetooth listener");
        } else {
            if (classic) discover();
            else {
                scanner = adapter.getBluetoothLeScanner();
                if (scanner == null) throw new IOException("BLE scanning unavailable");
                scanner.startScan(Collections.singletonList(new ScanFilter.Builder()
                        .setServiceUuid(new ParcelUuid(SERVICE)).build()),
                    new ScanSettings.Builder().setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY).build(), results);
            }
            worker = new Thread(this::dial, "OpenProx Bluetooth client");
        }
        worker.start();
    }

    // Host

    private void publish(BluetoothManager manager) throws IOException {
        advertiser = adapter.getBluetoothLeAdvertiser();
        if (advertiser == null) throw new IOException("BLE advertising unavailable");
        int port = listener.getPsm();
        byte[] psm = {(byte)(port >> 8), (byte)port};
        server = manager.openGattServer(context, new BluetoothGattServerCallback() {
            @Override public void onServiceAdded(int status, BluetoothGattService service) {
                synchronized (Streams.this) {
                    if (closed) return;
                    if (status != GATT_SUCCESS) { fail("Cannot register L2CAP service"); return; }
                    try {
                        advertiser.startAdvertising(new AdvertiseSettings.Builder().setConnectable(true)
                            .setAdvertiseMode(AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY).build(),
                            new AdvertiseData.Builder().addServiceUuid(new ParcelUuid(SERVICE)).build(), advertising);
                    } catch (RuntimeException e) { fail(e.toString()); }
                }
            }
            @Override public void onCharacteristicReadRequest(BluetoothDevice peer, int request, int offset,
                                                             BluetoothGattCharacteristic ch) {
                synchronized (Streams.this) {
                    if (closed) return;
                    byte[] value = offset != 0 ? null : ID.equals(ch.getUuid()) ? hint
                        : PSM.equals(ch.getUuid()) ? psm : null;
                    server.sendResponse(peer, request, value == null ? BluetoothGatt.GATT_FAILURE : GATT_SUCCESS, 0, value);
                }
            }
        });
        BluetoothGattService profile = new BluetoothGattService(SERVICE, BluetoothGattService.SERVICE_TYPE_PRIMARY);
        for (UUID id : new UUID[] {ID, PSM})
            profile.addCharacteristic(new BluetoothGattCharacteristic(id, BluetoothGattCharacteristic.PROPERTY_READ,
                BluetoothGattCharacteristic.PERMISSION_READ));
        if (server == null || !server.addService(profile)) throw new IOException("L2CAP service failed");
    }

    private final AdvertiseCallback advertising = new AdvertiseCallback() {
        @Override public void onStartSuccess(AdvertiseSettings settings) { ready.complete(null); }
        @Override public void onStartFailure(int code) { fail("BLE advertising error " + code); }
    };

    private void accept() {
        try {
            while (!closed) {
                BluetoothSocket socket = listener.accept();
                synchronized (this) {
                    if (closed || sockets.size() >= 8) { Packets.quietly(socket); continue; }
                    sockets.add(socket);
                }
                new Thread(() -> {
                    try { Packets.stream(socket.getInputStream(), socket.getOutputStream(), socket,
                        host.create("link", classic ? "classic" : "l2cap", "")); }
                    catch (IOException ended) { Packets.quietly(socket); }
                    synchronized (Streams.this) { sockets.remove(socket); }
                }, "OpenProx Bluetooth peer").start();
            }
        } catch (IOException e) { if (!closed) fail(e.toString()); }
    }

    // Client

    private final BroadcastReceiver found = new BroadcastReceiver() {
        @Override @SuppressWarnings("deprecation") public void onReceive(Context c, Intent intent) {
            if (BluetoothDevice.ACTION_FOUND.equals(intent.getAction()))
                offer(intent.getParcelableExtra(BluetoothDevice.EXTRA_DEVICE));
        }
    };

    private void discover() throws IOException {
        for (BluetoothDevice device : adapter.getBondedDevices()) offer(device);
        context.registerReceiver(found, new IntentFilter(BluetoothDevice.ACTION_FOUND));
        receiving = true;
        if (!adapter.startDiscovery()) throw new IOException("Bluetooth discovery unavailable");
    }

    private void offer(BluetoothDevice device) {
        if (device == null || closed || candidates.contains(device)) return;
        if (classic) {
            // Skip headsets, watches and other devices that cannot host an application.
            BluetoothClass type = device.getBluetoothClass();
            int major = type == null ? BluetoothClass.Device.Major.UNCATEGORIZED : type.getMajorDeviceClass();
            if (major != BluetoothClass.Device.Major.PHONE && major != BluetoothClass.Device.Major.COMPUTER
                && major != BluetoothClass.Device.Major.UNCATEGORIZED) return;
        }
        candidates.offer(device);
    }

    private final ScanCallback results = new ScanCallback() {
        @Override public void onScanResult(int type, ScanResult result) { offer(result.getDevice()); }
        @Override public void onScanFailed(int error) { fail("BLE scan failed " + error); }
    };

    private void dial() {
        try {
            while (!closed) {
                BluetoothDevice peer = candidates.poll(2, TimeUnit.SECONDS);
                if (peer == null) {
                    if (classic && !adapter.isDiscovering()) adapter.startDiscovery();
                    continue;
                }
                BluetoothSocket socket = null;
                try {
                    if (classic) {
                        // An inquiry in progress slows or prevents an outgoing connection.
                        adapter.cancelDiscovery();
                        socket = peer.createInsecureRfcommSocketToServiceRecord(uuid(hint));
                    } else {
                        int port = port(peer);
                        if (port == 0) continue;
                        socket = peer.createInsecureL2capChannel(port);
                    }
                    synchronized (this) {
                        if (closed) { Packets.quietly(socket); return; }
                        sockets.add(socket);
                    }
                    socket.connect();
                } catch (IOException e) {
                    Packets.quietly(socket);
                    synchronized (this) { sockets.remove(socket); }
                    continue;
                } finally { closeGatt(); }
                synchronized (this) { stopDiscovery(); }
                ready.complete(null);
                Packets.stream(socket.getInputStream(), socket.getOutputStream(), socket, link);
            }
        } catch (InterruptedException e) { Thread.currentThread().interrupt(); }
          catch (IOException | RuntimeException e) { if (!closed) fail(e.toString()); }
    }

    /** Returns zero when this peripheral hosts a different service. */
    @SuppressWarnings("deprecation") // API 29-compatible read callbacks.
    private int port(BluetoothDevice peer) throws IOException, InterruptedException {
        Bluetooth.Central client = new Bluetooth.Central();
        BluetoothGatt connection;
        synchronized (this) {
            if (closed) return 0;
            connection = gatt = peer.connectGatt(context, false, client, BluetoothDevice.TRANSPORT_LE);
        }
        if (connection == null) return 0;
        client.await(true);
        client.await(connection.discoverServices());
        BluetoothGattService service = connection.getService(SERVICE);
        if (service == null) return 0;
        BluetoothGattCharacteristic id = service.getCharacteristic(ID), psm = service.getCharacteristic(PSM);
        if (id == null || psm == null || !Arrays.equals(hint, client.await(connection.readCharacteristic(id)))) return 0;
        byte[] value = client.await(connection.readCharacteristic(psm));
        return value.length == 2 ? (value[0] & 255) << 8 | value[1] & 255 : 0;
    }

    private synchronized void closeGatt() {
        if (gatt != null) { gatt.close(); gatt = null; }
    }

    private void stopDiscovery() {
        if (receiving) {
            receiving = false;
            context.unregisterReceiver(found);
            adapter.cancelDiscovery();
        }
        if (scanner != null) { scanner.stopScan(results); scanner = null; }
    }

    @Override void stop() {
        if (worker != null) worker.interrupt();
        Packets.quietly(listener);
        for (BluetoothSocket socket : sockets) Packets.quietly(socket);
        stopDiscovery();
        closeGatt();
        if (advertiser != null) advertiser.stopAdvertising(advertising);
        if (server != null) server.close();
    }
}
