package com.qdisplay.client;

import android.media.MediaCodec;
import android.media.MediaFormat;
import android.os.Build;
import android.os.SystemClock;
import android.util.Log;
import android.view.Surface;

import java.nio.ByteBuffer;
import java.util.ArrayDeque;

/**
 * Hardware H.264 decoder.
 *
 * The normal path is asynchronous MediaCodec: frames are submitted by the
 * network thread as soon as they arrive, and decoded buffers are released to
 * the Surface directly from the codec callback. Only two or three frames are
 * allowed to queue. If async mode is unavailable the old synchronous path is
 * used as a fallback.
 */
final class VideoDecoder {

    interface Listener {
        void onVideoSize(int width, int height);

        void onStats(double fps, double megabitsPerSecond, long latencyMs, long hostFrameMs);

        void onNeedsKeyframe();

        void onFrameDisplayed(long hostFrameMs);

        void onDecoderError(String message);
    }

    private static final String TAG = "QDisplayDecoder";
    private static final boolean DEBUG_STATS = true;
    private static final int MAX_QUEUED_FRAMES = 3;

    private final Surface surface;
    private final int width;
    private final int height;
    private final int fps;
    private final Listener listener;
    private final byte[] sps;
    private final byte[] pps;
    private final MediaCodec.BufferInfo bufferInfo = new MediaCodec.BufferInfo();

    private final Object lock = new Object();
    private final ArrayDeque<Integer> inputBuffers = new ArrayDeque<>();
    private final ArrayDeque<InputFrame> frameQueue = new ArrayDeque<>();
    // Maps a queued presentation time to the host wall-clock time of that
    // frame, so the output callback can report the true displayed latency.
    private final java.util.HashMap<Long, Long> hostClockByPts = new java.util.HashMap<>();

    private MediaCodec codec;
    private boolean started;
    private boolean asyncMode;
    private boolean awaitKeyframe;
    private long lastKeyframeRequestMs;
    private long renderedFrames;
    private long bytesSinceStats;
    private long framesSinceStats;
    private long statsStartMs;
    private volatile long lastLatencyMs = -1;
    private volatile long lastHostFrameMs = -1;
    private volatile long clockSkew;
    private int reportedWidth;
    private int reportedHeight;

    private static final class InputFrame {
        final byte[] data;
        final int offset;
        final int length;
        final long ptsUs;
        final long hostMs;

        InputFrame(byte[] data, int offset, int length, long ptsUs, long hostMs) {
            this.data = data;
            this.offset = offset;
            this.length = length;
            this.ptsUs = ptsUs;
            this.hostMs = hostMs;
        }
    }

    private final MediaCodec.Callback callback = new MediaCodec.Callback() {
        @Override
        public void onInputBufferAvailable(MediaCodec mc, int index) {
            synchronized (lock) {
                inputBuffers.add(index);
            }
            pump();
        }

        @Override
        public void onOutputBufferAvailable(MediaCodec mc, int index,
                                            MediaCodec.BufferInfo info) {
            try {
                Long hostMs;
                synchronized (lock) {
                    hostMs = hostClockByPts.remove(info.presentationTimeUs);
                }
                if (hostMs != null) {
                    lastLatencyMs = System.currentTimeMillis() - hostMs - clockSkew;
                    lastHostFrameMs = hostMs;
                    listener.onFrameDisplayed(hostMs);
                }
                mc.releaseOutputBuffer(index, true);
                renderedFrames++;
                reportStatsIfDue();
            } catch (Exception e) {
                listener.onDecoderError("Decoder output error: " + e.getMessage());
            }
        }

        @Override
        public void onOutputFormatChanged(MediaCodec mc, MediaFormat format) {
            int w = format.getInteger(MediaFormat.KEY_WIDTH);
            int h = format.getInteger(MediaFormat.KEY_HEIGHT);
            if (w > 0 && h > 0 && (w != reportedWidth || h != reportedHeight)) {
                reportedWidth = w;
                reportedHeight = h;
                listener.onVideoSize(w, h);
            }
        }

        @Override
        public void onError(MediaCodec mc, MediaCodec.CodecException e) {
            listener.onDecoderError("Decoder error: " + e.getMessage());
        }
    };

    VideoDecoder(Surface surface, int width, int height, int fps, byte[] sps, byte[] pps,
                 Listener listener) {
        this.surface = surface;
        this.width = width;
        this.height = height;
        this.fps = fps > 0 ? fps : 60;
        this.sps = sps;
        this.pps = pps;
        this.listener = listener;
        this.reportedWidth = width;
        this.reportedHeight = height;
    }

    void start() throws Exception {
        if (started) {
            return;
        }

        // Try the low-latency configurations first, then the plain layouts.
        Exception last = null;
        int[] variants = {4, 5, 0, 1, 2, 3, 6};

        // Asynchronous mode is preferred: it removes the polling delay.
        for (int variant : variants) {
            try {
                startVariant(variant, true);
                Log.i(TAG, "Decoder started async, config variant " + variant);
                return;
            } catch (Exception e) {
                last = e;
                Log.w(TAG, "Async config variant " + variant + " failed: " + e);
            }
        }

        // Some vendor codecs only accept the synchronous API.
        for (int variant : variants) {
            try {
                startVariant(variant, false);
                Log.i(TAG, "Decoder started sync, config variant " + variant);
                return;
            } catch (Exception e) {
                last = e;
                Log.w(TAG, "Sync config variant " + variant + " failed: " + e);
            }
        }

        String detail = last != null && last.getMessage() != null
                ? last.getMessage() : "unknown codec error";
        throw new Exception("No supported H.264 decoder configuration: " + detail, last);
    }

    private void startVariant(int variant, boolean async) throws Exception {
        MediaFormat format = buildFormat(variant);
        MediaCodec candidate = MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC);
        try {
            if (async) {
                codec = candidate;
                asyncMode = true;
                candidate.setCallback(callback);
                candidate.configure(format, surface, null, 0);
                candidate.start();
            } else {
                candidate.configure(format, surface, null, 0);
                candidate.start();
                codec = candidate;
                asyncMode = false;
            }

            started = true;
            awaitKeyframe = false;
            renderedFrames = 0;
            bytesSinceStats = 0;
            framesSinceStats = 0;
            statsStartMs = SystemClock.elapsedRealtime();
            synchronized (lock) {
                inputBuffers.clear();
                frameQueue.clear();
            }
        } catch (Exception e) {
            started = false;
            asyncMode = false;
            codec = null;
            synchronized (lock) {
                inputBuffers.clear();
                frameQueue.clear();
            }
            try {
                candidate.release();
            } catch (Exception ignored) {
            }
            throw e;
        }
    }

    private MediaFormat buildFormat(int variant) {
        MediaFormat format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC,
                width, height);
        format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 8 * 1024 * 1024);
        try {
            format.setInteger(MediaFormat.KEY_PRIORITY, 0); // realtime
        } catch (Exception ignored) {
        }
        try {
            format.setInteger(MediaFormat.KEY_OPERATING_RATE, fps);
        } catch (Exception ignored) {
        }

        boolean lowLatency = variant == 4 || variant == 5 || variant == 6;
        if (lowLatency && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try {
                format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1);
            } catch (Exception ignored) {
            }
            try {
                // Ask the codec not to hold decoded frames back for reordering.
                format.setInteger(MediaFormat.KEY_LATENCY, 0);
            } catch (Exception ignored) {
            }
        }

        switch (variant) {
            case 0:
                format.setByteBuffer("csd-0", combinedCsd(true));
                break;
            case 1:
                format.setByteBuffer("csd-0", nalCsd(sps, true));
                format.setByteBuffer("csd-1", nalCsd(pps, true));
                break;
            case 2:
                format.setByteBuffer("csd-0", combinedCsd(false));
                break;
            case 3:
                format.setByteBuffer("csd-0", nalCsd(sps, false));
                format.setByteBuffer("csd-1", nalCsd(pps, false));
                break;
            case 4:
                format.setByteBuffer("csd-0", combinedCsd(true));
                break;
            case 5:
                format.setByteBuffer("csd-0", nalCsd(sps, true));
                format.setByteBuffer("csd-1", nalCsd(pps, true));
                break;
            case 6:
            default:
                // No CSD: rely on the SPS/PPS that the host prepends to IDR
                // access units.
                break;
        }
        return format;
    }

    private ByteBuffer nalCsd(byte[] nal, boolean annexB) {
        int prefix = annexB ? 4 : 0;
        ByteBuffer buffer = ByteBuffer.allocateDirect(prefix + nal.length);
        if (annexB) {
            buffer.put((byte) 0);
            buffer.put((byte) 0);
            buffer.put((byte) 0);
            buffer.put((byte) 1);
        }
        buffer.put(nal);
        buffer.flip();
        return buffer;
    }

    private ByteBuffer combinedCsd(boolean annexB) {
        int prefix = annexB ? 8 : 0;
        ByteBuffer buffer = ByteBuffer.allocateDirect(prefix + sps.length + pps.length);
        if (annexB) {
            buffer.put((byte) 0);
            buffer.put((byte) 0);
            buffer.put((byte) 0);
            buffer.put((byte) 1);
        }
        buffer.put(sps);
        if (annexB) {
            buffer.put((byte) 0);
            buffer.put((byte) 0);
            buffer.put((byte) 0);
            buffer.put((byte) 1);
        }
        buffer.put(pps);
        buffer.flip();
        return buffer;
    }

    void submit(byte[] data, int offset, int length, long presentationTimeUs,
                boolean keyframe, long hostMs, long skew) {
        if (!started || codec == null) {
            return;
        }
        clockSkew = skew;
        if (asyncMode) {
            submitAsync(data, offset, length, presentationTimeUs, keyframe, hostMs);
        } else {
            submitSync(data, offset, length, presentationTimeUs, keyframe, hostMs);
        }
    }

    private void submitAsync(byte[] data, int offset, int length, long ptsUs,
                             boolean keyframe, long hostMs) {
        boolean requestKeyframe = false;
        synchronized (lock) {
            if (awaitKeyframe && !keyframe) {
                return;
            }
            if (keyframe) {
                awaitKeyframe = false;
                frameQueue.clear();
            }
            frameQueue.add(new InputFrame(data, offset, length, ptsUs, hostMs));
            if (frameQueue.size() > MAX_QUEUED_FRAMES) {
                // The decoder fell behind. Drop the stale queue and wait for a
                // fresh IDR so latency snaps back instead of growing forever.
                // Rate-limit the request: asking on every frame turns a busy
                // moment into a storm of large keyframes and makes lag worse.
                frameQueue.clear();
                if (!awaitKeyframe) {
                    long now = SystemClock.elapsedRealtime();
                    if (now - lastKeyframeRequestMs >= 400) {
                        awaitKeyframe = true;
                        lastKeyframeRequestMs = now;
                        requestKeyframe = true;
                    }
                }
            }
        }
        if (requestKeyframe) {
            listener.onNeedsKeyframe();
        }
        pump();
    }

    private void pump() {
        synchronized (lock) {
            if (!asyncMode || codec == null || !started) {
                return;
            }
            while (!inputBuffers.isEmpty() && !frameQueue.isEmpty()) {
                int index = inputBuffers.poll();
                InputFrame frame = frameQueue.poll();
                try {
                    ByteBuffer input = codec.getInputBuffer(index);
                    if (input == null || frame.length > input.capacity()) {
                        codec.queueInputBuffer(index, 0, 0, frame.ptsUs, 0);
                        continue;
                    }
                    input.clear();
                    input.put(frame.data, frame.offset, frame.length);
                    codec.queueInputBuffer(index, 0, frame.length, frame.ptsUs, 0);
                    hostClockByPts.put(frame.ptsUs, frame.hostMs);
                    bytesSinceStats += frame.length;
                    framesSinceStats++;
                } catch (Exception e) {
                    listener.onDecoderError("Decoder input error: " + e.getMessage());
                    return;
                }
            }
        }
    }

    private void submitSync(byte[] data, int offset, int length, long presentationTimeUs,
                            boolean keyframe, long hostMs) {
        if (awaitKeyframe && !keyframe) {
            return;
        }

        try {
            int inputIndex = codec.dequeueInputBuffer(10_000);
            if (inputIndex < 0) {
                if (!awaitKeyframe) {
                    awaitKeyframe = true;
                    listener.onNeedsKeyframe();
                }
                drainOutput();
                return;
            }

            ByteBuffer input = codec.getInputBuffer(inputIndex);
            if (input == null || length > input.capacity()) {
                codec.queueInputBuffer(inputIndex, 0, 0, presentationTimeUs, 0);
                return;
            }
            input.clear();
            input.put(data, offset, length);
            codec.queueInputBuffer(inputIndex, 0, length, presentationTimeUs, 0);
            synchronized (lock) {
                hostClockByPts.put(presentationTimeUs, hostMs);
            }
            awaitKeyframe = false;
            bytesSinceStats += length;
            framesSinceStats++;

            drainOutput();
            reportStatsIfDue();
        } catch (Exception e) {
            listener.onDecoderError("Decoder error: " + e.getMessage());
        }
    }

    private void drainOutput() {
        while (true) {
            int outputIndex;
            try {
                outputIndex = codec.dequeueOutputBuffer(bufferInfo, 0);
            } catch (Exception e) {
                listener.onDecoderError("Decoder error: " + e.getMessage());
                return;
            }

            if (outputIndex >= 0) {
                Long hostMs;
                synchronized (lock) {
                    hostMs = hostClockByPts.remove(bufferInfo.presentationTimeUs);
                }
                if (hostMs != null) {
                    lastLatencyMs = System.currentTimeMillis() - hostMs - clockSkew;
                    lastHostFrameMs = hostMs;
                }
                codec.releaseOutputBuffer(outputIndex, true);
                renderedFrames++;
            } else if (outputIndex == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                MediaFormat format = codec.getOutputFormat();
                int w = format.getInteger(MediaFormat.KEY_WIDTH);
                int h = format.getInteger(MediaFormat.KEY_HEIGHT);
                if (w > 0 && h > 0 && (w != reportedWidth || h != reportedHeight)) {
                    reportedWidth = w;
                    reportedHeight = h;
                    listener.onVideoSize(w, h);
                }
            } else {
                break;
            }
        }
    }

    private void reportStatsIfDue() {
        long now = SystemClock.elapsedRealtime();
        long elapsed = now - statsStartMs;
        if (elapsed < 1000) {
            return;
        }
        double fps = framesSinceStats * 1000.0 / elapsed;
        double mbps = bytesSinceStats * 8.0 / 1_000_000.0 * 1000.0 / elapsed;
        if (DEBUG_STATS) {
            Log.i(TAG, String.format(java.util.Locale.US,
                    "stats %.1f fps %.1f Mb/s latency %d ms", fps, mbps, lastLatencyMs));
        }
        listener.onStats(fps, mbps, lastLatencyMs, lastHostFrameMs);
        statsStartMs = now;
        framesSinceStats = 0;
        bytesSinceStats = 0;
    }

    void stop() {
        started = false;
        asyncMode = false;
        synchronized (lock) {
            inputBuffers.clear();
            frameQueue.clear();
            hostClockByPts.clear();
        }
        if (codec != null) {
            try {
                codec.stop();
            } catch (Exception ignored) {
            }
            try {
                codec.release();
            } catch (Exception ignored) {
            }
            codec = null;
        }
    }

    long renderedFrames() {
        return renderedFrames;
    }
}
