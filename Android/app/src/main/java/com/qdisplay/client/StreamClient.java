package com.qdisplay.client;

import android.os.Build;
import android.os.SystemClock;
import android.util.Log;
import android.view.Surface;

import org.json.JSONObject;

import java.io.BufferedInputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.RejectedExecutionException;

/**
 * One TCP session with the QDisplay host. The same connection carries JSON
 * control messages, H.264 codec config and H.264 access units. Touch/mouse
 * input is written back over the same socket.
 */
final class StreamClient implements VideoDecoder.Listener {

    interface Listener {
        void onConnected(int width, int height, int fps, String display, String encoder);

        void onVideoSize(int width, int height);

        void onStats(double fps, double megabitsPerSecond, long latencyMs, long hostFrameMs);

        void onFrameDisplayed(long hostFrameMs);

        void onDisconnected(String reason, boolean wasStreaming);
    }

    private static final int TYPE_JSON = 1;
    private static final int TYPE_CONFIG = 2;
    private static final int TYPE_KEYFRAME = 3;
    private static final int TYPE_FRAME = 4;
    private static final int MAX_PACKET = 32 * 1024 * 1024;

    private final String host;
    private final int port;
    private final String pin;
    private final int screenWidth;
    private final int screenHeight;
    private final Surface surface;
    private final Listener listener;

    private final Object writeLock = new Object();
    private final ExecutorService inputExecutor = Executors.newSingleThreadExecutor();
    private volatile boolean running;
    private volatile Socket socket;
    private OutputStream output;
    private Socket controlSocket;
    private OutputStream controlOutput;
    private Thread thread;

    private VideoDecoder decoder;
    private int videoWidth;
    private int videoHeight;
    private int videoFps;
    private boolean sawWelcome;
    private boolean notified;
    private volatile String fatalReason;
    private long sessionStartMs;
    private long baseSkew;
    private boolean skewKnown;

    StreamClient(String host, int port, String pin, int screenWidth, int screenHeight,
                 Surface surface, Listener listener) {
        this.host = host;
        this.port = port;
        this.pin = pin;
        this.screenWidth = screenWidth;
        this.screenHeight = screenHeight;
        this.surface = surface;
        this.listener = listener;
    }

    void start() {
        if (thread != null) {
            return;
        }
        running = true;
        sessionStartMs = SystemClock.elapsedRealtime();
        thread = new Thread(this::run, "QDisplayStream");
        thread.start();
    }

    void stop() {
        running = false;
        closeSocket();
        Thread t = thread;
        if (t != null) {
            t.interrupt();
        }
    }

    boolean isRunning() {
        return running;
    }

    void sendInput(JSONObject message) {
        if (!running) {
            return;
        }
        try {
            inputExecutor.execute(() -> {
                OutputStream out = controlOutput != null ? controlOutput : output;
                if (out == null) {
                    return;
                }
                try {
                    sendJsonTo(out, message);
                } catch (IOException e) {
                    Log.w("QDisplayStream", "sendInput failed", e);
                }
            });
        } catch (RejectedExecutionException ignored) {
        }
    }

    private void run() {
        boolean wasStreaming = false;
        String reason = "Disconnected";

        try {
            Socket s = new Socket();
            socket = s;
            s.connect(new InetSocketAddress(host, port), 6000);
            s.setTcpNoDelay(true);
            s.setKeepAlive(true);
            s.setSoTimeout(15_000);
            output = s.getOutputStream();

            sendHello();

            InputStream raw = new BufferedInputStream(s.getInputStream(), 1 << 20);
            java.io.DataInputStream in = new java.io.DataInputStream(raw);

            while (running) {
                int totalLength;
                try {
                    totalLength = in.readInt();
                } catch (EOFException eof) {
                    throw new IOException("PC closed the connection");
                }
                if (totalLength < 1 || totalLength > MAX_PACKET) {
                    throw new IOException("Invalid packet length " + totalLength);
                }
                int type = in.readUnsignedByte();
                byte[] payload = new byte[totalLength - 1];
                in.readFully(payload);

                switch (type) {
                    case TYPE_JSON:
                        handleJson(new JSONObject(new String(payload, StandardCharsets.UTF_8)));
                        break;
                    case TYPE_CONFIG:
                        handleConfig(payload);
                        break;
                    case TYPE_KEYFRAME:
                    case TYPE_FRAME:
                        handleVideo(payload, type == TYPE_KEYFRAME);
                        wasStreaming = wasStreaming || decoder != null;
                        break;
                    default:
                        // Unknown extension packet: skip it.
                        break;
                }
            }
        } catch (SocketTimeoutException e) {
            reason = sawWelcome
                    ? "Timed out waiting for video from the PC"
                    : "Timed out connecting to the PC";
        } catch (IOException e) {
            String message = e.getMessage();
            if (message == null || message.isEmpty()) {
                message = e.getClass().getSimpleName();
            }
            if (isLoopback() && !sawWelcome) {
                reason = "USB link not ready (" + message
                        + "). Start the PC host with --usb and enable USB debugging.";
            } else {
                reason = message;
            }
        } catch (Exception e) {
            reason = String.valueOf(e.getMessage());
        } finally {
            running = false;
            closeSocket();
            inputExecutor.shutdownNow();
            if (decoder != null) {
                decoder.stop();
                decoder = null;
            }
            String fatal = fatalReason;
            if (fatal != null) {
                reason = fatal;
            }
            notifyDisconnected(reason, wasStreaming);
        }
    }

    private void handleJson(JSONObject json) throws Exception {
        String type = json.optString("type");
        if ("welcome".equals(type)) {
            sawWelcome = true;
            // The host only sends frames when the desktop changes (dup_frames=0),
            // so a static screen can legitimately stay quiet for minutes. Stop
            // applying the handshake timeout as soon as the session is accepted.
            Socket s = socket;
            if (s != null) {
                try {
                    s.setSoTimeout(0);
                } catch (IOException ignored) {
                }
            }
            videoWidth = json.optInt("width", 0);
            videoHeight = json.optInt("height", 0);
            videoFps = json.optInt("fps", 60);
            String display = json.optString("display", "display");
            String encoder = json.optString("encoder", "h264");
            int controlPort = json.optInt("controlPort", 0);
            if (controlPort > 0) {
                openControl(controlPort);
            }
            listener.onConnected(videoWidth, videoHeight, videoFps, display, encoder);
        } else if ("error".equals(type)) {
            throw new IOException(json.optString("message", "PC rejected the connection"));
        }
    }

    private void handleConfig(byte[] payload) throws Exception {
        if (videoWidth <= 0 || videoHeight <= 0) {
            return;
        }
        List<byte[]> nals = splitAnnexB(payload);
        byte[] sps = null;
        byte[] pps = null;
        for (byte[] nal : nals) {
            if (nal.length == 0) {
                continue;
            }
            int nalType = nal[0] & 0x1f;
            if (nalType == 7 && sps == null) {
                sps = nal;
            } else if (nalType == 8 && pps == null) {
                pps = nal;
            }
        }
        if (sps == null || pps == null) {
            return;
        }
        if (decoder == null) {
            if (surface == null || !surface.isValid()) {
                throw new IOException("Video surface is not ready");
            }
            decoder = new VideoDecoder(surface, videoWidth, videoHeight, videoFps, sps, pps, this);
            decoder.start();
            sendJson(new JSONObject().put("type", "request_idr"));
        }
    }

    private void handleVideo(byte[] payload, boolean keyframe) {
        if (payload.length <= 17 || decoder == null) {
            return;
        }
        // Render at arrival time instead of the encoder's nominal frame clock.
        // This avoids the decoder/compositor pacing a backlog of frames.
        long ptsUs = SystemClock.elapsedRealtimeNanos() / 1000L;
        boolean key = (payload[8] & 1) != 0 || keyframe;
        long hostMs = readLong(payload, 9);
        // Map the PC clock onto the tablet clock once, using the fastest frame
        // transfer seen. Everything above that is genuine latency.
        long skew = System.currentTimeMillis() - hostMs;
        if (!skewKnown || skew < baseSkew) {
            baseSkew = skew;
            skewKnown = true;
        }
        decoder.submit(payload, 17, payload.length - 17, ptsUs, key, hostMs, baseSkew);
    }

    private static long readLong(byte[] data, int offset) {
        return ((long) (data[offset] & 0xff) << 56)
                | ((long) (data[offset + 1] & 0xff) << 48)
                | ((long) (data[offset + 2] & 0xff) << 40)
                | ((long) (data[offset + 3] & 0xff) << 32)
                | ((long) (data[offset + 4] & 0xff) << 24)
                | ((long) (data[offset + 5] & 0xff) << 16)
                | ((long) (data[offset + 6] & 0xff) << 8)
                | (long) (data[offset + 7] & 0xff);
    }

    private void sendHello() throws IOException {
        JSONObject hello = new JSONObject();
        try {
            hello.put("type", "hello");
            hello.put("proto", 1);
            hello.put("name", Build.MANUFACTURER + " " + Build.MODEL);
            hello.put("pin", pin == null ? "" : pin);
            hello.put("screenWidth", screenWidth);
            hello.put("screenHeight", screenHeight);
            hello.put("orientation", screenWidth > screenHeight ? "landscape" : "portrait");
        } catch (org.json.JSONException e) {
            throw new IOException("Could not build hello packet", e);
        }
        sendJson(hello);
    }

    private void sendJson(JSONObject json) throws IOException {
        sendJsonTo(output, json);
    }

    private void sendJsonTo(OutputStream out, JSONObject json) throws IOException {
        if (out == null) {
            return;
        }
        byte[] payload = json.toString().getBytes(StandardCharsets.UTF_8);
        synchronized (writeLock) {
            out.write((payload.length + 1) >>> 24);
            out.write((payload.length + 1) >>> 16);
            out.write((payload.length + 1) >>> 8);
            out.write(payload.length + 1);
            out.write(TYPE_JSON);
            out.write(payload);
            out.flush();
        }
    }

    private void openControl(int port) {
        try {
            Socket s = new Socket();
            s.connect(new InetSocketAddress(host, port), 5000);
            s.setTcpNoDelay(true);
            s.setKeepAlive(true);
            controlSocket = s;
            controlOutput = s.getOutputStream();
            Log.i("QDisplayStream", "Control channel connected on port " + port);
        } catch (Exception e) {
            Log.w("QDisplayStream", "Could not connect the control channel", e);
            controlSocket = null;
            controlOutput = null;
        }
    }

    private void closeSocket() {
        Socket s = socket;
        socket = null;
        output = null;
        Socket control = controlSocket;
        controlSocket = null;
        controlOutput = null;
        if (s != null) {
            try {
                s.close();
            } catch (IOException ignored) {
            }
        }
        if (control != null) {
            try {
                control.close();
            } catch (IOException ignored) {
            }
        }
    }

    private boolean isLoopback() {
        return "127.0.0.1".equals(host) || "localhost".equalsIgnoreCase(host);
    }

    private void notifyDisconnected(String reason, boolean wasStreaming) {
        if (notified) {
            return;
        }
        notified = true;
        listener.onDisconnected(reason, wasStreaming);
    }

    static List<byte[]> splitAnnexB(byte[] data) {
        List<byte[]> result = new ArrayList<>();
        int start = -1;
        int i = 0;
        while (i + 2 < data.length) {
            if (data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1) {
                if (start >= 0) {
                    result.add(copyRange(data, start, i));
                }
                i += 3;
                start = i;
            } else if (i + 3 < data.length && data[i] == 0 && data[i + 1] == 0
                    && data[i + 2] == 0 && data[i + 3] == 1) {
                if (start >= 0) {
                    result.add(copyRange(data, start, i));
                }
                i += 4;
                start = i;
            } else {
                i++;
            }
        }
        if (start >= 0 && start < data.length) {
            int end = data.length;
            while (end > start && data[end - 1] == 0) {
                end--;
            }
            result.add(copyRange(data, start, end));
        }
        return result;
    }

    private static byte[] copyRange(byte[] source, int from, int to) {
        if (to <= from) {
            return new byte[0];
        }
        byte[] out = new byte[to - from];
        System.arraycopy(source, from, out, 0, out.length);
        return out;
    }

    // ---- VideoDecoder.Listener ----

    @Override
    public void onVideoSize(int width, int height) {
        listener.onVideoSize(width, height);
    }

    @Override
    public void onStats(double fps, double megabitsPerSecond, long latencyMs, long hostFrameMs) {
        listener.onStats(fps, megabitsPerSecond, latencyMs, hostFrameMs);
    }

    @Override
    public void onNeedsKeyframe() {
        try {
            sendJson(new JSONObject().put("type", "request_idr"));
        } catch (Exception ignored) {
        }
    }

    public void onFrameDisplayed(long hostFrameMs) {
        listener.onFrameDisplayed(hostFrameMs);
    }

    @Override
    public void onDecoderError(String message) {
        // Called on the stream thread. Closing the socket makes the read loop
        // unwind; the finally block reports fatalReason to the UI exactly once.
        fatalReason = message;
        running = false;
        closeSocket();
    }
}
