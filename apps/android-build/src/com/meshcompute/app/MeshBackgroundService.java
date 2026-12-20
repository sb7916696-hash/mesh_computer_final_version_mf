package com.meshcompute.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.util.Log;

import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Keeps the Android worker heartbeat, task executor, and optional mobile room
 * coordinator alive continuously while the screen is off or the app is in the
 * background.
 */
public class MeshBackgroundService extends Service {
    private static final String TAG = "MeshBgService";
    private static final String CHANNEL_ID = "mesh_compute_bg";
    private static final int NOTIF_ID = 4042;

    static final String ACTION_START_WORKER = "com.meshcompute.app.START_WORKER";
    static final String ACTION_STOP_WORKER = "com.meshcompute.app.STOP_WORKER";
    static final String ACTION_START_COORD = "com.meshcompute.app.START_COORD";
    static final String ACTION_STOP_COORD = "com.meshcompute.app.STOP_COORD";

    static final String EXTRA_COORD_URL = "coord_url";
    static final String EXTRA_NODE_ID = "node_id";
    static final String EXTRA_DISPLAY_NAME = "display_name";
    static final String EXTRA_ROOM_NAME = "room_name";
    static final String EXTRA_MODE = "mode";
    static final String EXTRA_CAPS_JSON = "caps_json";

    private final AtomicBoolean workerRunning = new AtomicBoolean(false);
    private final AtomicBoolean heartbeatRunning = new AtomicBoolean(false);
    private final AtomicBoolean workerBusy = new AtomicBoolean(false);

    private volatile String activeCoordUrl = "";
    private volatile String activeNodeId = "";
    private volatile String activeDisplayName = Build.MODEL;
    private volatile boolean coordRunning = false;
    private volatile long lastEventSeq = -1L;

    private Thread workerThread;
    private Thread heartbeatThread;
    private MeshPhoneCoordinator phoneCoordinator;
    private PowerManager.WakeLock wakeLock;
    private WifiManager.WifiLock wifiLock;

    private static volatile boolean sWorkerActive = false;
    private static volatile boolean sCoordActive = false;
    private static volatile String sLocalLanIp = "127.0.0.1";

    static boolean isCoordinatorRunningStatic() {
        return sCoordActive;
    }

    static String getLocalLanIpStatic() {
        return sLocalLanIp;
    }

    static boolean isWorkerActiveStatic() {
        return sWorkerActive;
    }

    @Override
    public void onCreate() {
        super.onCreate();
        phoneCoordinator = new MeshPhoneCoordinator(getApplicationContext());
        sLocalLanIp = phoneCoordinator.getLocalLanIp();
        ensureChannel();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null) {
            if (workerRunning.get() || coordRunning) {
                promoteForeground("Mesh-Compute running in background");
            }
            return START_STICKY;
        }
        String action = intent.getAction();
        if (ACTION_START_WORKER.equals(action)) {
            String url = intent.getStringExtra(EXTRA_COORD_URL);
            String nid = intent.getStringExtra(EXTRA_NODE_ID);
            String dname = intent.getStringExtra(EXTRA_DISPLAY_NAME);
            if (dname != null && !dname.trim().isEmpty()) {
                activeDisplayName = dname.trim();
            }
            acquireLocks();
            promoteForeground("Connected as compute worker (" + (nid != null ? nid : "mobile") + ")");
            startWorkerLoops(url, nid);
            return START_STICKY;
        } else if (ACTION_STOP_WORKER.equals(action)) {
            stopWorkerLoops();
            maybeStopForeground();
            return START_NOT_STICKY;
        } else if (ACTION_START_COORD.equals(action)) {
            String room = intent.getStringExtra(EXTRA_ROOM_NAME);
            String mode = intent.getStringExtra(EXTRA_MODE);
            String nid = intent.getStringExtra(EXTRA_NODE_ID);
            String dname = intent.getStringExtra(EXTRA_DISPLAY_NAME);
            String capsJson = intent.getStringExtra(EXTRA_CAPS_JSON);
            if (dname != null && !dname.trim().isEmpty()) {
                activeDisplayName = dname.trim();
            }
            JSONObject caps = null;
            try {
                if (capsJson != null && !capsJson.isEmpty()) {
                    caps = new JSONObject(capsJson);
                } else {
                    caps = DeviceTelemetry.buildCapabilitiesJson(this, activeDisplayName, false);
                }
            } catch (Exception ignored) {}
            acquireLocks();
            promoteForeground("Hosting mesh room: " + (room != null ? room : "Mobile Room"));
            boolean ok = phoneCoordinator.start(room, mode, nid, activeDisplayName, caps);
            coordRunning = ok;
            sCoordActive = ok;
            sLocalLanIp = phoneCoordinator.getLocalLanIp();
            return START_STICKY;
        } else if (ACTION_STOP_COORD.equals(action)) {
            if (phoneCoordinator != null) {
                phoneCoordinator.stop();
            }
            coordRunning = false;
            sCoordActive = false;
            maybeStopForeground();
            return START_NOT_STICKY;
        }
        return START_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public void onDestroy() {
        stopWorkerLoops();
        if (phoneCoordinator != null) {
            phoneCoordinator.stop();
        }
        coordRunning = false;
        sCoordActive = false;
        releaseLocks();
        super.onDestroy();
    }

    private void ensureChannel() {
        if (Build.VERSION.SDK_INT >= 26) {
            NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm != null) {
                NotificationChannel ch = new NotificationChannel(
                        CHANNEL_ID,
                        "Mesh-Compute Background Worker",
                        NotificationManager.IMPORTANCE_LOW
                );
                ch.setDescription("Keeps mobile worker heartbeat and compute tasks active when screen is off");
                nm.createNotificationChannel(ch);
            }
        }
    }

    private void promoteForeground(String statusText) {
        try {
            ensureChannel();
            Intent openIntent = new Intent(this, MainActivity.class);
            openIntent.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
            int pFlags = PendingIntent.FLAG_UPDATE_CURRENT;
            if (Build.VERSION.SDK_INT >= 23) pFlags |= PendingIntent.FLAG_IMMUTABLE;
            PendingIntent pi = PendingIntent.getActivity(this, 4042, openIntent, pFlags);

            Notification.Builder b = Build.VERSION.SDK_INT >= 26
                    ? new Notification.Builder(this, CHANNEL_ID)
                    : new Notification.Builder(this);
            b.setSmallIcon(R.drawable.ic_launcher)
                    .setContentTitle("Mesh-Compute Active")
                    .setContentText(statusText)
                    .setOngoing(true)
                    .setContentIntent(pi);
            startForeground(NOTIF_ID, b.build());
        } catch (Throwable t) {
            Log.w(TAG, "promoteForeground error: " + t.getMessage());
        }
    }

    private void maybeStopForeground() {
        if (!workerRunning.get() && !coordRunning) {
            releaseLocks();
            try {
                if (Build.VERSION.SDK_INT >= 24) {
                    stopForeground(STOP_FOREGROUND_REMOVE);
                } else {
                    stopForeground(true);
                }
            } catch (Throwable ignored) {}
            stopSelf();
        } else if (coordRunning) {
            promoteForeground("Hosting mesh room in background");
        } else if (workerRunning.get()) {
            promoteForeground("Worker online (" + activeNodeId + ")");
        }
    }

    private synchronized void acquireLocks() {
        try {
            if (wakeLock == null) {
                PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
                if (pm != null) {
                    wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "MeshCompute:WorkerWakeLock");
                    wakeLock.setReferenceCounted(false);
                }
            }
            if (wakeLock != null && !wakeLock.isHeld()) {
                wakeLock.acquire();
            }
        } catch (Throwable t) {
            Log.w(TAG, "WakeLock failed: " + t.getMessage());
        }
        try {
            if (wifiLock == null) {
                WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
                if (wm != null) {
                    @SuppressWarnings("deprecation")
                    int mode = Build.VERSION.SDK_INT >= 29
                            ? WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                            : WifiManager.WIFI_MODE_FULL_HIGH_PERF;
                    wifiLock = wm.createWifiLock(mode, "MeshCompute:WifiLock");
                    wifiLock.setReferenceCounted(false);
                }
            }
            if (wifiLock != null && !wifiLock.isHeld()) {
                wifiLock.acquire();
            }
        } catch (Throwable t) {
            Log.w(TAG, "WifiLock failed: " + t.getMessage());
        }
    }

    private synchronized void releaseLocks() {
        try {
            if (wakeLock != null && wakeLock.isHeld()) wakeLock.release();
        } catch (Throwable ignored) {}
        try {
            if (wifiLock != null && wifiLock.isHeld()) wifiLock.release();
        } catch (Throwable ignored) {}
    }

    private synchronized void startWorkerLoops(String coordUrl, String nodeId) {
        if (coordUrl == null || coordUrl.trim().isEmpty() || nodeId == null || nodeId.trim().isEmpty()) {
            return;
        }
        final String base = coordUrl.trim().replaceAll("/+$", "");
        if (workerRunning.get() && base.equals(activeCoordUrl) && nodeId.equals(activeNodeId)) {
            return;
        }
        stopWorkerLoops();
        activeCoordUrl = base;
        activeNodeId = nodeId;
        workerRunning.set(true);
        heartbeatRunning.set(true);
        sWorkerActive = true;

        heartbeatThread = new Thread(() -> {
            while (heartbeatRunning.get()) {
                try {
                    JSONObject hb = new JSONObject();
                    hb.put("node_id", activeNodeId);
                    hb.put("rtt_ms", 2.0);
                    hb.put("capabilities", DeviceTelemetry.buildCapabilitiesJson(
                            getApplicationContext(), activeDisplayName, workerBusy.get()));
                    String resp = httpPostJson(activeCoordUrl + "/api/v1/worker/heartbeat", hb.toString());
                    if (resp != null) {
                        JSONObject rj = new JSONObject(resp);
                        if (!rj.optBoolean("ok", true) && "unknown".equalsIgnoreCase(rj.optString("cluster_status"))) {
                            // Re-register quietly if the coordinator cleared ephemeral node leases while LAN slept
                            JSONObject reg = new JSONObject();
                            reg.put("node_id", activeNodeId);
                            reg.put("display_name", activeDisplayName);
                            reg.put("capabilities", DeviceTelemetry.buildCapabilitiesJson(
                                    getApplicationContext(), activeDisplayName, workerBusy.get()));
                            httpPostJson(activeCoordUrl + "/api/v1/worker/register", reg.toString());
                        }
                    }
                    try { Thread.sleep(5000); } catch (InterruptedException ignored) { break; }
                    checkStreamSummaryNotification(activeCoordUrl);
                    checkTaskEventsNotification(activeCoordUrl, activeNodeId);
                } catch (InterruptedException ie) {
                    break;
                } catch (Throwable t) {
                    try { Thread.sleep(5000); } catch (InterruptedException ignored) { break; }
                }
            }
        }, "mesh-bg-heartbeat");
        heartbeatThread.start();

        workerThread = new Thread(() -> {
            while (workerRunning.get()) {
                try {
                    String nextResp = httpPostJson(activeCoordUrl + "/api/v1/worker/next",
                            "{\"node_id\":\"" + escapeJson(activeNodeId) + "\"}");
                    if (nextResp != null) {
                        JSONObject obj = new JSONObject(nextResp);
                        JSONObject task = obj.optJSONObject("task");
                        if (task != null) {
                            workerBusy.set(true);
                            try {
                                executeAndReportTask(activeCoordUrl, activeNodeId, task);
                            } finally {
                                workerBusy.set(false);
                            }
                            continue;
                        }
                    }
                    Thread.sleep(900);
                } catch (InterruptedException ie) {
                    break;
                } catch (Throwable t) {
                    workerBusy.set(false);
                    try { Thread.sleep(1500); } catch (InterruptedException ignored) { break; }
                }
            }
        }, "mesh-bg-worker");
        workerThread.start();
    }

    private synchronized void stopWorkerLoops() {
        workerRunning.set(false);
        heartbeatRunning.set(false);
        workerBusy.set(false);
        sWorkerActive = false;
        if (heartbeatThread != null) {
            heartbeatThread.interrupt();
            heartbeatThread = null;
        }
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
                result.put("stdout", cmd.substring(5).trim());
            } else {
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
                    for (int j = i * i; j <= limit; j += i) composite[j] = true;
                }
            }
        }
        return count;
    }

    private double runMatrixMultiply(int n) {
        double[] a = new double[n * n];
        double[] b = new double[n * n];
        for (int i = 0; i < n * n; i++) {
            a[i] = ((i % 97) + 1) * 0.01;
            b[i] = ((i % 89) + 1) * 0.02;
        }
        double sum = 0.0;
        for (int r = 0; r < n; r++) {
            for (int c = 0; c < n; c++) {
                double acc = 0.0;
                for (int k = 0; k < n; k++) acc += a[r * n + k] * b[k * n + c];
                sum += acc;
            }
        }
        return sum;
    }

    private String runSha256Rounds(String seed, int rounds) {
        try {
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            byte[] data = seed.getBytes(StandardCharsets.UTF_8);
            for (int i = 0; i < rounds; i++) data = md.digest(data);
            StringBuilder hex = new StringBuilder();
            for (int i = 0; i < 8 && i < data.length; i++) {
                hex.append(String.format("%02x", data[i]));
            }
            return hex.toString();
        } catch (Exception e) {
            return "err";
        }
    }

    private void checkStreamSummaryNotification(String base) {
        try {
            String raw = httpGetJson(base + "/api/v1/stream/summary");
            if (raw == null || raw.isEmpty()) return;
            JSONObject sum = new JSONObject(raw);
            JSONObject sess = sum.optJSONObject("session");
            String state = sess != null ? sess.optString("state", "") : "";
            boolean isLive = "active".equalsIgnoreCase(state) || "game_only".equalsIgnoreCase(state);
            int gameCount = sum.optInt("game_count", 0);
            int rev = sum.optInt("revision", 0);

            if (isLive && sess != null) {
                String sid = sess.optString("session_id", "");
                String gid = sess.optString("game_id", "");
                String gname = sess.optString("game_name", "Game");
                if (MeshNotifications.shouldNotify("live:" + sid)) {
                    MeshNotifications.notifyGameStream(
                            getApplicationContext(),
                            gname + " is live on host",
                            "Tap to play directly on your phone",
                            gid
                    );
                }
                return;
            }
            if (gameCount > 0) {
                org.json.JSONArray games = sum.optJSONArray("games");
                JSONObject first = (games != null && games.length() > 0) ? games.optJSONObject(0) : null;
                String gname = first != null ? first.optString("name", "") : "";
                String gid = first != null ? first.optString("id", "") : "";
                if (MeshNotifications.shouldNotify("games:" + rev + ":" + gameCount)) {
                    String title = (gameCount == 1 && !gname.isEmpty())
                            ? "Game detected on host: " + gname
                            : gameCount + " games ready to stream on host";
                    MeshNotifications.notifyGameStream(
                            getApplicationContext(),
                            title,
                            "Open Stream tab and tap Play to launch on your phone",
                            gid
                    );
                }
            } else {
                MeshNotifications.resetDedupe();
            }
        } catch (Throwable ignored) {}
    }

    private void checkTaskEventsNotification(String base, String nid) {
        try {
            long since = Math.max(0L, lastEventSeq);
            String url = base + "/api/v1/events?since=" + since
                    + (nid != null && !nid.isEmpty() ? "&node_id=" + java.net.URLEncoder.encode(nid, "UTF-8") : "");
            String raw = httpGetJson(url);
            if (raw == null || raw.isEmpty()) return;
            JSONObject obj = new JSONObject(raw);
            long latest = obj.optLong("latest", lastEventSeq);
            if (lastEventSeq < 0) {
                // First sample sets the baseline so joining does not replay stale task alerts.
                lastEventSeq = Math.max(0L, latest);
                return;
            }
            org.json.JSONArray events = obj.optJSONArray("events");
            if (events != null) {
                for (int i = 0; i < events.length(); i++) {
                    JSONObject ev = events.optJSONObject(i);
                    if (ev == null) continue;
                    String kind = ev.optString("kind", "");
                    if ("task.assigned".equals(kind) || "task.completed".equals(kind) || "task.failed".equals(kind)) {
                        MeshNotifications.notifyTaskEvent(
                                getApplicationContext(),
                                ev.optString("title", "Mesh Offload"),
                                ev.optString("detail", ""),
                                ev.optString("task_id", "")
                        );
                    }
                }
            }
            if (latest > lastEventSeq) {
                lastEventSeq = latest;
            }
        } catch (Throwable ignored) {}
    }

    private static String httpGetJson(String endpoint) throws Exception {
        HttpURLConnection conn = (HttpURLConnection) new URL(endpoint).openConnection();
        conn.setRequestMethod("GET");
        conn.setConnectTimeout(3000);
        conn.setReadTimeout(3500);
        int code = conn.getResponseCode();
        InputStream is = (code >= 200 && code < 300) ? conn.getInputStream() : conn.getErrorStream();
        if (is == null) return null;
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        byte[] buf = new byte[4096];
        int n;
        while ((n = is.read(buf)) > 0) baos.write(buf, 0, n);
        is.close();
        return new String(baos.toByteArray(), StandardCharsets.UTF_8);
    }

    private static String httpPostJson(String endpoint, String body) throws Exception {
        HttpURLConnection conn = (HttpURLConnection) new URL(endpoint).openConnection();
        conn.setRequestMethod("POST");
        conn.setConnectTimeout(3500);
        conn.setReadTimeout(4500);
        conn.setDoOutput(true);
        conn.setRequestProperty("Content-Type", "application/json");
        try (OutputStream os = conn.getOutputStream()) {
            os.write(body.getBytes(StandardCharsets.UTF_8));
        }
        int code = conn.getResponseCode();
        InputStream is = (code >= 200 && code < 300) ? conn.getInputStream() : conn.getErrorStream();
        if (is == null) return null;
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        byte[] buf = new byte[4096];
        int n;
        while ((n = is.read(buf)) > 0) baos.write(buf, 0, n);
        is.close();
        return new String(baos.toByteArray(), StandardCharsets.UTF_8);
    }

    private static String escapeJson(String s) {
        return s.replace("\\", "\\\\").replace("\"", "\\\"");
    }
}
