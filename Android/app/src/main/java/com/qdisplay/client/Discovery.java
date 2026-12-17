package com.qdisplay.client;

import android.util.Log;

import org.json.JSONObject;

import java.io.IOException;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.InterfaceAddress;
import java.net.NetworkInterface;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashSet;
import java.util.List;

/**
 * Finds the QDisplay host on the local Wi-Fi network using a UDP broadcast.
 * The PC answers on UDP 52382 with its name and stream port, so the user never
 * has to type an IP address.
 */
final class Discovery {
    static final int DISCOVERY_PORT = 52382;
    static final String REQUEST = "QDISPLAY_DISCOVER_V1";
    private static final String TAG = "QDisplayDiscovery";

    static final class Host {
        final String address;
        final int port;
        final String name;

        Host(String address, int port, String name) {
            this.address = address;
            this.port = port;
            this.name = name;
        }
    }

    private Discovery() {
    }

    /** Broadcast a discovery request and wait up to timeoutMs for a reply. */
    static Host discover(int timeoutMs) {
        try (DatagramSocket socket = new DatagramSocket()) {
            socket.setBroadcast(true);
            byte[] request = REQUEST.getBytes(StandardCharsets.UTF_8);
            List<InetAddress> targets = targets();
            Log.i(TAG, "Searching " + targets.size() + " broadcast target(s) on UDP " + DISCOVERY_PORT);

            long deadline = System.currentTimeMillis() + timeoutMs;
            long nextSend = 0;
            byte[] buffer = new byte[1024];
            while (System.currentTimeMillis() < deadline) {
                long now = System.currentTimeMillis();
                if (now >= nextSend) {
                    for (InetAddress target : targets) {
                        try {
                            socket.send(new DatagramPacket(request, request.length, target, DISCOVERY_PORT));
                        } catch (IOException ignored) {
                        }
                    }
                    nextSend = now + 700;
                }

                long remaining = deadline - System.currentTimeMillis();
                if (remaining <= 0) {
                    break;
                }
                socket.setSoTimeout((int) Math.min(remaining, 350));
                DatagramPacket packet = new DatagramPacket(buffer, buffer.length);
                try {
                    socket.receive(packet);
                } catch (SocketTimeoutException timeout) {
                    continue;
                }

                String text = new String(packet.getData(), packet.getOffset(), packet.getLength(),
                        StandardCharsets.UTF_8);
                try {
                    JSONObject json = new JSONObject(text);
                    if (!"qdisplay".equals(json.optString("type"))) {
                        continue;
                    }
                    int port = json.optInt("port", 52380);
                    if (port < 1 || port > 65535) {
                        continue;
                    }
                    String address = packet.getAddress().getHostAddress();
                    String name = json.optString("name", "QDisplay PC");
                    Log.i(TAG, "Found " + name + " at " + address + ":" + port);
                    return new Host(address, port, name);
                } catch (Exception ignored) {
                }
            }
        } catch (IOException e) {
            Log.w(TAG, "Discovery failed", e);
        }
        return null;
    }

    private static List<InetAddress> targets() {
        LinkedHashSet<InetAddress> unique = new LinkedHashSet<>();
        try {
            unique.add(InetAddress.getByName("255.255.255.255"));
        } catch (Exception ignored) {
        }
        try {
            for (NetworkInterface ni : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                if (!ni.isUp() || ni.isLoopback()) {
                    continue;
                }
                for (InterfaceAddress address : ni.getInterfaceAddresses()) {
                    InetAddress broadcast = address.getBroadcast();
                    if (broadcast != null) {
                        unique.add(broadcast);
                    }
                }
            }
        } catch (Exception ignored) {
        }
        return new ArrayList<>(unique);
    }
}
