package org.openprox;

import android.content.Context;
import android.net.*;
import android.net.wifi.aware.*;
import java.io.IOException;
import java.net.*;
import java.util.*;
import java.util.concurrent.*;
import static org.openprox.OpenProx.Handle;

/** One active NAN data path per publisher. UDP sockets are scoped to that network. */
final class Aware extends Nearby.Radio {
    private static final int PORT = 49872;
    private static final byte[] HELLO = {1};
    private final ExecutorService io = Executors.newFixedThreadPool(2);
    private WifiAwareSession aware;
    private DiscoverySession discovery;
    private ConnectivityManager networks;
    private Route route;

    Aware(Context context, Handle host, Handle link, byte[] hint) { super(context, host, link, hint); }

    @Override synchronized void start() throws IOException {
        WifiAwareManager manager = context.getSystemService(WifiAwareManager.class);
        if (manager == null || !manager.isAvailable()) throw new IOException("Wi-Fi Aware unavailable");
        networks = context.getSystemService(ConnectivityManager.class);
        StringBuilder label = new StringBuilder("opx-");
        for (byte b : hint) label.append(String.format(Locale.ROOT, "%02x", b));
        String name = label.toString();
        manager.attach(new AttachCallback() {
            @Override public void onAttachFailed() { fail("Wi-Fi Aware attach failed"); }
            @Override public void onAttached(WifiAwareSession session) {
                synchronized (Aware.this) {
                    if (closed) { session.close(); return; }
                    aware = session;
                    try {
                        if (host != null) session.publish(new PublishConfig.Builder().setServiceName(name).build(), callbacks, null);
                        else session.subscribe(new SubscribeConfig.Builder().setServiceName(name).build(), callbacks, null);
                    } catch (RuntimeException e) { fail(e.toString()); }
                }
            }
        }, null);
    }

    private final DiscoverySessionCallback callbacks = new DiscoverySessionCallback() {
        @Override public void onSessionConfigFailed() { fail("Wi-Fi Aware discovery failed"); }
        @Override public void onSessionTerminated() { if (!closed) fail("Wi-Fi Aware session ended"); }
        @Override public void onPublishStarted(PublishDiscoverySession session) { started(session); }
        @Override public void onSubscribeStarted(SubscribeDiscoverySession session) { started(session); }
        @Override public void onServiceDiscovered(PeerHandle peer, byte[] info, List<byte[]> filter) {
            synchronized (Aware.this) {
                if (closed || route != null) return;
                try { discovery.sendMessage(peer, 1, HELLO); }
                catch (RuntimeException e) { fail(e.toString()); }
            }
        }
        @Override public void onMessageReceived(PeerHandle peer, byte[] message) {
            if (!Arrays.equals(message, HELLO)) return;
            synchronized (Aware.this) {
                if (closed || route != null) return;
                try {
                    // Publisher requests the responder role before acknowledging the subscriber.
                    route = new Route(peer);
                    networks.requestNetwork(route.request, route, 15000);
                    if (host != null) discovery.sendMessage(peer, 2, HELLO);
                } catch (RuntimeException e) { fail(e.toString()); }
            }
        }
    };

    private synchronized void started(DiscoverySession session) {
        if (closed) { session.close(); return; }
        discovery = session;
        if (host != null) ready.complete(null);
    }

    private final class Route extends ConnectivityManager.NetworkCallback {
        final NetworkRequest request;
        DatagramSocket socket;
        Handle packets;

        Route(PeerHandle peer) {
            request = new NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI_AWARE)
                .setNetworkSpecifier(new WifiAwareNetworkSpecifier.Builder(discovery, peer).build()).build();
        }

        @Override public void onCapabilitiesChanged(Network network, NetworkCapabilities caps) {
            synchronized (Aware.this) {
                if (closed || route != this || socket != null) return;
                if (!(caps.getTransportInfo() instanceof WifiAwareNetworkInfo)) return;
                Inet6Address address = ((WifiAwareNetworkInfo)caps.getTransportInfo()).getPeerIpv6Addr();
                if (address == null) return;
                try {
                    socket = new DatagramSocket(null);
                    socket.bind(new InetSocketAddress(InetAddress.getByName("::"), PORT));
                    network.bindSocket(socket);
                    socket.connect(new InetSocketAddress(address, PORT));
                    socket.setSoTimeout(75000);
                    packets = host == null ? link : host.create("link");
                    io.execute(this::send);
                    io.execute(this::receive);
                    ready.complete(null);
                } catch (IOException | RuntimeException e) { end(); }
            }
        }
        void send() {
            try {
                while (!socket.isClosed()) {
                    byte[] value = packets.bytes("pull");
                    socket.send(new DatagramPacket(value, value.length));
                }
            } catch (IOException e) { end(); }
        }
        void receive() {
            byte[] data = new byte[1201];
            try {
                while (!socket.isClosed()) {
                    DatagramPacket packet = new DatagramPacket(data, data.length);
                    socket.receive(packet);
                    int length = packet.getLength();
                    if (length > 0 && length <= 1200) packets.bytes("push", Arrays.copyOf(data, length));
                }
            } catch (IOException e) { end(); }
        }
        @Override public void onLost(Network network) { end(); }
        @Override public void onUnavailable() { end(); }
        void end() {
            synchronized (Aware.this) {
                if (route != this) return;
                route = null;
                if (socket != null) socket.close();
                if (packets != null) packets.close();
                try { networks.unregisterNetworkCallback(this); }
                catch (IllegalArgumentException ignored) { /* callback already released */ }
                if (host == null && !closed) fail("Wi-Fi Aware path ended");
            }
        }
    }
    @Override void stop() {
        if (route != null) route.end();
        if (discovery != null) discovery.close();
        if (aware != null) aware.close();
        io.shutdownNow();
    }
}
