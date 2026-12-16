package org.openprox;

import android.content.Context;
import android.net.*;
import android.net.wifi.*;
import android.net.wifi.p2p.*;
import android.os.Looper;
import java.io.IOException;
import java.net.*;
import java.security.SecureRandom;
import java.util.*;
import java.util.concurrent.*;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.openprox.OpenProx.Handle;

/**
 * Wi-Fi Direct groups and local-only hotspots. The host creates a temporary network
 * and returns its credentials over the authenticated session, so neither device
 * shows a pairing code and an outsider never sees the password.
 */
final class Groups {
    static final String DIRECT = "wifi-direct", HOTSPOT = "hotspot";
    private Groups() {}

    private static <T> T await(CompletableFuture<T> result, int seconds) throws IOException {
        try { return result.get(seconds, TimeUnit.SECONDS); }
        catch (InterruptedException e) { Thread.currentThread().interrupt(); throw new IOException(e); }
        catch (ExecutionException | TimeoutException e) { throw new IOException("Wi-Fi setup failed", e); }
    }

    private static WifiP2pManager.ActionListener action(CompletableFuture<Void> done) {
        return new WifiP2pManager.ActionListener() {
            @Override public void onSuccess() { done.complete(null); }
            @Override public void onFailure(int reason) { done.completeExceptionally(new IOException("Wi-Fi Direct error " + reason)); }
        };
    }

    /** One peer-to-peer framework registration, used by either role. */
    private static final class Direct implements AutoCloseable {
        final WifiP2pManager manager;
        final WifiP2pManager.Channel channel;
        private boolean requested;

        Direct(Context context) throws IOException {
            manager = context.getSystemService(WifiP2pManager.class);
            channel = manager == null ? null : manager.initialize(context, Looper.getMainLooper(), null);
            if (channel == null) throw new IOException("Wi-Fi Direct unavailable");
        }

        InetAddress join(String name, String passphrase, boolean owner) throws IOException {
            WifiP2pInfo current = info();
            // Another application may own the group. Leave it untouched.
            if (current != null && current.groupFormed) throw new IOException("Wi-Fi Direct is in use");
            WifiP2pConfig config = new WifiP2pConfig.Builder().setNetworkName(name).setPassphrase(passphrase)
                .enablePersistentMode(false).build();
            CompletableFuture<Void> started = new CompletableFuture<>();
            requested = true;
            if (owner) manager.createGroup(channel, config, action(started));
            else manager.connect(channel, config, action(started));
            await(started, 10);
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(15);
            while (System.nanoTime() < deadline) {
                WifiP2pInfo state = info();
                if (state != null && state.groupFormed && state.groupOwnerAddress != null) {
                    if (state.isGroupOwner != owner) throw new IOException("Unexpected Wi-Fi Direct role");
                    return state.groupOwnerAddress;
                }
                try { Thread.sleep(200); }
                catch (InterruptedException e) { Thread.currentThread().interrupt(); throw new IOException(e); }
            }
            throw new IOException("Wi-Fi Direct group timed out");
        }

        private WifiP2pInfo info() throws IOException {
            CompletableFuture<WifiP2pInfo> result = new CompletableFuture<>();
            manager.requestConnectionInfo(channel, result::complete);
            return await(result, 5);
        }

        @Override public void close() {
            CompletableFuture<Void> ignored = new CompletableFuture<>();
            if (requested) {
                manager.cancelConnect(channel, action(ignored));
                manager.removeGroup(channel, action(ignored));
            }
            channel.close();
        }
    }

    /** A host's shared network. It starts with the first offer and stops after the last peer. */
    static final class Host implements OpenProx.Path {
        private final Context context;
        private final Handle service;
        private final String kind;
        private final Set<DatagramSocket> sockets = new HashSet<>();
        private AutoCloseable network;
        private String ssid, passphrase;
        private Inet4Address address;
        private boolean closed;

        Host(Context context, Handle service, String kind) {
            this.context = context; this.service = service; this.kind = kind;
        }

        /** Returns setup details while a worker waits for the client to arrive. */
        synchronized byte[] open() throws IOException {
            if (closed) throw new IOException("Service closed");
            if (sockets.size() >= 8) throw new IOException("Too many peers");
            DatagramSocket socket = null;
            try {
                if (network == null) {
                    if (kind.equals(DIRECT)) direct(); else hotspot();
                }
                // Binding to the group address keeps other interfaces from reaching the socket.
                socket = new DatagramSocket(0, address);
                byte[] details = new Packets.Network(ssid, passphrase, address, socket.getLocalPort()).encode();
                Handle link = service.create("link", kind, "");
                DatagramSocket peer = socket;
                sockets.add(peer);
                new Thread(() -> {
                    // Joining a hotspot includes a system prompt on the client.
                    try { Packets.datagrams(peer, link, 90000); }
                    catch (IOException ended) { /* the session keeps its other path */ }
                    finally { release(peer); }
                }, "OpenProx Wi-Fi peer").start();
                return details;
            } catch (IOException | RuntimeException e) {
                if (socket != null) release(socket); else release(null);
                throw e instanceof IOException ? (IOException)e : new IOException("Wi-Fi network unavailable", e);
            }
        }

        private void direct() throws IOException {
            Direct direct = new Direct(context);
            network = direct;
            byte[] random = new byte[12];
            new SecureRandom().nextBytes(random);
            StringBuilder hex = new StringBuilder();
            for (byte b : random) hex.append(String.format(Locale.ROOT, "%02x", b));
            ssid = "DIRECT-" + hex.substring(0, 8);
            passphrase = hex.substring(8);
            InetAddress owner = direct.join(ssid, passphrase, true);
            if (!(owner instanceof Inet4Address)) throw new IOException("No IPv4 group address");
            address = (Inet4Address)owner;
        }

        @SuppressWarnings("deprecation") // API 29 reports credentials through WifiConfiguration.
        private void hotspot() throws IOException {
            WifiManager wifi = context.getSystemService(WifiManager.class);
            if (wifi == null) throw new IOException("Wi-Fi unavailable");
            Set<Inet4Address> before = addresses();
            CompletableFuture<WifiManager.LocalOnlyHotspotReservation> started = new CompletableFuture<>();
            // A reservation that arrives after a timeout is released immediately.
            network = () -> {
                started.cancel(false);
                if (!started.isCompletedExceptionally()) started.join().close();
            };
            wifi.startLocalOnlyHotspot(new WifiManager.LocalOnlyHotspotCallback() {
                @Override public void onStarted(WifiManager.LocalOnlyHotspotReservation value) {
                    if (!started.complete(value)) value.close();
                }
                @Override public void onFailed(int reason) {
                    started.completeExceptionally(new IOException("Hotspot error " + reason));
                }
            }, new android.os.Handler(Looper.getMainLooper()));
            WifiManager.LocalOnlyHotspotReservation active = await(started, 15);
            if (android.os.Build.VERSION.SDK_INT >= 30) {
                ssid = active.getSoftApConfiguration().getSsid();
                passphrase = active.getSoftApConfiguration().getPassphrase();
            } else {
                ssid = active.getWifiConfiguration().SSID;
                passphrase = active.getWifiConfiguration().preSharedKey;
            }
            if (ssid == null || passphrase == null) throw new IOException("Hotspot has no password");
            // Android exposes no accessor for the hotspot address. It is the one that just appeared.
            for (int i = 0; i < 25; i++) {
                Set<Inet4Address> added = addresses();
                added.removeAll(before);
                if (!added.isEmpty()) { address = added.iterator().next(); return; }
                try { Thread.sleep(200); }
                catch (InterruptedException e) { Thread.currentThread().interrupt(); throw new IOException(e); }
            }
            throw new IOException("Hotspot address not found");
        }

        private static Set<Inet4Address> addresses() throws IOException {
            Set<Inet4Address> result = new HashSet<>();
            for (NetworkInterface item : Collections.list(NetworkInterface.getNetworkInterfaces()))
                for (InetAddress value : Collections.list(item.getInetAddresses()))
                    if (value instanceof Inet4Address && value.isSiteLocalAddress()) result.add((Inet4Address)value);
            return result;
        }

        private synchronized void release(DatagramSocket socket) {
            if (socket != null) { socket.close(); sockets.remove(socket); }
            if (!sockets.isEmpty() || network == null) return;
            try { network.close(); } catch (Exception ignored) { /* the OS already stopped it */ }
            network = null;
        }

        @Override public synchronized void close() {
            closed = true;
            for (DatagramSocket socket : sockets) socket.close();
            sockets.clear();
            release(null);
        }
    }

    /** Joins the network described by the host and attaches a UDP path. */
    static final class Client extends Nearby.Radio {
        private final Handle session;
        private final String kind;
        private DatagramSocket socket;
        private Direct direct;
        private ConnectivityManager networks;
        private ConnectivityManager.NetworkCallback callback;

        Client(Context context, Handle session, Handle link, String kind) {
            super(context, null, link, null);
            this.session = session; this.kind = kind;
        }

        @Override void start() throws IOException {
            Packets.Network target = Packets.Network.decode(session.bytes("request_path", new byte[0], kind));
            DatagramSocket value = new DatagramSocket(null);
            synchronized (this) {
                if (closed) { value.close(); throw new IOException("Closed"); }
                socket = value;
            }
            if (kind.equals(DIRECT)) {
                Direct p2p = new Direct(context);
                synchronized (this) {
                    if (closed) { p2p.close(); throw new IOException("Closed"); }
                    direct = p2p;
                }
                p2p.join(target.ssid, target.passphrase, false);
            } else join(target).bindSocket(value);
            value.connect(new InetSocketAddress(target.address, target.port));
            new Thread(() -> {
                try { Packets.datagrams(value, link, 0); }
                catch (IOException e) { if (!closed) fail(e.toString()); }
            }, "OpenProx Wi-Fi path").start();
            ready.complete(null);
        }

        private Network join(Packets.Network target) throws IOException {
            CompletableFuture<Network> joined = new CompletableFuture<>();
            NetworkRequest request = new NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .setNetworkSpecifier(new WifiNetworkSpecifier.Builder().setSsid(target.ssid)
                    .setWpa2Passphrase(target.passphrase).build()).build();
            synchronized (this) {
                if (closed) throw new IOException("Closed");
                networks = context.getSystemService(ConnectivityManager.class);
                callback = new ConnectivityManager.NetworkCallback() {
                    @Override public void onAvailable(Network network) { joined.complete(network); }
                    @Override public void onUnavailable() { joined.completeExceptionally(new IOException("Hotspot declined")); }
                    @Override public void onLost(Network network) { fail("Hotspot lost"); }
                };
                networks.requestNetwork(request, callback, 60000);
            }
            return await(joined, 65);
        }

        @Override void stop() {
            if (socket != null) socket.close();
            if (direct != null) direct.close();
            if (callback != null) networks.unregisterNetworkCallback(callback);
        }
    }

    /** Answers one session's path requests until it closes. */
    static void serve(Handle session, Handle service, Map<String, Host> networks, String ice) {
        while (true) {
            Handle offer;
            String[] kind = new String[1];
            try { offer = session.create("next_offer", value -> kind[0] = value); }
            catch (IOException closed) { return; }
            new Thread(() -> {
                try (offer) {
                    if (kind[0].equals("webrtc") && ice != null) service.bytes("webrtc", ice.getBytes(UTF_8), offer);
                    else if (networks.containsKey(kind[0])) offer.bytes("answer", networks.get(kind[0]).open());
                } catch (IOException declined) { /* closing the offer reports the refusal */ }
            }, "OpenProx path offer").start();
        }
    }
}
