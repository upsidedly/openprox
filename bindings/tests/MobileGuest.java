package org.openprox;

import java.io.*;
import java.util.Arrays;
import static java.nio.charset.StandardCharsets.UTF_8;

// The desktop JVM uses the same JNI and packet APIs as the Android adapter.
// stdin/stdout stand in for GATT values and a loopback TCP stream for L2CAP. No device is used.
public final class MobileGuest {
    private static void disconnect(OpenProx.Handle link) { link.close(); }

    private static void checkNetworkDetails() throws Exception {
        byte[] bytes = new Packets.Network("room", "password",
            (java.net.Inet4Address)java.net.InetAddress.getByName("192.168.49.1"), 258).encode();
        byte[] expected = "\4room\10password\300\250\61\1\1\2".getBytes(java.nio.charset.StandardCharsets.ISO_8859_1);
        if (!Arrays.equals(bytes, expected)) throw new AssertionError("network encoding");
        Packets.Network value = Packets.Network.decode(bytes);
        if (!value.ssid.equals("room") || value.port != 258) throw new AssertionError("network decoding");
        try {
            Packets.Network.decode(Arrays.copyOf(bytes, bytes.length + 1));
            throw new AssertionError("trailing data accepted");
        } catch (IOException ignored) { /* expected */ }
    }

    /** Real UDP sockets on loopback through the Wi-Fi packet loops. */
    private static void checkDatagrams(File directory) throws Exception {
        try (OpenProx a = new OpenProx(new File(directory, "a")); OpenProx b = new OpenProx(new File(directory, "b"));
             OpenProx.Handle service = a.device.create("advertise", "udp", "direct")) {
            String invitation = new String(service.bytes("invite"), UTF_8);
            java.net.InetAddress local = java.net.InetAddress.getByName("127.0.0.1");
            java.net.DatagramSocket host = new java.net.DatagramSocket(0, local), client = new java.net.DatagramSocket(0, local);
            client.connect(local, host.getLocalPort());
            OpenProx.Handle far = service.create("link", "wifi-direct", ""), near = b.device.create("link", "wifi-direct", "");
            Thread[] loops = {
                new Thread(() -> { try { Packets.datagrams(host, far, 5000); } catch (IOException ended) { /* closed */ } }),
                new Thread(() -> { try { Packets.datagrams(client, near, 0); } catch (IOException ended) { /* closed */ } })};
            for (Thread loop : loops) loop.start();
            try (OpenProx.Session guest = new OpenProx.Session(near.create("pair", invitation, ""), null);
                 OpenProx.Session peer = new OpenProx.Session(service.create("accept"), null)) {
                guest.send(new byte[300000]);
                if (peer.recv().length != 300000 || !peer.activePath().equals("wifi-direct")) throw new AssertionError("udp");
            }
            disconnect(near);
            disconnect(far);
            // Closing a link wakes its sender, which closes the socket and ends the loop.
            for (Thread loop : loops) { loop.join(5000); if (loop.isAlive()) throw new AssertionError("loop leaked"); }
        }
    }

    public static void main(String[] args) throws Exception {
        checkNetworkDetails();
        checkDatagrams(new File(args[0]));
        DataInputStream in = new DataInputStream(System.in);
        DataOutputStream out = new DataOutputStream(System.out);
        String invitation = in.readUTF();
        try (OpenProx device = new OpenProx(new File(args[0]));
             OpenProx.Handle link = device.device.create("link", args[1], "")) {
            out.write(device.device.bytes("hint", invitation.getBytes(UTF_8)));
            out.flush();
            java.net.ServerSocket server = new java.net.ServerSocket(0, 1, java.net.InetAddress.getByName("127.0.0.1"));
            if (args[1].equals("l2cap")) { out.writeShort(server.getLocalPort()); out.flush(); }
            Thread radio = new Thread(() -> {
                try {
                    if (args[1].equals("l2cap")) {
                        java.net.Socket socket = server.accept();
                        Packets.stream(socket.getInputStream(), socket.getOutputStream(), socket, link);
                        return;
                    }
                    while (true) {
                        byte[] frame = link.bytes("fragment", new byte[] {20});
                        out.writeByte(frame.length);
                        out.write(frame);
                        out.flush();
                        byte[] reply = new byte[in.readUnsignedByte()];
                        in.readFully(reply);
                        link.bytes("ingest", reply);
                        if (frame.length == 1 && reply.length == 1) Thread.sleep(2);
                    }
                } catch (Exception e) { disconnect(link); }
            });
            radio.setDaemon(true);
            radio.start();
            try (OpenProx.Session session = new OpenProx.Session(link.create("pair", invitation, ""), null)) {
                if (!session.activePath().equals(args[1])) throw new AssertionError("path");
                session.send(device.id());
                if (!Arrays.equals(session.peer(), session.recv())) throw new AssertionError("identity");
                session.sendDatagram(new byte[]{0, -1, 1});
                try (OpenProx.SendStream stream = session.openStream()) {
                    stream.write(new byte[8192]);
                    stream.finish();
                }
                File source = new File(args[0], "source");
                byte[] content = new byte[65537];
                Arrays.fill(content, (byte)219);
                try (FileOutputStream file = new FileOutputStream(source)) { file.write(content); }
                session.sendFile(source, n -> {});
                ByteArrayOutputStream reply = new ByteArrayOutputStream();
                if (session.receiveFile(reply, content.length, n -> {}) != content.length
                        || !Arrays.equals(reply.toByteArray(), content)) throw new AssertionError("file");
                ByteArrayOutputStream limited = new ByteArrayOutputStream();
                try {
                    session.receiveFile(limited, 512, n -> {});
                    throw new AssertionError("oversized file accepted");
                } catch (IOException e) {
                    if (!e.getMessage().contains("limit") || limited.size() != 0) throw e;
                }
                if (!Arrays.equals(session.recv(), "ok".getBytes(UTF_8))) throw new AssertionError("receipt");
            }
        }
    }
}
