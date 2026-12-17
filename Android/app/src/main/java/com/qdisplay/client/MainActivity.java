package com.qdisplay.client;

import android.app.Activity;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.content.res.Configuration;
import android.graphics.Rect;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.InputType;
import android.util.DisplayMetrics;
import android.util.Log;
import android.view.MotionEvent;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.inputmethod.InputMethodManager;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import org.json.JSONObject;

import java.util.Locale;

public class MainActivity extends Activity implements StreamClient.Listener {

    private static final String PREFS = "qdisplay";
    private static final int DEFAULT_PORT = 52380;
    private static final String TAG = "QDisplayTouch";
    private static final boolean DEBUG_TOUCH = false;
    private static final int MAX_RECONNECT_ATTEMPTS = 20;
    private static final long[] RECONNECT_DELAYS_MS = {400, 800, 1500, 2500, 4000, 5000};
    private static final int ORIENT_AUTO = 0;
    private static final int ORIENT_LANDSCAPE = 1;
    private static final int ORIENT_PORTRAIT = 2;

    private AspectSurfaceView surfaceView;
    private View videoRoot;
    private View videoTouch;
    private ScrollView panelScroll;
    private LinearLayout panelCard;
    private EditText inputHost;
    private EditText inputPort;
    private EditText inputPin;
    private Button btnWifi;
    private Button btnUsb;
    private Button btnDisconnect;
    private Button btnInputMode;
    private Button btnOrientation;
    private Button btnResume;
    private Button btnStats;
    private TextView btnClose;
    private TextView statusText;
    private TextView statsText;
    private TextView btnPanel;
    private ProgressBar progress;

    private final Handler ui = new Handler(Looper.getMainLooper());
    private static final long PANEL_BUTTON_IDLE_MS = 3000;
    private final Runnable hidePanelButton = new Runnable() {
        @Override
        public void run() {
            if (!panelVisible && isBusy()) {
                btnPanel.setVisibility(View.GONE);
            }
        }
    };
    /** True while connected, connecting, reconnecting or searching for the PC. */
    private boolean isBusy() {
        return client != null || connecting || reconnecting || discovering;
    }
    private boolean debugClock;
    private boolean showStats = true;
    private volatile long lastFrameHostMs;
    private StreamClient client;
    private boolean mouseMode;
    private boolean connecting;
    private boolean panelVisible = true;
    private int orientationMode;
    private int videoWidth;
    private int videoHeight;
    private int videoFps;
    private int lastOrientation;
    private String lastHost;
    private int lastPort = DEFAULT_PORT;
    private String lastPin = "";
    private boolean lastUsb;
    private boolean autoReconnect = true;
    private boolean userDisconnected;
    private boolean hasConnectedOnce;
    private boolean reconnecting;
    private boolean reconnectingInBackground;
    private boolean nextConnectIsBackground;
    private boolean backgroundReconnectAttempt;
    private boolean activityResumed;
    private boolean activityWasStopped;
    private boolean discovering;
    private boolean autoDiscoveryTried;
    private int discoveryToken;
    private int reconnectAttempt;

    private final Runnable reconnectRunnable = new Runnable() {
        @Override
        public void run() {
            reconnecting = false;
            if (client != null || connecting || !autoReconnect || userDisconnected) {
                return;
            }
            // If the user opened the settings panel during the reconnect wait,
            // keep it open while this attempt runs in the background.
            reconnectingInBackground = panelVisible;
            nextConnectIsBackground = true;
            reconnectLast();
            if (!connecting) {
                nextConnectIsBackground = false;
                reconnectingInBackground = false;
            }
        }
    };

    /** Abort an in-flight background reconnect so the user can connect manually. */
    private void cancelBackgroundAttempt() {
        if (!(connecting && backgroundReconnectAttempt)) {
            return;
        }
        StreamClient old = client;
        client = null;
        connecting = false;
        backgroundReconnectAttempt = false;
        nextConnectIsBackground = false;
        reconnecting = false;
        reconnectingInBackground = false;
        reconnectAttempt = 0;
        ui.removeCallbacks(reconnectRunnable);
        if (old != null) {
            old.stop();
        }
    }

    private boolean mouseDown;
    private boolean twoFinger;
    private boolean twoFingerMoved;
    private float twoFingerStartX;
    private float twoFingerStartY;
    private float twoFingerLastY;
    private long twoFingerStartMs;
    private float scrollAccum;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.activity_main);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);

        surfaceView = findViewById(R.id.video_surface);
        videoRoot = findViewById(R.id.root);
        videoTouch = findViewById(R.id.video_touch);
        panelScroll = findViewById(R.id.panel_scroll);
        panelCard = findViewById(R.id.panel_card);
        inputHost = findViewById(R.id.input_host);
        inputPort = findViewById(R.id.input_port);
        inputPin = findViewById(R.id.input_pin);
        btnWifi = findViewById(R.id.btn_wifi);
        btnUsb = findViewById(R.id.btn_usb);
        btnDisconnect = findViewById(R.id.btn_disconnect);
        btnInputMode = findViewById(R.id.btn_input_mode);
        btnOrientation = findViewById(R.id.btn_orientation);
        btnResume = findViewById(R.id.btn_resume);
        btnStats = findViewById(R.id.btn_stats);
        btnClose = findViewById(R.id.btn_close);
        statusText = findViewById(R.id.status_text);
        statsText = findViewById(R.id.stats_text);
        btnPanel = findViewById(R.id.btn_panel);
        progress = findViewById(R.id.progress);

        SharedPreferences prefs = getSharedPreferences(PREFS, MODE_PRIVATE);
        String savedHost = prefs.getString("lastHost", null);
        int savedPort = prefs.getInt("lastPort", prefs.getInt("port", DEFAULT_PORT));
        String savedPin = prefs.getString("lastPin", prefs.getString("pin", ""));
        boolean savedUsb = prefs.getBoolean("lastUsb", false);
        hasConnectedOnce = prefs.getBoolean("hasConnected", false);
        autoReconnect = prefs.getBoolean("autoReconnect", true);
        if (savedHost != null) {
            lastHost = savedHost;
            lastPort = savedPort;
            lastPin = savedPin;
            lastUsb = savedUsb;
            inputHost.setText(savedHost);
            inputPort.setText(String.valueOf(savedPort));
            inputPin.setText(savedPin);
        } else {
            inputHost.setText(prefs.getString("host", "192.168.1.100"));
            inputPort.setText(String.valueOf(prefs.getInt("port", DEFAULT_PORT)));
            inputPin.setText(prefs.getString("pin", ""));
        }
        mouseMode = prefs.getBoolean("mouseMode", false);
        showStats = prefs.getBoolean("showStats", true);
        if (prefs.getInt("uiVersion", 0) < 1) {
            // Auto orientation is the default now. Older builds stored a forced
            // mode, so reset it once for existing installs.
            prefs.edit()
                    .putInt("orientationMode", ORIENT_AUTO)
                    .putInt("uiVersion", 1)
                    .apply();
        }
        orientationMode = prefs.getInt("orientationMode", defaultOrientationMode());
        lastOrientation = getResources().getConfiguration().orientation;
        updateInputModeLabel();
        updateStatsLabel();
        applyOrientation();

        btnWifi.setOnClickListener(v -> discoverAndConnect());
        btnUsb.setOnClickListener(v -> {
            cancelBackgroundAttempt();
            connect(true);
        });
        btnDisconnect.setOnClickListener(v -> stopClient(true));
        btnInputMode.setOnClickListener(v -> toggleInputMode());
        btnOrientation.setOnClickListener(v -> cycleOrientation());
        btnPanel.setOnClickListener(v -> showPanel(true));
        btnClose.setOnClickListener(v -> showPanel(false));
        btnResume.setOnClickListener(v -> showPanel(false));
        btnStats.setOnClickListener(v -> toggleStats());

        panelScroll.setClickable(true);
        panelScroll.setOnClickListener(v -> {
            if (isBusy()) {
                showPanel(false);
            }
        });
        panelCard.setClickable(true);

        videoTouch.setOnTouchListener(this::onVideoTouch);

        updatePanelForConnection();
        hideSystemUi();
        final Intent launchIntent = getIntent();
        final boolean hasLaunchTarget = launchIntent != null
                && (launchIntent.getBooleanExtra("qdisplay.usb", false)
                || launchIntent.getStringExtra("qdisplay.host") != null);
        maybeAutoConnect(launchIntent);
        if (!hasLaunchTarget && autoReconnect) {
            if (hasConnectedOnce && lastHost != null) {
                // SuperDisplay-style behaviour: reopening the app resumes the last
                // session without waiting for a tap.
                surfaceView.postDelayed(() -> connectWhenSurfaceReady(lastUsb, 0), 250);
            } else if (lastHost == null) {
                // First launch: look for a QDisplay PC on the same Wi-Fi network.
                surfaceView.postDelayed(this::discoverAndConnect, 400);
            }
        }
    }

    /**
     * Find the PC on the local Wi-Fi network and connect automatically.
     * Falls back to a manually typed address only when discovery finds nothing
     * and the user changed the host field by hand.
     */
    private void discoverAndConnect() {
        if (discovering) {
            return;
        }
        // Let the Wi-Fi button override an in-flight background reconnect.
        cancelBackgroundAttempt();
        if (connecting || client != null) {
            return;
        }
        String typedHost = inputHost.getText().toString().trim();
        String typedPort = inputPort.getText().toString().trim();
        boolean manualHost = !typedHost.isEmpty()
                && !"127.0.0.1".equals(typedHost)
                && !"192.168.1.100".equals(typedHost)
                && !typedHost.equals(lastHost);
        final String fallbackHost = typedHost;
        final String fallbackPort = typedPort;

        final int token = ++discoveryToken;
        ui.removeCallbacks(reconnectRunnable);
        reconnecting = false;
        discovering = true;
        hideKeyboard();
        setStatus("Searching for QDisplay on your Wi-Fi network…", false);
        statsText.setText("Searching Wi-Fi…");
        statsText.setVisibility(View.VISIBLE);
        updatePanelForConnection();

        new Thread(() -> {
            final Discovery.Host found = Discovery.discover(3500);
            runOnUiThread(() -> {
                if (token != discoveryToken) {
                    return; // cancelled or superseded
                }
                discovering = false;
                if (isFinishing() || isDestroyed() || !activityResumed) {
                    updatePanelForConnection();
                    return;
                }
                if (client != null || connecting) {
                    return;
                }
                if (found != null) {
                    inputHost.setText(found.address);
                    inputPort.setText(String.valueOf(found.port));
                    connect(false);
                } else if (manualHost) {
                    inputHost.setText(fallbackHost);
                    inputPort.setText(fallbackPort);
                    connect(false);
                } else {
                    if (client == null) {
                        statsText.setVisibility(View.GONE);
                    }
                    setStatus("No QDisplay PC found on this Wi-Fi. Make sure the PC server is running and both devices are on the same network (and Windows Firewall allows QDisplay). You can also use USB.", true);
                    showPanel(true);
                    updatePanelForConnection();
                }
            });
        }, "QDisplayDiscovery").start();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        maybeAutoConnect(intent);
    }

    private void maybeAutoConnect(Intent intent) {
        if (intent == null) {
            return;
        }
        applyIntentOrientation(intent);
        debugClock = intent.getBooleanExtra("qdisplay.clock", false);
        boolean usb = intent.getBooleanExtra("qdisplay.usb", false);
        String host = intent.getStringExtra("qdisplay.host");
        if (!usb && host == null) {
            return;
        }
        if (host != null) {
            inputHost.setText(host);
        }
        int port = intent.getIntExtra("qdisplay.port", 0);
        if (port > 0) {
            inputPort.setText(String.valueOf(port));
        }
        String pin = intent.getStringExtra("qdisplay.pin");
        if (pin != null) {
            inputPin.setText(pin);
        }
        final Runnable[] attempt = new Runnable[1];
        final int[] tries = {0};
        attempt[0] = () -> {
            if (surfaceView.getHolder().getSurface().isValid() || tries[0]++ > 12) {
                connect(usb);
            } else {
                surfaceView.postDelayed(attempt[0], 250);
            }
        };
        surfaceView.postDelayed(attempt[0], 250);
    }

    @Override
    protected void onStop() {
        super.onStop();
        activityResumed = false;
        activityWasStopped = true;
        ui.removeCallbacks(reconnectRunnable);
        reconnecting = false;
        if (!isChangingConfigurations()) {
            stopClient(false);
        }
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        stopClient(false);
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            hideSystemUi();
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        activityResumed = true;
        hideSystemUi();
        if (client == null && !connecting) {
            boolean shouldResume = activityWasStopped && autoReconnect && hasConnectedOnce
                    && lastHost != null && !userDisconnected;
            activityWasStopped = false;
            if (shouldResume) {
                reconnectAttempt = 0;
                scheduleReconnect(300);
            } else {
                showPanel(true);
            }
        }
    }

    @Override
    public void onBackPressed() {
        if (panelVisible) {
            // Back closes the settings panel when there is a session, a
            // reconnect or a search in progress; otherwise leave the app.
            if (isBusy()) {
                showPanel(false);
            } else {
                super.onBackPressed();
            }
        } else if (isBusy()) {
            // System Back / edge-swipe while a session, reconnect or search is
            // active opens the settings panel instead of closing the app.
            showPanel(true);
        } else {
            super.onBackPressed();
        }
    }

    private void connect(boolean usb) {
        if (connecting || client != null) {
            return;
        }
        // A reconnect attempt that the user did not open settings for hides
        // the panel and shows the connecting overlay. If the settings panel is
        // open, leave it alone so it is not closed under the user's fingers.
        boolean background = nextConnectIsBackground;
        nextConnectIsBackground = false;
        boolean preservePanel = reconnectingInBackground && panelVisible;
        reconnectingInBackground = false;

        String host = usb ? "127.0.0.1" : inputHost.getText().toString().trim();
        String portText = inputPort.getText().toString().trim();
        String pin = inputPin.getText().toString().trim();

        if (host.isEmpty()) {
            setStatus("Enter the PC's IP address (or use USB mode).", true);
            return;
        }
        int port;
        try {
            port = portText.isEmpty() ? DEFAULT_PORT : Integer.parseInt(portText);
        } catch (NumberFormatException e) {
            setStatus("Invalid port.", true);
            return;
        }
        if (port < 1 || port > 65535) {
            setStatus("Port must be between 1 and 65535.", true);
            return;
        }
        if (!surfaceView.getHolder().getSurface().isValid()) {
            setStatus("Video surface is not ready yet, try again.", true);
            return;
        }

        SharedPreferences.Editor editor = getSharedPreferences(PREFS, MODE_PRIVATE).edit();
        editor.putString("host", host);
        editor.putInt("port", port);
        editor.putString("pin", pin);
        editor.putBoolean("mouseMode", mouseMode);
        editor.apply();

        hideKeyboard();
        ui.removeCallbacks(reconnectRunnable);
        reconnecting = false;
        userDisconnected = false;
        connecting = true;
        backgroundReconnectAttempt = background;
        String target = background
                ? "Reconnecting…"
                : (usb ? "Connecting over USB…" : "Connecting to " + host + "…");
        setStatus(target, false);
        if (!preservePanel) {
            showPanel(false);
        }
        statsText.setText(reconnectAttempt > 0 ? "Reconnecting…" : "Connecting…");
        statsText.setVisibility(View.VISIBLE);

        int[] screenSize = displaySize();
        lastHost = host;
        lastPort = port;
        lastPin = pin;
        lastUsb = usb;
        getSharedPreferences(PREFS, MODE_PRIVATE).edit()
                .putString("lastHost", host)
                .putInt("lastPort", port)
                .putString("lastPin", pin)
                .putBoolean("lastUsb", usb)
                .apply();
        client = new StreamClient(host, port, pin, screenSize[0], screenSize[1],
                surfaceView.getHolder().getSurface(), this);
        client.start();
        updatePanelForConnection();
    }

    private int[] displaySize() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Rect bounds = getWindowManager().getMaximumWindowMetrics().getBounds();
            return new int[]{bounds.width(), bounds.height()};
        }
        DisplayMetrics metrics = new DisplayMetrics();
        getWindowManager().getDefaultDisplay().getRealMetrics(metrics);
        return new int[]{metrics.widthPixels, metrics.heightPixels};
    }

    private void stopClient(boolean userInitiated) {
        if (userInitiated) {
            userDisconnected = true;
            reconnecting = false;
            reconnectingInBackground = false;
            discovering = false;
            autoDiscoveryTried = true;
            discoveryToken++;
            reconnectAttempt = 0;
            ui.removeCallbacks(reconnectRunnable);
        }
        StreamClient old = client;
        client = null;
        connecting = false;
        if (old != null) {
            old.stop();
        }
        if (userInitiated) {
            setStatus("Disconnected.", false);
            statsText.setVisibility(View.GONE);
            btnPanel.setVisibility(View.GONE);
            showPanel(true);
        }
        if (userInitiated) {
            backgroundReconnectAttempt = false;
            nextConnectIsBackground = false;
        }
        updatePanelForConnection();
    }

    private void showPanel(boolean show) {
        panelVisible = show;
        panelScroll.setVisibility(show ? View.VISIBLE : View.GONE);
        btnClose.setVisibility(show && isBusy() ? View.VISIBLE : View.GONE);
        if (show) {
            ui.removeCallbacks(hidePanelButton);
            btnPanel.setVisibility(View.GONE);
            updatePanelForConnection();
        } else {
            revealPanelButton();
        }
    }

    private void updatePanelForConnection() {
        boolean connected = client != null && !connecting;
        boolean busy = isBusy();
        // While reconnecting (in the wait between attempts or during a
        // background attempt), keep the Wi-Fi / USB buttons and address fields
        // available so the user can connect manually or switch transport.
        boolean showForm = !connected && !(connecting && !backgroundReconnectAttempt);
        int formVisibility = showForm ? View.VISIBLE : View.GONE;
        btnWifi.setVisibility(formVisibility);
        btnUsb.setVisibility(formVisibility);
        inputHost.setEnabled(showForm);
        inputPort.setEnabled(showForm);
        inputPin.setEnabled(showForm);
        btnInputMode.setVisibility(connected ? View.VISIBLE : View.GONE);
        boolean reconnectCycle = reconnecting || backgroundReconnectAttempt;
        btnResume.setVisibility(connected || reconnectCycle ? View.VISIBLE : View.GONE);
        btnDisconnect.setVisibility(busy ? View.VISIBLE : View.GONE);
        btnDisconnect.setText(connecting || reconnectCycle || discovering ? "Cancel" : getString(R.string.disconnect));
        // Use INVISIBLE instead of GONE when idle so the controls below never
        // jump up and down as reconnect attempts start and stop.
        boolean spinnerActive = connecting || discovering || reconnectCycle;
        progress.setVisibility(spinnerActive ? View.VISIBLE : View.INVISIBLE);
        if (panelVisible || !busy) {
            ui.removeCallbacks(hidePanelButton);
            btnPanel.setVisibility(View.GONE);
        } else {
            revealPanelButton();
        }
        btnClose.setVisibility(panelVisible && busy ? View.VISIBLE : View.GONE);
    }

    private void toggleInputMode() {
        mouseMode = !mouseMode;
        getSharedPreferences(PREFS, MODE_PRIVATE).edit().putBoolean("mouseMode", mouseMode).apply();
        updateInputModeLabel();
        Toast.makeText(this, mouseMode ? "Mouse mode" : "Touch mode", Toast.LENGTH_SHORT).show();
        if (client != null) {
            try {
                client.sendInput(new JSONObject().put("type", "touch").put("action", "cancel"));
            } catch (Exception ignored) {
            }
        }
    }

    private void updateInputModeLabel() {
        btnInputMode.setText(mouseMode ? R.string.input_mouse : R.string.input_touch);
    }

    private void toggleStats() {
        showStats = !showStats;
        getSharedPreferences(PREFS, MODE_PRIVATE).edit()
                .putBoolean("showStats", showStats).apply();
        updateStatsLabel();
        if (!showStats) {
            statsText.setVisibility(View.GONE);
        } else if (client != null) {
            statsText.setVisibility(View.VISIBLE);
        }
        Toast.makeText(this, showStats ? "Stats shown" : "Stats hidden",
                Toast.LENGTH_SHORT).show();
    }

    private void updateStatsLabel() {
        if (btnStats != null) {
            btnStats.setText(showStats ? R.string.stats_on : R.string.stats_off);
        }
    }

    /**
     * The floating ☰ button was removed because it covered the remote
     * desktop (Start button, content). Settings open via Back/edge-swipe.
     */
    private void revealPanelButton() {
        ui.removeCallbacks(hidePanelButton);
        btnPanel.setVisibility(View.GONE);
    }

    private int defaultOrientationMode() {
        // Follow the tablet/phone rotation unless the user picks a fixed one.
        return ORIENT_AUTO;
    }

    private void cycleOrientation() {
        orientationMode = (orientationMode + 1) % 3;
        getSharedPreferences(PREFS, MODE_PRIVATE).edit()
                .putInt("orientationMode", orientationMode).apply();
        applyOrientation();
        Toast.makeText(this, btnOrientation.getText(), Toast.LENGTH_SHORT).show();
        if (client != null) {
            restartForOrientation();
        }
    }

    private void applyOrientation() {
        int requested;
        switch (orientationMode) {
            case ORIENT_LANDSCAPE:
                requested = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE;
                break;
            case ORIENT_PORTRAIT:
                requested = ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT;
                break;
            case ORIENT_AUTO:
            default:
                requested = ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR;
                break;
        }
        setRequestedOrientation(requested);
        updateOrientationLabel();
    }

    private void updateOrientationLabel() {
        if (btnOrientation == null) {
            return;
        }
        int text;
        switch (orientationMode) {
            case ORIENT_LANDSCAPE:
                text = R.string.orient_landscape;
                break;
            case ORIENT_PORTRAIT:
                text = R.string.orient_portrait;
                break;
            default:
                text = R.string.orient_auto;
                break;
        }
        btnOrientation.setText(text);
    }

    private void applyIntentOrientation(Intent intent) {
        String mode = intent.getStringExtra("qdisplay.orientation");
        if (mode == null) {
            return;
        }
        int parsed;
        if ("landscape".equalsIgnoreCase(mode)) {
            parsed = ORIENT_LANDSCAPE;
        } else if ("portrait".equalsIgnoreCase(mode)) {
            parsed = ORIENT_PORTRAIT;
        } else {
            parsed = ORIENT_AUTO;
        }
        if (parsed != orientationMode) {
            orientationMode = parsed;
            getSharedPreferences(PREFS, MODE_PRIVATE).edit()
                    .putInt("orientationMode", orientationMode).apply();
            applyOrientation();
            if (client != null) {
                restartForOrientation();
            }
        }
    }

    private void restartForOrientation() {
        StreamClient old = client;
        if (old == null) {
            return;
        }
        client = null;
        connecting = false;
        old.stop();
        showPanel(false);
        statsText.setText("Resizing…");
        statsText.setVisibility(View.VISIBLE);
        btnPanel.setVisibility(View.GONE);
        ui.postDelayed(this::reconnectLast, 900);
    }

    private void reconnectLast() {
        if (client != null || connecting || lastHost == null) {
            return;
        }
        inputHost.setText(lastHost);
        inputPort.setText(String.valueOf(lastPort));
        inputPin.setText(lastPin);
        connectWhenSurfaceReady(lastUsb, 0);
    }

    private void connectWhenSurfaceReady(boolean usb, int attempt) {
        if (client != null || connecting) {
            return;
        }
        if (surfaceView.getHolder().getSurface().isValid()) {
            connect(usb);
        } else if (attempt < 20) {
            ui.postDelayed(() -> connectWhenSurfaceReady(usb, attempt + 1), 200);
        } else if (autoReconnect && !userDisconnected) {
            scheduleReconnect(500);
        }
    }

    /**
     * SuperDisplay-style automatic reconnect: after an unexpected drop (or a
     * failed connect attempt) retry with growing delays, then keep trying at a
     * steady 5 second interval while the app stays in the foreground.
     */
    private void scheduleReconnect(long delayMs) {
        if (!autoReconnect || userDisconnected || client != null || connecting) {
            return;
        }
        if (lastHost == null) {
            return;
        }
        if (reconnectAttempt >= MAX_RECONNECT_ATTEMPTS) {
            reconnecting = false;
            backgroundReconnectAttempt = false;
            nextConnectIsBackground = false;
            reconnectAttempt = 0;
            setStatus("Could not reconnect. Tap Connect to try again.", true);
            statsText.setVisibility(View.GONE);
            showPanel(true);
            updatePanelForConnection();
            return;
        }
        reconnecting = true;
        backgroundReconnectAttempt = false;
        nextConnectIsBackground = false;
        statsText.setText(reconnectAttempt == 0
                ? "Reconnecting…"
                : "Reconnecting… (" + (reconnectAttempt + 1) + ")");
        statsText.setVisibility(View.VISIBLE);
        // Keep the settings button (☰) available while reconnecting so the
        // user can open the panel, change settings or cancel the reconnect.
        updatePanelForConnection();
        ui.removeCallbacks(reconnectRunnable);
        ui.postDelayed(reconnectRunnable, delayMs);
    }

    private long nextReconnectDelay() {
        int index = Math.min(reconnectAttempt, RECONNECT_DELAYS_MS.length - 1);
        return RECONNECT_DELAYS_MS[index];
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        boolean orientationChanged = newConfig.orientation != lastOrientation;
        lastOrientation = newConfig.orientation;
        if (surfaceView != null) {
            surfaceView.post(surfaceView::requestLayout);
        }
        if (orientationChanged && client != null && orientationMode == ORIENT_AUTO) {
            restartForOrientation();
        }
    }

    private void hideSystemUi() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            WindowInsetsController controller = getWindow().getInsetsController();
            if (controller != null) {
                controller.hide(WindowInsets.Type.systemBars());
                controller.setSystemBarsBehavior(
                        WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            }
        } else {
            getWindow().getDecorView().setSystemUiVisibility(
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                            | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                            | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_FULLSCREEN);
        }
    }

    private void hideKeyboard() {
        InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
        if (imm != null) {
            imm.hideSoftInputFromWindow(inputHost.getWindowToken(), 0);
        }
    }

    private void setStatus(String message, boolean error) {
        statusText.setText(message);
        statusText.setTextColor(error ? 0xFFFFB4AB : 0xB3FFFFFF);
    }

    // ---- StreamClient.Listener ----

    @Override
    public void onConnected(int width, int height, int fps, String display, String encoder) {
        runOnUiThread(() -> {
            connecting = false;
            reconnecting = false;
            backgroundReconnectAttempt = false;
            nextConnectIsBackground = false;
            reconnectAttempt = 0;
            autoDiscoveryTried = false;
            discovering = false;
            hasConnectedOnce = true;
            ui.removeCallbacks(reconnectRunnable);
            getSharedPreferences(PREFS, MODE_PRIVATE).edit()
                    .putBoolean("hasConnected", true)
                    .apply();
            videoWidth = width;
            videoHeight = height;
            videoFps = fps;
            if (width > 0 && height > 0) {
                surfaceView.setAspect(width, height);
            }
            // Do not yank the settings panel away if the user opened it while
            // QDisplay was reconnecting; it closes when they choose to.
            if (!panelVisible) {
                showPanel(false);
            }
            btnPanel.setVisibility(View.GONE);
            reconnectingInBackground = false;
            statsText.setVisibility(showStats ? View.VISIBLE : View.GONE);
            if (showStats) {
                statsText.setText(String.format(Locale.US, "%d×%d · waiting for video", width, height));
            }
            setStatus("Connected to " + display + " using " + encoder + ".", false);
            updatePanelForConnection();
            SharedPreferences prefs = getSharedPreferences(PREFS, MODE_PRIVATE);
            boolean hintShown = prefs.getBoolean("gestureHint", false);
            String toastText = display + " · " + width + "×" + height;
            if (!hintShown) {
                prefs.edit().putBoolean("gestureHint", true).apply();
                toastText += "\nSettings: swipe Back";
            }
            Toast.makeText(this, toastText,
                    hintShown ? Toast.LENGTH_SHORT : Toast.LENGTH_LONG).show();
            startClockOverlay();
        });
    }

    private void startClockOverlay() {
        if (!debugClock || !showStats) {
            return;
        }
        ui.post(new Runnable() {
            @Override
            public void run() {
                if (client == null || !debugClock) {
                    return;
                }
                String now = new java.text.SimpleDateFormat("HH:mm:ss.SSS", Locale.US)
                        .format(new java.util.Date());
                long frameMs = lastFrameHostMs;
                String frame = frameMs > 0
                        ? new java.text.SimpleDateFormat("HH:mm:ss.SSS", Locale.US)
                                .format(new java.util.Date(frameMs))
                        : "--";
                statsText.setVisibility(View.VISIBLE);
                statsText.setText(now + "   f " + frame);
                ui.postDelayed(this, 15);
            }
        });
    }

    @Override
    public void onVideoSize(int width, int height) {
        runOnUiThread(() -> {
            videoWidth = width;
            videoHeight = height;
            surfaceView.setAspect(width, height);
        });
    }

    @Override
    public void onStats(double fps, double megabitsPerSecond, long latencyMs, long hostFrameMs) {
        runOnUiThread(() -> {
            if (client == null || debugClock || !showStats) {
                return;
            }
            statsText.setVisibility(View.VISIBLE);
            statsText.setText(String.format(Locale.US, "%d×%d · %.0f fps · %.1f Mb/s · dec %d ms",
                    videoWidth, videoHeight, fps, megabitsPerSecond, latencyMs));
        });
    }

    @Override
    public void onFrameDisplayed(long hostFrameMs) {
        lastFrameHostMs = hostFrameMs;
    }

    @Override
    public void onDisconnected(String reason, boolean wasStreaming) {
        runOnUiThread(() -> {
            if (client == null) {
                return; // explicit disconnect already handled by stopClient()
            }
            client = null;
            connecting = false;
            backgroundReconnectAttempt = false;
            nextConnectIsBackground = false;
            boolean shouldRetry = autoReconnect && !userDisconnected && activityResumed
                    && lastHost != null && reconnectAttempt < MAX_RECONNECT_ATTEMPTS;
            // Keep the status text constant during the retry loop instead of
            // alternating between an error and "Connecting…" every attempt.
            setStatus(shouldRetry ? "Connection lost. Reconnecting…" : reason, true);
            if (shouldRetry) {
                long delay = nextReconnectDelay();
                reconnectAttempt++;
                // Keep the last frame visible and show a small overlay while
                // retrying instead of throwing the connection panel over it.
                // If the user opened settings, leave the panel open.
                if (!panelVisible) {
                    showPanel(false);
                }
                scheduleReconnect(delay);
            } else {
                reconnecting = false;
                boolean canRediscover = !lastUsb && autoReconnect && !userDisconnected
                        && !autoDiscoveryTried && lastHost != null
                        && !"127.0.0.1".equals(lastHost);
                if (canRediscover) {
                    // The PC may have received a new IP address from the router;
                    // look for it on the Wi-Fi network before giving up.
                    autoDiscoveryTried = true;
                    updatePanelForConnection();
                    ui.postDelayed(this::discoverAndConnect, 300);
                    return;
                }
                statsText.setVisibility(View.GONE);
                btnPanel.setVisibility(View.GONE);
                showPanel(true);
            }
            updatePanelForConnection();
        });
    }

    // ---- Touch / mouse input ----

    private boolean onVideoTouch(View view, MotionEvent event) {
        if (client == null) {
            return false;
        }
        // Settings open with Back / edge-swipe. Multi-finger touches are passed
        // straight through so pinch-to-zoom is never interrupted.
        Log.d(TAG, "touch action=" + event.getActionMasked()
                + " x=" + event.getX() + " y=" + event.getY()
                + " video=" + surfaceView.getWidth() + "x" + surfaceView.getHeight()
                + " at " + surfaceView.getLeft() + "," + surfaceView.getTop()
                + " inside=" + insideVideo(event, 0));
        if (event.getActionMasked() == MotionEvent.ACTION_DOWN && !insideVideo(event, 0)) {
            return false;
        }
        if (mouseMode) {
            return handleMouse(event);
        }
        return handleTouch(event);
    }

    private boolean insideVideo(MotionEvent event, int index) {
        float x = event.getX(index) - surfaceView.getLeft();
        float y = event.getY(index) - surfaceView.getTop();
        return x >= 0 && y >= 0 && x <= surfaceView.getWidth() && y <= surfaceView.getHeight();
    }

    private float videoX(MotionEvent event, int index) {
        return clamp((event.getX(index) - surfaceView.getLeft()) / surfaceView.getWidth());
    }

    private float videoY(MotionEvent event, int index) {
        return clamp((event.getY(index) - surfaceView.getTop()) / surfaceView.getHeight());
    }

    private boolean handleTouch(MotionEvent event) {
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
            case MotionEvent.ACTION_POINTER_DOWN: {
                int index = event.getActionIndex();
                sendTouch("down", event, index);
                break;
            }
            case MotionEvent.ACTION_MOVE: {
                for (int i = 0; i < event.getPointerCount(); i++) {
                    sendTouch("move", event, i);
                }
                break;
            }
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_POINTER_UP: {
                int index = event.getActionIndex();
                sendTouch("up", event, index);
                break;
            }
            case MotionEvent.ACTION_CANCEL:
                sendJsonQuietly("cancel");
                break;
            default:
                break;
        }
        return true;
    }

    private void sendTouch(String action, MotionEvent event, int index) {
        try {
            JSONObject message = new JSONObject();
            message.put("type", "touch");
            message.put("action", action);
            message.put("id", event.getPointerId(index));
            message.put("x", videoX(event, index));
            message.put("y", videoY(event, index));
            message.put("p", Math.max(0.02f, Math.min(1f, event.getPressure(index))));
            Log.d(TAG, "send " + action + " id=" + event.getPointerId(index)
                    + " " + message.getDouble("x") + "," + message.getDouble("y"));
            client.sendInput(message);
        } catch (Exception ignored) {
        }
    }

    private void sendJsonQuietly(String action) {
        try {
            client.sendInput(new JSONObject().put("type", "touch").put("action", action));
        } catch (Exception ignored) {
        }
    }

    private boolean handleMouse(MotionEvent event) {
        float density = getResources().getDisplayMetrics().density;
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_DOWN: {
                mouseDown = true;
                twoFinger = false;
                sendMouse("move", event.getX(), event.getY(), 0);
                sendMouse("down", event.getX(), event.getY(), 0);
                break;
            }
            case MotionEvent.ACTION_POINTER_DOWN: {
                if (event.getPointerCount() == 2) {
                    if (mouseDown) {
                        sendMouse("up", event.getX(0), event.getY(0), 0);
                        mouseDown = false;
                    }
                    twoFinger = true;
                    twoFingerMoved = false;
                    twoFingerStartMs = event.getEventTime();
                    twoFingerStartX = (event.getX(0) + event.getX(1)) / 2f;
                    twoFingerStartY = (event.getY(0) + event.getY(1)) / 2f;
                    twoFingerLastY = twoFingerStartY;
                    scrollAccum = 0f;
                }
                break;
            }
            case MotionEvent.ACTION_MOVE: {
                if (twoFinger && event.getPointerCount() >= 2) {
                    float cx = (event.getX(0) + event.getX(1)) / 2f;
                    float cy = (event.getY(0) + event.getY(1)) / 2f;
                    float dy = cy - twoFingerLastY;
                    twoFingerLastY = cy;
                    if (Math.abs(cx - twoFingerStartX) > 8f * density
                            || Math.abs(cy - twoFingerStartY) > 8f * density) {
                        twoFingerMoved = true;
                    }
                    scrollAccum += -dy / (48f * density);
                    int steps = (int) scrollAccum;
                    if (steps != 0) {
                        scrollAccum -= steps;
                        sendMouse("wheel", cx, cy, steps);
                    }
                } else if (mouseDown) {
                    sendMouse("move", event.getX(), event.getY(), 0);
                }
                break;
            }
            case MotionEvent.ACTION_POINTER_UP: {
                if (twoFinger && event.getPointerCount() == 2) {
                    finishTwoFinger(event);
                    twoFinger = false;
                }
                break;
            }
            case MotionEvent.ACTION_UP: {
                if (twoFinger) {
                    finishTwoFinger(event);
                    twoFinger = false;
                } else if (mouseDown) {
                    sendMouse("up", event.getX(), event.getY(), 0);
                    mouseDown = false;
                }
                break;
            }
            case MotionEvent.ACTION_CANCEL: {
                if (mouseDown) {
                    sendMouse("up", event.getX(), event.getY(), 0);
                    mouseDown = false;
                }
                twoFinger = false;
                sendJsonQuietly("cancel");
                break;
            }
            default:
                break;
        }
        return true;
    }

    private void finishTwoFinger(MotionEvent event) {
        long duration = event.getEventTime() - twoFingerStartMs;
        if (!twoFingerMoved && duration < 350 && event.getPointerCount() >= 2) {
            float cx = (event.getX(0) + event.getX(1)) / 2f;
            float cy = (event.getY(0) + event.getY(1)) / 2f;
            sendMouse("rightclick", cx, cy, 0);
        }
    }

    private void sendMouse(String action, float x, float y, int wheel) {
        if (client == null) {
            return;
        }
        try {
            JSONObject message = new JSONObject();
            message.put("type", "mouse");
            message.put("action", action);
            message.put("x", clamp((x - surfaceView.getLeft()) / surfaceView.getWidth()));
            message.put("y", clamp((y - surfaceView.getTop()) / surfaceView.getHeight()));
            if (wheel != 0) {
                message.put("wheel", wheel);
            }
            client.sendInput(message);
        } catch (Exception ignored) {
        }
    }

    private static float clamp(float value) {
        return Math.max(0f, Math.min(1f, value));
    }
}
