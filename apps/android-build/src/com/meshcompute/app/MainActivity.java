package com.meshcompute.app;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.res.AssetManager;
import android.graphics.Color;
import android.net.Uri;
import android.os.BatteryManager;
import android.os.Build;
import android.os.Bundle;
import android.os.PowerManager;
import android.provider.Settings;
import android.util.Log;
import android.view.ViewGroup;
import android.webkit.ConsoleMessage;
import android.webkit.JavascriptInterface;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import android.widget.Toast;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.HttpURLConnection;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.net.SocketTimeoutException;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Enumeration;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.Callable;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;

import org.json.JSONArray;
import org.json.JSONObject;

public class MainActivity extends Activity {

    private static final String TAG = "MeshCompute-App";
    private WebView webView;
    private MeshPhoneCoordinator phoneCoordinator;
    private final AtomicBoolean workerRunning = new AtomicBoolean(false);
    private Thread workerThread;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        // Request runtime permissions on Android 13+ (POST_NOTIFICATIONS)
        if (Build.VERSION.SDK_INT >= 33) {
            if (checkSelfPermission("android.permission.POST_NOTIFICATIONS") != android.content.pm.PackageManager.PERMISSION_GRANTED) {
                requestPermissions(new String[]{"android.permission.POST_NOTIFICATIONS"}, 101);
            }
        }

        // Enable Chrome devtools debugging on modern Android
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.KITKAT) {
            WebView.setWebContentsDebuggingEnabled(true);
        }

        phoneCoordinator = new MeshPhoneCoordinator(this);

        webView = new WebView(this);
        webView.setLayoutParams(new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT
        ));
        webView.setBackgroundColor(Color.parseColor("#F6F6F5"));

        WebSettings settings = webView.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setDatabaseEnabled(true);
        settings.setAllowFileAccess(true);
        settings.setAllowContentAccess(true);
        settings.setAllowFileAccessFromFileURLs(true);
        settings.setAllowUniversalAccessFromFileURLs(true);
        settings.setLoadsImagesAutomatically(true);
        settings.setMediaPlaybackRequiresUserGesture(false);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_ALWAYS_ALLOW);
        settings.setCacheMode(WebSettings.LOAD_DEFAULT);
        settings.setUseWideViewPort(true);
        settings.setLoadWithOverviewMode(false);
        settings.setSupportZoom(false);
        settings.setBuiltInZoomControls(false);
        if (Build.VERSION.SDK_INT >= 29) {
            settings.setForceDark(WebSettings.FORCE_DARK_OFF);
        }
        settings.setUserAgentString(settings.getUserAgentString() + " MeshComputeMobile/1.0");

        webView.addJavascriptInterface(new MeshAndroidBridge(this), "MeshAndroid");

        webView.setWebViewClient(new WebViewClient() {
            @Override
            public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
                Uri uri = request.getUrl();
                String host = uri.getHost();
                String path = uri.getPath();

                // Intercept localhost virtual domain to serve web assets with full CORS / ES module support
                int port = uri.getPort();
                if (("localhost".equalsIgnoreCase(host) || "appassets.androidplatform.net".equalsIgnoreCase(host)) && (port == -1 || port == 80)) {
                    return serveAsset(path);
                }

                // Normal network calls (to mesh coordinator 192.168.x.x, etc.) proceed through standard network stack
                return null;
            }

            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                String url = request.getUrl().toString();
                if (url.startsWith("http://localhost") ||
                    url.startsWith("https://localhost") ||
                    url.startsWith("http://127.0.0.1") ||
                    url.startsWith("http://192.168.") ||
                    url.startsWith("http://10.") ||
                    url.startsWith("http://172.") ||
                    url.startsWith("http://100.")) {
                    return false;
                }
                try {
                    Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
                    startActivity(intent);
                    return true;
                } catch (Exception e) {
                    return false;
                }
            }

            @Override
            public void onReceivedError(WebView view, WebResourceRequest request, WebResourceError error) {
                super.onReceivedError(view, request, error);
                if (request.isForMainFrame()) {
                    Log.e(TAG, "Main frame error: " + error.getDescription());
                }
            }
        });

        webView.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onConsoleMessage(ConsoleMessage cm) {
                Log.d("MeshCompute-JS", "[" + cm.messageLevel() + "] " + cm.message() + " -- Line: " + cm.lineNumber());
                return true;
            }
        });

        // Load the local web application over virtual localhost origin
        webView.clearCache(true);
        webView.loadUrl("http://localhost/index.html");
        FrameLayout rootContainer = new FrameLayout(this);
        rootContainer.setFitsSystemWindows(true);
        rootContainer.setBackgroundColor(Color.parseColor("#F6F6F5"));
        rootContainer.addView(webView);
        setContentView(rootContainer);
        handleOpenTabIntent(getIntent());
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handleOpenTabIntent(intent);
    }

    private volatile String pendingOpenTab = "";

    private void handleOpenTabIntent(Intent intent) {
        if (intent == null) return;
        final String tab = intent.getStringExtra("open_tab");
        if (tab != null && !tab.isEmpty()) {
            pendingOpenTab = tab;
        }
        if (("stream".equals(tab) || "tasks".equals(tab)) && webView != null) {
            webView.postDelayed(new Runnable() {
                @Override
                public void run() {
                    if (webView != null) {
                        webView.evaluateJavascript(
                                "if(window.__meshOpenTab){window.__meshOpenTab('" + tab + "');}else{window.location.hash='#/" + tab + "';}",
                                null
                        );
                    }
                }
            }, 350);
        }
    }

    private WebResourceResponse serveAsset(String rawPath) {
        if (rawPath == null || rawPath.isEmpty() || rawPath.equals("/")) {
            rawPath = "/index.html";
        }

        // Clean path to point to assets/web/...
        String cleaned = rawPath.startsWith("/") ? rawPath.substring(1) : rawPath;
        String assetPath = "web/" + cleaned;

        try {
            AssetManager am = getAssets();
            InputStream is = am.open(assetPath);
            String mime = getMimeType(assetPath);

            Map<String, String> headers = new HashMap<>();
            headers.put("Access-Control-Allow-Origin", "*");
            headers.put("Access-Control-Allow-Methods", "GET, OPTIONS");
            headers.put("Access-Control-Allow-Headers", "*");
            headers.put("Cache-Control", "no-store, must-revalidate");

            return new WebResourceResponse(mime, "UTF-8", 200, "OK", headers, is);
        } catch (Exception e) {
            Log.w(TAG, "Asset not found: " + assetPath + " (" + e.getMessage() + ")");
            return new WebResourceResponse("text/plain", "UTF-8", 404, "Not Found", new HashMap<String, String>(), new ByteArrayInputStream(new byte[0]));
        }
    }

    private String getMimeType(String path) {
        String lower = path.toLowerCase();
        if (lower.endsWith(".html") || lower.endsWith(".htm")) return "text/html";
        if (lower.endsWith(".js") || lower.endsWith(".mjs")) return "application/javascript";
        if (lower.endsWith(".css")) return "text/css";
        if (lower.endsWith(".png")) return "image/png";
        if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) return "image/jpeg";
        if (lower.endsWith(".svg")) return "image/svg+xml";
        if (lower.endsWith(".json")) return "application/json";
        if (lower.endsWith(".ico")) return "image/x-icon";
        if (lower.endsWith(".woff2")) return "font/woff2";
        if (lower.endsWith(".woff")) return "font/woff";
        return "application/octet-stream";
    }

    @Override
    public void onBackPressed() {
        if (webView != null && webView.canGoBack()) {
            webView.goBack();
        } else {
            super.onBackPressed();
        }
    }

    private boolean batteryExemptPrompted = false;

    private void ensureBatteryExemptionPrompted() {
        if (batteryExemptPrompted || Build.VERSION.SDK_INT < 23) return;
        batteryExemptPrompted = true;
        try {
            PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
            if (pm != null && !pm.isIgnoringBatteryOptimizations(getPackageName())) {
                Intent i = new Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS);
                i.setData(Uri.parse("package:" + getPackageName()));
                startActivity(i);
            }
        } catch (Throwable t) {
            Log.w(TAG, "battery exemption prompt skipped: " + t.getMessage());
        }
    }

    private void dispatchBgService(Intent intent) {
        if (Build.VERSION.SDK_INT >= 26) {
            startForegroundService(intent);
        } else {
            startService(intent);
        }
    }

    @Override
    protected void onDestroy() {
        // Note: MeshBackgroundService intentionally stays alive after Activity close/screen-off
        // until the user explicitly leaves the room (stopMobileWorker / stopPhoneCoordinator).
        if (webView != null) {
            webView.destroy();
        }
        super.onDestroy();
    }

    private synchronized void startMobileWorkerLoop(final String coordinatorUrl, final String nodeId) {
        stopMobileWorkerLoop();
        if (coordinatorUrl == null || coordinatorUrl.trim().isEmpty() || nodeId == null || nodeId.trim().isEmpty()) {
            return;
        }
        final String base = coordinatorUrl.trim().replaceAll("/+$", "");
        workerRunning.set(true);
        workerThread = new Thread(new Runnable() {
            @Override
            public void run() {
                while (workerRunning.get()) {
                    try {
                        String nextResp = httpPostJson(base + "/api/v1/worker/next", "{\"node_id\":\"" + escapeJson(nodeId) + "\"}");
                        if (nextResp != null) {
                            JSONObject obj = new JSONObject(nextResp);
                            JSONObject task = obj.optJSONObject("task");
                            if (task != null) {
                                executeAndReportTask(base, nodeId, task);
                                continue;
                            }
                        }
                        Thread.sleep(1100);
                    } catch (InterruptedException ie) {
                        break;
                    } catch (Exception e) {
                        try { Thread.sleep(1800); } catch (InterruptedException ignored) { break; }
                    }
                }
            }
        }, "mesh-android-worker");
        workerThread.start();
    }

    private synchronized void stopMobileWorkerLoop() {
        workerRunning.set(false);
        if (workerThread != null) {
            workerThread.interrupt();
            workerThread = null;
        }
    }

    private void executeAndReportTask(String base, String nodeId, JSONObject task) {
        String taskId = task.optString("task_id", "");
        long fence = task.optLong("fencing_token", 1);
        String workload = task.optString("workload_type", "native").toLowerCase();
        JSONObject payload = task.optJSONObject("payload");
        if (payload == null) payload = new JSONObject();

        long t0 = System.currentTimeMillis();
        try {
            String cmd = payload.optString("command", "").trim();
            // Reject desktop-only commands (PowerShell / Python / Windows .exe) so a desktop worker executes them
            if (!cmd.isEmpty() && (cmd.toLowerCase().contains("powershell")
                    || cmd.toLowerCase().contains(".ps1")
                    || cmd.toLowerCase().contains(".exe")
                    || cmd.toLowerCase().startsWith("python"))) {
                JSONObject rej = new JSONObject();
                rej.put("node_id", nodeId);
                rej.put("task_id", taskId);
                rej.put("reason", "requires desktop runtime");
                httpPostJson(base + "/api/v1/worker/reject", rej.toString());
                return;
            }

            JSONObject result = new JSONObject();
            result.put("executed_on", Build.MANUFACTURER + " " + Build.MODEL);
            result.put("node_id", nodeId);
            result.put("workload_type", workload);

            String kind = payload.optString("kind", payload.optString("op", "")).toLowerCase();
            if ("prime_count".equals(kind) || "primes".equals(kind) || payload.has("limit")) {
                int limit = Math.max(1000, Math.min(2_000_000, payload.optInt("limit", 120000)));
                int count = countPrimes(limit);
                result.put("primes_found", count);
                result.put("limit", limit);
                result.put("stdout", "Counted " + count + " primes up to " + limit + " on " + Build.MODEL);
            } else if ("matrix_mul".equals(kind) || "matrix".equals(kind) || payload.has("matrix_size")) {
                int n = Math.max(32, Math.min(256, payload.optInt("matrix_size", 128)));
                double checksum = runMatrixMultiply(n);
                result.put("matrix_size", n);
                result.put("checksum", checksum);
                result.put("stdout", "Multiplied " + n + "x" + n + " float64 matrices (checksum=" + String.format("%.4f", checksum) + ") on " + Build.MODEL);
            } else if ("sha256".equals(kind) || "hash_bench".equals(kind) || payload.has("iterations")) {
                int iters = Math.max(100, Math.min(200000, payload.optInt("iterations", 25000)));
                String digest = runSha256Rounds(payload.optString("input", "mesh-compute"), iters);
                result.put("iterations", iters);
                result.put("digest", digest);
                result.put("stdout", "Computed " + iters + " SHA-256 rounds: " + digest + " on " + Build.MODEL);
            } else if (!cmd.isEmpty() && cmd.toLowerCase().startsWith("echo ")) {
                String out = cmd.substring(5).trim();
                result.put("stdout", out);
            } else {
                // Default compute shard / benchmark
                int limit = payload.optInt("work_units", 80000);
                int count = countPrimes(Math.max(5000, Math.min(1_000_000, limit)));
                result.put("primes_found", count);
                result.put("shard_index", payload.optInt("shard_index", 0));
                result.put("stdout", "Completed compute task (" + count + " primes) on " + Build.MODEL);
            }

            long dur = Math.max(1L, System.currentTimeMillis() - t0);
            result.put("duration_ms", dur);

            JSONObject done = new JSONObject();
            done.put("node_id", nodeId);
            done.put("task_id", taskId);
            done.put("success", true);
            done.put("result", result);
            done.put("duration_ms", dur);
            done.put("fencing_token", fence);
            httpPostJson(base + "/api/v1/worker/complete", done.toString());
        } catch (Exception e) {
            try {
                JSONObject fail = new JSONObject();
                fail.put("node_id", nodeId);
                fail.put("task_id", taskId);
                fail.put("success", false);
                fail.put("error", e.getMessage());
                fail.put("duration_ms", Math.max(1L, System.currentTimeMillis() - t0));
                fail.put("fencing_token", fence);
                httpPostJson(base + "/api/v1/worker/complete", fail.toString());
            } catch (Exception ignored) {}
        }
    }

    private int countPrimes(int limit) {
        boolean[] composite = new boolean[limit + 1];
        int count = 0;
        for (int i = 2; i <= limit; i++) {
            if (!composite[i]) {
                count++;
                if ((long) i * i <= limit) {
                    for (int j = i * i; j <= limit; j += i) {
                        composite[j] = true;
                    }
                }
            }
        }
        return count;
    }

    private double runMatrixMultiply(int n) {
        double[][] a = new double[n][n];
        double[][] b = new double[n][n];
        for (int i = 0; i < n; i++) {
            for (int j = 0; j < n; j++) {
                a[i][j] = ((i + j) % 13) * 0.125;
                b[i][j] = ((i * 3 + j) % 17) * 0.0625;
            }
        }
        double sum = 0.0;
        for (int i = 0; i < n; i++) {
            for (int j = 0; j < n; j++) {
                double acc = 0.0;
                for (int k = 0; k < n; k++) {
                    acc += a[i][k] * b[k][j];
                }
                sum += acc;
            }
        }
        return sum;
    }

    private String runSha256Rounds(String seed, int rounds) throws Exception {
        MessageDigest md = MessageDigest.getInstance("SHA-256");
        byte[] cur = seed.getBytes(StandardCharsets.UTF_8);
        for (int i = 0; i < rounds; i++) {
            cur = md.digest(cur);
        }
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < 8 && i < cur.length; i++) {
            sb.append(String.format("%02x", cur[i]));
        }
        return sb.toString();
    }

    private static String httpPostJson(String urlStr, String jsonBody) {
        HttpURLConnection conn = null;
        try {
            byte[] data = jsonBody.getBytes(StandardCharsets.UTF_8);
            conn = (HttpURLConnection) new URL(urlStr).openConnection();
            conn.setRequestMethod("POST");
            conn.setConnectTimeout(2500);
            conn.setReadTimeout(4000);
            conn.setDoOutput(true);
            conn.setFixedLengthStreamingMode(data.length);
            conn.setRequestProperty("Content-Type", "application/json");
            OutputStream os = conn.getOutputStream();
            os.write(data);
            os.flush();
            os.close();
            if (conn.getResponseCode() >= 200 && conn.getResponseCode() < 300) {
                InputStream is = conn.getInputStream();
                ByteArrayOutputStream bos = new ByteArrayOutputStream();
                byte[] buf = new byte[4096];
                int n;
                while ((n = is.read(buf)) != -1) bos.write(buf, 0, n);
                return bos.toString("UTF-8");
            }
        } catch (Exception ignored) {
        } finally {
            if (conn != null) conn.disconnect();
        }
        return null;
    }

    private static String escapeJson(String s) {
        return s.replace("\\", "\\\\").replace("\"", "\\\"");
    }

    public class MeshAndroidBridge {
        private final Context context;

        public MeshAndroidBridge(Context context) {
            this.context = context;
        }

        @JavascriptInterface
        public String getDeviceModel() {
            return Build.MANUFACTURER + " " + Build.MODEL;
        }

        @JavascriptInterface
        public String getAndroidVersion() {
            return "Android " + Build.VERSION.RELEASE + " (API " + Build.VERSION.SDK_INT + ")";
        }

        @JavascriptInterface
        public void showToast(final String message) {
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    Toast.makeText(context, message, Toast.LENGTH_SHORT).show();
                }
            });
        }

        @JavascriptInterface
        public int getBatteryPercent() {
            try {
                Intent batteryStatus = context.registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
                if (batteryStatus == null) return -1;
                int level = batteryStatus.getIntExtra(BatteryManager.EXTRA_LEVEL, -1);
                int scale = batteryStatus.getIntExtra(BatteryManager.EXTRA_SCALE, -1);
                if (level >= 0 && scale > 0) {
                    return (level * 100) / scale;
                }
            } catch (Exception ignored) {}
            return -1;
        }

        @JavascriptInterface
        public long getAvailableRamBytes() {
            try {
                ActivityManager actManager = (ActivityManager) context.getSystemService(Context.ACTIVITY_SERVICE);
                ActivityManager.MemoryInfo memInfo = new ActivityManager.MemoryInfo();
                if (actManager != null) {
                    actManager.getMemoryInfo(memInfo);
                    return memInfo.availMem;
                }
            } catch (Exception ignored) {}
            return 0;
        }

        @JavascriptInterface
        public long getTotalRamBytes() {
            try {
                ActivityManager actManager = (ActivityManager) context.getSystemService(Context.ACTIVITY_SERVICE);
                ActivityManager.MemoryInfo memInfo = new ActivityManager.MemoryInfo();
                if (actManager != null) {
                    actManager.getMemoryInfo(memInfo);
                    return memInfo.totalMem;
                }
            } catch (Exception ignored) {}
            return 0;
        }

        @JavascriptInterface
        public String getPermissionStatus() {
            boolean notifOk = true;
            if (Build.VERSION.SDK_INT >= 33) {
                notifOk = context.checkSelfPermission("android.permission.POST_NOTIFICATIONS")
                        == android.content.pm.PackageManager.PERMISSION_GRANTED;
            }
            boolean batteryOk = true;
            if (Build.VERSION.SDK_INT >= 23) {
                try {
                    PowerManager pm = (PowerManager) context.getSystemService(Context.POWER_SERVICE);
                    batteryOk = pm == null || pm.isIgnoringBatteryOptimizations(context.getPackageName());
                } catch (Throwable ignored) {}
            }
            String netType = DeviceTelemetry.getNetworkInterfaceType(context);
            return "{\"notificationsGranted\":" + notifOk
                    + ",\"batteryUnrestricted\":" + batteryOk
                    + ",\"wifiConnected\":" + ("wifi".equals(netType) || "ethernet".equals(netType))
                    + "}";
        }

        @JavascriptInterface
        public void requestAllPermissions() {
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    if (Build.VERSION.SDK_INT >= 33) {
                        if (checkSelfPermission("android.permission.POST_NOTIFICATIONS")
                                != android.content.pm.PackageManager.PERMISSION_GRANTED) {
                            requestPermissions(new String[]{"android.permission.POST_NOTIFICATIONS"}, 101);
                        }
                    }
                    batteryExemptPrompted = false;
                    ensureBatteryExemptionPrompted();
                }
            });
        }

        /**
         * Find Mesh-Compute hosts on the LAN or phone hotspot without manual IP entry.
         *
         * Combines UDP :50000 discovery (with a WifiManager.MulticastLock so Android/MIUI
         * delivers broadcast packets) AND a fast 32-thread /24 HTTP /api/v1/cluster sweep
         * across the device's own active IPv4 subnet(s), which succeeds even when AP
         * isolation or hotspot NAT blocks UDP broadcasts.
         */
        @JavascriptInterface
        public String discoverRoomDetails() {
            Map<String, JSONObject> rooms = new LinkedHashMap<>();
            android.net.wifi.WifiManager wm = (android.net.wifi.WifiManager) context.getApplicationContext().getSystemService(Context.WIFI_SERVICE);
            android.net.wifi.WifiManager.MulticastLock mlock = null;
            DatagramSocket socket = null;
            DatagramSocket beaconListener = null;

            try {
                if (wm != null) {
                    mlock = wm.createMulticastLock("MeshCompute:Discovery");
                    mlock.setReferenceCounted(false);
                    mlock.acquire();
                }

                socket = new DatagramSocket();
                socket.setBroadcast(true);
                socket.setSoTimeout(250);

                // Also try listening briefly on 50000 to catch periodic unsolicited coordinator beacons.
                try {
                    beaconListener = new DatagramSocket(null);
                    beaconListener.setReuseAddress(true);
                    beaconListener.bind(new java.net.InetSocketAddress(50000));
                    beaconListener.setBroadcast(true);
                    beaconListener.setSoTimeout(200);
                } catch (Throwable ignored) {
                    beaconListener = null;
                }

                byte[] probe = "MESH_DISCOVER".getBytes("UTF-8");
                sendProbe(socket, probe, "255.255.255.255");
                String directed = subnetBroadcast();
                if (directed != null) sendProbe(socket, probe, directed);
                String gw = getGatewayIp();
                if (gw != null && !gw.isEmpty()) sendProbe(socket, probe, gw);

                long deadline = System.currentTimeMillis() + 950;
                byte[] buf = new byte[2048];
                while (System.currentTimeMillis() < deadline) {
                    receiveAnnouncement(socket, buf, rooms);
                    if (beaconListener != null) receiveAnnouncement(beaconListener, buf, rooms);
                }
            } catch (Exception e) {
                Log.w(TAG, "UDP discovery warning: " + e.getMessage());
            } finally {
                if (socket != null) socket.close();
                if (beaconListener != null) beaconListener.close();
                if (mlock != null && mlock.isHeld()) {
                    try { mlock.release(); } catch (Throwable ignored) {}
                }
            }

            // Always supplement with a fast parallel /24 subnet HTTP probe on active interfaces
            // and gateway subnet, so hotspot NAT / AP isolation never prevents finding the host.
            if (rooms.isEmpty()) {
                sweepActiveSubnets(rooms);
            }

            JSONArray arr = new JSONArray();
            for (JSONObject r : rooms.values()) {
                arr.put(r);
            }
            return arr.toString();
        }

        private void receiveAnnouncement(DatagramSocket sock, byte[] buf, Map<String, JSONObject> rooms) {
            try {
                DatagramPacket reply = new DatagramPacket(buf, buf.length);
                sock.receive(reply);
                String body = new String(reply.getData(), 0, reply.getLength(), "UTF-8").trim();
                JSONObject obj = new JSONObject(body);
                String ep = obj.optString("control_endpoint", "");
                if (ep.isEmpty()) {
                    ep = "http://" + reply.getAddress().getHostAddress() + ":8080";
                }
                ep = ep.replaceAll("/+$", "");
                if (ep.contains("127.0.0.1")) {
                    ep = "http://" + reply.getAddress().getHostAddress() + ":8080";
                }
                JSONObject entry = verifyRoomEndpoint(ep);
                if (entry == null) {
                    entry = new JSONObject();
                    entry.put("endpoint", ep);
                    entry.put("room_name", obj.optString("room_name", "Mesh Room"));
                    entry.put("cluster_id", obj.optString("cluster_id", ""));
                    entry.put("online_nodes", 1);
                }
                synchronized (rooms) {
                    rooms.put(entry.optString("endpoint", ep), entry);
                }
            } catch (SocketTimeoutException ignored) {
            } catch (Throwable ignored) {}
        }

        private void sweepActiveSubnets(final Map<String, JSONObject> rooms) {
            Set<String> prefixes = new LinkedHashSet<>();
            try {
                String gw = getGatewayIp();
                if (gw != null && gw.contains(".")) {
                    prefixes.add(gw.substring(0, gw.lastIndexOf('.')));
                }
                Enumeration<NetworkInterface> nics = NetworkInterface.getNetworkInterfaces();
                while (nics != null && nics.hasMoreElements()) {
                    NetworkInterface nic = nics.nextElement();
                    if (!nic.isUp() || nic.isLoopback()) continue;
                    Enumeration<InetAddress> addrs = nic.getInetAddresses();
                    while (addrs.hasMoreElements()) {
                        InetAddress addr = addrs.nextElement();
                        if (addr instanceof Inet4Address && !addr.isLoopbackAddress()) {
                            String ip = addr.getHostAddress();
                            if (ip.contains(".") && !ip.startsWith("169.254.")) {
                                prefixes.add(ip.substring(0, ip.lastIndexOf('.')));
                            }
                        }
                    }
                }
            } catch (Throwable ignored) {}

            // Common hotspot & LAN fallback prefixes if Android restricts interface enumeration
            if (prefixes.isEmpty()) {
                prefixes.add("192.168.43");
                prefixes.add("192.168.1");
                prefixes.add("192.168.0");
            }

            List<String> candidateHosts = new ArrayList<>();
            for (String prefix : prefixes) {
                for (int i = 1; i <= 254; i++) {
                    candidateHosts.add("http://" + prefix + "." + i + ":8080");
                }
            }

            ExecutorService pool = Executors.newFixedThreadPool(32);
            List<Future<JSONObject>> futures = new ArrayList<>(candidateHosts.size());
            for (final String ep : candidateHosts) {
                futures.add(pool.submit(new Callable<JSONObject>() {
                    @Override
                    public JSONObject call() {
                        return verifyRoomEndpoint(ep);
                    }
                }));
            }
            pool.shutdown();
            try { pool.awaitTermination(2400, TimeUnit.MILLISECONDS); } catch (InterruptedException ignored) {}
            pool.shutdownNow();
            for (Future<JSONObject> f : futures) {
                if (f.isDone() && !f.isCancelled()) {
                    try {
                        JSONObject r = f.get();
                        if (r != null) {
                            synchronized (rooms) {
                                rooms.put(r.optString("endpoint"), r);
                            }
                        }
                    } catch (Throwable ignored) {}
                }
            }
        }

        private JSONObject verifyRoomEndpoint(String baseUrl) {
            try {
                HttpURLConnection conn = (HttpURLConnection) new URL(baseUrl + "/api/v1/cluster").openConnection();
                conn.setRequestMethod("GET");
                conn.setConnectTimeout(220);
                conn.setReadTimeout(300);
                if (conn.getResponseCode() != 200) return null;
                InputStream is = conn.getInputStream();
                ByteArrayOutputStream baos = new ByteArrayOutputStream();
                byte[] b = new byte[1024];
                int n;
                while ((n = is.read(b)) > 0) baos.write(b, 0, n);
                is.close();
                JSONObject cl = new JSONObject(new String(baos.toByteArray(), StandardCharsets.UTF_8));
                if (!cl.has("cluster_id")) return null;
                JSONObject out = new JSONObject();
                out.put("endpoint", baseUrl);
                out.put("room_name", cl.optString("room_name", "Mesh-Compute Room"));
                out.put("cluster_id", cl.optString("cluster_id", ""));
                out.put("online_nodes", cl.optInt("online_nodes", 0));
                return out;
            } catch (Throwable ignored) {
                return null;
            }
        }

        @JavascriptInterface
        public String discoverRoomEndpoints() {
            Set<String> endpoints = new LinkedHashSet<>();
            try {
                JSONArray details = new JSONArray(discoverRoomDetails());
                for (int i = 0; i < details.length(); i++) {
                    String ep = details.optJSONObject(i).optString("endpoint", "");
                    if (!ep.isEmpty()) endpoints.add(ep);
                }
            } catch (Throwable ignored) {}

            StringBuilder json = new StringBuilder("[");
            boolean first = true;
            for (String ep : endpoints) {
                if (!first) json.append(',');
                json.append('"').append(ep.replace("\"", "")).append('"');
                first = false;
            }
            json.append(']');
            return json.toString();
        }

        private void sendProbe(DatagramSocket socket, byte[] probe, String address) {
            try {
                socket.send(new DatagramPacket(probe, probe.length, InetAddress.getByName(address), 50000));
            } catch (IOException ignored) {
                // one broadcast address failing must not stop the other
            }
        }

        /** The x.x.x.255 address for this Wi-Fi network, or null when unknown. */
        private String subnetBroadcast() {
            try {
                android.net.wifi.WifiManager wm = (android.net.wifi.WifiManager) context.getApplicationContext().getSystemService(Context.WIFI_SERVICE);
                if (wm == null) return null;
                android.net.DhcpInfo dhcp = wm.getDhcpInfo();
                if (dhcp == null || dhcp.ipAddress == 0 || dhcp.netmask == 0) return null;
                int bcast = (dhcp.ipAddress & dhcp.netmask) | ~dhcp.netmask;
                return (bcast & 0xFF) + "." + ((bcast >> 8) & 0xFF) + "." + ((bcast >> 16) & 0xFF) + "." + ((bcast >> 24) & 0xFF);
            } catch (Exception ignored) {
                return null;
            }
        }

        /** Read a top-level string field from a small JSON object without a parser. */
        private String jsonStringField(String json, String key) {
            String needle = "\"" + key + "\"";
            int k = json.indexOf(needle);
            if (k < 0) return null;
            int colon = json.indexOf(':', k + needle.length());
            if (colon < 0) return null;
            int quote = json.indexOf('"', colon + 1);
            if (quote < 0) return null;
            int end = json.indexOf('"', quote + 1);
            if (end < 0) return null;
            return json.substring(quote + 1, end);
        }

        /**
         * The panel's real numbers, for the streaming control layout.
         *
         * The WebView reports CSS pixels, which are rounded by the density, and
         * exposes no refresh rate at all. The phone knows both, so the layout
         * for this device is computed from these values instead of a guess.
         */
        @JavascriptInterface
        public String getDisplayInfo() {
            try {
                android.util.DisplayMetrics dm = context.getResources().getDisplayMetrics();
                float refresh = 60f;
                if (Build.VERSION.SDK_INT >= 30) {
                    android.view.Display display = getDisplay();
                    if (display != null) refresh = display.getRefreshRate();
                } else {
                    android.view.Display display = getWindowManager().getDefaultDisplay();
                    if (display != null) refresh = display.getRefreshRate();
                }
                if (!(refresh > 1f) || refresh > 240f) refresh = 60f;
                return "{\"width\":" + dm.widthPixels
                        + ",\"height\":" + dm.heightPixels
                        + ",\"density\":" + dm.density
                        + ",\"densityDpi\":" + dm.densityDpi
                        + ",\"refreshHz\":" + refresh + "}";
            } catch (Exception e) {
                return "{}";
            }
        }

        @JavascriptInterface
        public String getGatewayIp() {
            try {
                android.net.wifi.WifiManager wm = (android.net.wifi.WifiManager) context.getApplicationContext().getSystemService(Context.WIFI_SERVICE);
                if (wm != null) {
                    android.net.DhcpInfo dhcp = wm.getDhcpInfo();
                    if (dhcp != null && dhcp.gateway != 0) {
                        int ip = dhcp.gateway;
                        return (ip & 0xFF) + "." + ((ip >> 8) & 0xFF) + "." + ((ip >> 16) & 0xFF) + "." + ((ip >> 24) & 0xFF);
                    }
                }
            } catch (Exception ignored) {}
            return "";
        }

        @JavascriptInterface
        public void openGamePlayer(final String hostUrl, final String gameId, final String gameName, final String nodeId, final String mode) {
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    Intent intent = new Intent(context, GamePlayerActivity.class);
                    intent.putExtra("hostUrl", hostUrl);
                    intent.putExtra("gameId", gameId);
                    intent.putExtra("gameName", gameName);
                    intent.putExtra("nodeId", nodeId);
                    intent.putExtra("mode", mode);
                    startActivity(intent);
                }
            });
        }

        @JavascriptInterface
        public String consumePendingTab() {
            String t = pendingOpenTab;
            pendingOpenTab = "";
            return t != null ? t : "";
        }

        @JavascriptInterface
        public void notifyGameStream(final String title, final String body, final String gameId) {
            MeshNotifications.notifyGameStream(context, title, body, gameId);
        }

        @JavascriptInterface
        public int getCpuCores() {
            return DeviceTelemetry.getCpuCores();
        }

        @JavascriptInterface
        public String getCpuModel() {
            return DeviceTelemetry.getCpuModel();
        }

        @JavascriptInterface
        public String getArchitecture() {
            return DeviceTelemetry.getArchitecture();
        }

        @JavascriptInterface
        public double getCpuUtilizationPercent() {
            return DeviceTelemetry.getCpuUtilizationPercent(MeshBackgroundService.isWorkerActiveStatic());
        }

        @JavascriptInterface
        public String getGpuModel() {
            return DeviceTelemetry.getGpuModel(context);
        }

        @JavascriptInterface
        public long getStorageAvailableBytes() {
            return DeviceTelemetry.getAvailableStorageBytes();
        }

        @JavascriptInterface
        public int getWifiLinkSpeedMbps() {
            return DeviceTelemetry.getWifiLinkSpeedMbps(context);
        }

        @JavascriptInterface
        public String getNetworkType() {
            return DeviceTelemetry.getNetworkInterfaceType(context);
        }

        @JavascriptInterface
        public float getBatteryTempC() {
            return DeviceTelemetry.getBatteryTempC(context);
        }

        @JavascriptInterface
        public boolean isBatteryCharging() {
            return DeviceTelemetry.isCharging(context);
        }

        @JavascriptInterface
        public boolean isIgnoringBatteryOptimizations() {
            if (Build.VERSION.SDK_INT < 23) return true;
            try {
                PowerManager pm = (PowerManager) context.getSystemService(Context.POWER_SERVICE);
                return pm != null && pm.isIgnoringBatteryOptimizations(context.getPackageName());
            } catch (Throwable ignored) {
                return false;
            }
        }

        @JavascriptInterface
        public void requestIgnoreBatteryOptimizations() {
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    batteryExemptPrompted = false;
                    ensureBatteryExemptionPrompted();
                }
            });
        }

        @JavascriptInterface
        public String getLocalLanIp() {
            String fromSvc = MeshBackgroundService.getLocalLanIpStatic();
            if (fromSvc != null && !"127.0.0.1".equals(fromSvc)) return fromSvc;
            return phoneCoordinator != null ? phoneCoordinator.getLocalLanIp() : "127.0.0.1";
        }

        @JavascriptInterface
        public boolean startPhoneCoordinator(String roomName, String mode, String nodeId, String displayName, String capsJson) {
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    ensureBatteryExemptionPrompted();
                }
            });
            Intent i = new Intent(context, MeshBackgroundService.class);
            i.setAction(MeshBackgroundService.ACTION_START_COORD);
            i.putExtra(MeshBackgroundService.EXTRA_ROOM_NAME, roomName);
            i.putExtra(MeshBackgroundService.EXTRA_MODE, mode);
            i.putExtra(MeshBackgroundService.EXTRA_NODE_ID, nodeId);
            i.putExtra(MeshBackgroundService.EXTRA_DISPLAY_NAME, displayName);
            i.putExtra(MeshBackgroundService.EXTRA_CAPS_JSON, capsJson);
            dispatchBgService(i);
            return true;
        }

        @JavascriptInterface
        public void stopPhoneCoordinator() {
            if (phoneCoordinator != null) phoneCoordinator.stop();
            Intent i = new Intent(context, MeshBackgroundService.class);
            i.setAction(MeshBackgroundService.ACTION_STOP_COORD);
            try { context.startService(i); } catch (Throwable ignored) {}
        }

        @JavascriptInterface
        public boolean isPhoneCoordinatorRunning() {
            return MeshBackgroundService.isCoordinatorRunningStatic()
                    || (phoneCoordinator != null && phoneCoordinator.isRunning());
        }

        @JavascriptInterface
        public void startMobileWorker(String coordinatorUrl, String nodeId) {
            runOnUiThread(new Runnable() {
                @Override
                public void run() {
                    ensureBatteryExemptionPrompted();
                }
            });
            Intent i = new Intent(context, MeshBackgroundService.class);
            i.setAction(MeshBackgroundService.ACTION_START_WORKER);
            i.putExtra(MeshBackgroundService.EXTRA_COORD_URL, coordinatorUrl);
            i.putExtra(MeshBackgroundService.EXTRA_NODE_ID, nodeId);
            i.putExtra(MeshBackgroundService.EXTRA_DISPLAY_NAME, Build.MODEL);
            dispatchBgService(i);
        }

        @JavascriptInterface
        public void stopMobileWorker() {
            stopMobileWorkerLoop();
            Intent i = new Intent(context, MeshBackgroundService.class);
            i.setAction(MeshBackgroundService.ACTION_STOP_WORKER);
            try { context.startService(i); } catch (Throwable ignored) {}
        }
    }
}
