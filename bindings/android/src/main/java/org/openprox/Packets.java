package org.openprox;

import java.io.*;
import java.net.*;
import java.util.Arrays;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.openprox.OpenProx.Handle;

/** Moves QUIC packets between a Rust link and a socket. No Android types, so the JVM tests run it. */
final class Packets {
    static final int MAX = 1200;
    // QUIC keepalives arrive every ten seconds on a healthy link.
    static final int IDLE_MS = 75000;
    private Packets() {}

    /** RFCOMM and L2CAP carry a byte stream. Each packet follows a two-byte big-endian length. */
    static void stream(InputStream input, OutputStream output, Closeable socket, Handle link) throws IOException {
        Thread sender = new Thread(() -> {
            try {
                while (true) {
                    byte[] packet = link.bytes("pull");
                    byte[] frame = new byte[packet.length + 2];
                    frame[0] = (byte)(packet.length >> 8);
                    frame[1] = (byte)packet.length;
                    System.arraycopy(packet, 0, frame, 2, packet.length);
                    output.write(frame);
                    output.flush();
                }
            } catch (IOException ended) { quietly(socket); }
        }, "OpenProx stream sender");
        sender.start();
        try {
            DataInputStream in = new DataInputStream(new BufferedInputStream(input, 4096));
            while (true) {
                int size = in.readUnsignedShort();
                if (size == 0 || size > MAX) throw new IOException("Invalid packet length");
                byte[] packet = new byte[size];
                in.readFully(packet);
                link.bytes("push", packet);
            }
        } finally {
            link.close();
            quietly(socket);
        }
    }

    /** One datagram carries one packet. An unconnected host socket adopts its first sender. */
    static void datagrams(DatagramSocket socket, Handle link, int firstPacketMs) throws IOException {
        byte[] data = new byte[MAX + 1];
        DatagramPacket packet = new DatagramPacket(data, data.length);
        try {
            if (!socket.isConnected()) {
                socket.setSoTimeout(firstPacketMs);
                socket.receive(packet);
                socket.connect(packet.getSocketAddress());
                deliver(packet, link);
            }
            socket.setSoTimeout(IDLE_MS);
            new Thread(() -> {
                try {
                    while (true) {
                        byte[] value = link.bytes("pull");
                        socket.send(new DatagramPacket(value, value.length));
                    }
                } catch (IOException ended) { socket.close(); }
            }, "OpenProx datagram sender").start();
            while (true) {
                packet.setLength(data.length);
                socket.receive(packet);
                deliver(packet, link);
            }
        } finally {
            link.close();
            socket.close();
        }
    }

    private static void deliver(DatagramPacket packet, Handle link) throws IOException {
        int size = packet.getLength();
        if (size > 0 && size <= MAX) link.bytes("push", Arrays.copyOf(packet.getData(), size));
    }

    static void quietly(Closeable value) {
        if (value != null) try { value.close(); } catch (IOException ignored) { /* already ended */ }
    }

    /** Wi-Fi credentials and endpoint, sent only inside an authenticated session. */
    static final class Network {
        final String ssid, passphrase;
        final Inet4Address address;
        final int port;
        Network(String ssid, String passphrase, Inet4Address address, int port) {
            this.ssid = ssid; this.passphrase = passphrase; this.address = address; this.port = port;
        }
        byte[] encode() throws IOException {
            ByteArrayOutputStream bytes = new ByteArrayOutputStream();
            DataOutputStream out = new DataOutputStream(bytes);
            for (String value : new String[] {ssid, passphrase}) {
                byte[] text = value.getBytes(UTF_8);
                if (text.length == 0 || text.length > 64) throw new IOException("Invalid network credential");
                out.writeByte(text.length);
                out.write(text);
            }
            out.write(address.getAddress());
            out.writeShort(port);
            return bytes.toByteArray();
        }
        static Network decode(byte[] value) throws IOException {
            DataInputStream in = new DataInputStream(new ByteArrayInputStream(value));
            String[] text = new String[2];
            for (int i = 0; i < 2; i++) {
                int size = in.readUnsignedByte();
                if (size == 0 || size > 64) throw new IOException("Invalid network credential");
                byte[] bytes = new byte[size];
                in.readFully(bytes);
                text[i] = new String(bytes, UTF_8);
            }
            byte[] ip = new byte[4];
            in.readFully(ip);
            int port = in.readUnsignedShort();
            InetAddress address = InetAddress.getByAddress(ip);
            if (in.read() != -1 || port == 0 || !address.isSiteLocalAddress()) throw new IOException("Invalid endpoint");
            return new Network(text[0], text[1], (Inet4Address)address, port);
        }
    }
}
