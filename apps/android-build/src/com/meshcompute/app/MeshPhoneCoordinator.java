package com.meshcompute.app;

import android.content.Context;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URLDecoder;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Enumeration;
import java.util.Iterator;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Random;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Lightweight embedded Mesh-Compute coordinator running on Android (TCP 8080 + UDP 50000).
 *
 * Lets a phone create its own room just like a laptop: other phones or laptops
 * discover it on LAN, join with the 6-digit code, exchange heartbeats, submit
 * tasks, run scheduled/offloaded work across devices, and inspect outputs.
 */
public class MeshPhoneCoordinator {

    private static final String TAG = "MeshPhoneCoord";
    public static final int HTTP_PORT = 8080;
    public static final int DISCOVERY_PORT = 50000;

    private final Context context;
    private final AtomicBoolean running = new AtomicBoolean(false);
    private ServerSocket serverSocket;
    private DatagramSocket discoverySocket;
    private ExecutorService pool;

    private String clusterId = "";
    private String roomName = "Mobile Room";
    private String networkMode = "MULTIPLE";
    private String localNodeId = "";
    private String pairingCode = "";
    private long pairingExpiresAt = 0;
    private long createdAtMs = 0;

    private final Map<String, JSONObject> nodes = new ConcurrentHashMap<>();
    private final List<JSONObject> tasks = new CopyOnWriteArrayList<>();
    private final AtomicLong fenceSeq = new AtomicLong(1);
    private final Random random = new Random();

    public MeshPhoneCoordinator(Context context) {
        this.context = context.getApplicationContext();
    }

    public boolean isRunning() {
        return running.get();
    }

    public synchronized boolean start(String room, String mode, String hostNodeId, String hostDisplayName, JSONObject hostCaps) {
        stop();
        try {
            this.clusterId = "cluster-" + UUID.randomUUID().toString().replace("-", "").substring(0, 16);
            this.roomName = (room == null || room.trim().isEmpty()) ? "Mobile Room" : room.trim();
            this.networkMode = "SINGLE".equalsIgnoreCase(mode) ? "SINGLE" : "MULTIPLE";
            this.localNodeId = (hostNodeId == null || hostNodeId.trim().isEmpty())
                    ? "node-mobile-" + UUID.randomUUID().toString().substring(0, 8)
                    : hostNodeId.trim();
            this.createdAtMs = System.currentTimeMillis();
            this.nodes.clear();
            this.tasks.clear();
            rotatePairingCode();

            registerLocalHostNode(hostDisplayName, hostCaps);

            serverSocket = new ServerSocket(HTTP_PORT);
            serverSocket.setReuseAddress(true);
            running.set(true);
            pool = Executors.newCachedThreadPool();

            pool.execute(new Runnable() {
                @Override
                public void run() {
                    acceptLoop();
                }
            });
            pool.execute(new Runnable() {
                @Override
                public void run() {
                    discoveryLoop();
                }
            });

            Log.i(TAG, "Phone coordinator started on port " + HTTP_PORT + " room=" + roomName + " code=" + pairingCode);
            return true;
        } catch (Exception e) {
            Log.e(TAG, "Failed to start phone coordinator: " + e.getMessage());
            stop();
            return false;
        }
    }

    public synchronized void stop() {
        running.set(false);
        if (serverSocket != null) {
            try { serverSocket.close(); } catch (Exception ignored) {}
            serverSocket = null;
        }
        if (discoverySocket != null) {
            try { discoverySocket.close(); } catch (Exception ignored) {}
            discoverySocket = null;
        }
        if (pool != null) {
            pool.shutdownNow();
            pool = null;
        }
        nodes.clear();
        tasks.clear();
    }

    private void rotatePairingCode() {
        pairingCode = String.format(Locale.US, "%06d", random.nextInt(1_000_000));
        pairingExpiresAt = System.currentTimeMillis() + 15 * 60 * 1000L;
    }

    private void registerLocalHostNode(String displayName, JSONObject caps) {
        try {
            long now = System.currentTimeMillis();
            JSONObject n = new JSONObject();
            n.put("node_id", localNodeId);
            n.put("display_name", (displayName == null || displayName.isEmpty()) ? (Build.MANUFACTURER + " " + Build.MODEL) : displayName);
            n.put("role", "COORDINATOR");
            n.put("status", "online");
            n.put("trust_state", "trusted");
            n.put("os_name", "Android");
            n.put("os_version", "Android " + Build.VERSION.RELEASE + " (API " + Build.VERSION.SDK_INT + ")");
            n.put("architecture", "aarch64");
            n.put("hostname", Build.MODEL);
            n.put("cpu_model", Build.MANUFACTURER + " " + Build.MODEL);
            n.put("cpu_cores", Runtime.getRuntime().availableProcessors());
            n.put("cpu_utilization", 0.0);
            long availMem = caps != null && caps.has("memory") ? caps.getJSONObject("memory").optLong("available_bytes", 0) : 0;
            long totalMem = caps != null && caps.has("memory") ? caps.getJSONObject("memory").optLong("total_bytes", 0) : 0;
            n.put("memory_total_bytes", totalMem);
            n.put("memory_available_bytes", availMem);
            n.put("gpu_model", "");
            n.put("vram_total_bytes", 0);
            n.put("storage_available_bytes", 0);
            JSONArray runtimes = new JSONArray();
            runtimes.put("native");
            runtimes.put("compute");
            runtimes.put("v8");
            runtimes.put("webview");
            n.put("runtimes", runtimes);
            n.put("queue_depth", 0);
            n.put("rtt_ms", 0.0);
            n.put("last_seen_ms", now);
            n.put("registered_at_ms", now);
            nodes.put(localNodeId, n);
        } catch (Exception ignored) {}
    }

    private void acceptLoop() {
        while (running.get() && serverSocket != null && !serverSocket.isClosed()) {
            try {
                final Socket sock = serverSocket.accept();
                if (pool != null) {
                    pool.execute(new Runnable() {
                        @Override
                        public void run() {
                            handleClient(sock);
                        }
                    });
                }
            } catch (Exception e) {
                if (running.get()) Log.w(TAG, "accept error: " + e.getMessage());
            }
        }
    }

    private void discoveryLoop() {
        try {
            discoverySocket = new DatagramSocket(DISCOVERY_PORT);
            discoverySocket.setBroadcast(true);
            byte[] buf = new byte[1024];
            while (running.get() && discoverySocket != null && !discoverySocket.isClosed()) {
                DatagramPacket pkt = new DatagramPacket(buf, buf.length);
                discoverySocket.receive(pkt);
                String msg = new String(pkt.getData(), 0, pkt.getLength(), StandardCharsets.UTF_8).trim();
                if (msg.startsWith("MESH_DISCOVER")) {
                    String ip = getLocalLanIp();
                    JSONObject reply = new JSONObject();
                    reply.put("cluster_id", clusterId);
                    reply.put("room_name", roomName);
                    reply.put("control_endpoint", "http://" + ip + ":" + HTTP_PORT);
                    reply.put("network_mode", networkMode);
                    byte[] out = reply.toString().getBytes(StandardCharsets.UTF_8);
                    discoverySocket.send(new DatagramPacket(out, out.length, pkt.getAddress(), pkt.getPort()));
                }
            }
        } catch (Exception e) {
            if (running.get()) Log.w(TAG, "discovery loop ended: " + e.getMessage());
        }
    }

    private void handleClient(Socket sock) {
        try {
            sock.setSoTimeout(5000);
            InputStream in = new BufferedInputStream(sock.getInputStream());
            String requestLine = readLine(in);
            if (requestLine == null || requestLine.isEmpty()) {
                sock.close();
                return;
            }
            String[] parts = requestLine.split(" ");
            if (parts.length < 2) {
                sock.close();
                return;
            }
            String method = parts[0].toUpperCase(Locale.US);
            String fullTarget = parts[1];
            int contentLength = 0;
            String line;
            while ((line = readLine(in)) != null && !line.isEmpty()) {
                int colon = line.indexOf(':');
                if (colon > 0) {
                    String name = line.substring(0, colon).trim().toLowerCase(Locale.US);
                    if ("content-length".equals(name)) {
                        try { contentLength = Integer.parseInt(line.substring(colon + 1).trim()); } catch (Exception ignored) {}
                    }
                }
            }
            byte[] bodyBytes = new byte[Math.max(0, Math.min(contentLength, 2 * 1024 * 1024))];
            int off = 0;
            while (off < bodyBytes.length) {
                int r = in.read(bodyBytes, off, bodyBytes.length - off);
                if (r < 0) break;
                off += r;
            }
            String body = new String(bodyBytes, 0, off, StandardCharsets.UTF_8);

            if ("OPTIONS".equals(method)) {
                writeResponse(sock.getOutputStream(), 204, "");
                sock.close();
                return;
            }

            String path = fullTarget;
            String query = "";
            int qIdx = fullTarget.indexOf('?');
            if (qIdx >= 0) {
                path = fullTarget.substring(0, qIdx);
                query = fullTarget.substring(qIdx + 1);
            }

            Response res = route(method, path, query, body);
            writeResponse(sock.getOutputStream(), res.status, res.json);
            sock.close();
        } catch (Exception e) {
            try { sock.close(); } catch (Exception ignored) {}
        }
    }

    private static class Response {
        final int status;
        final String json;
        Response(int status, String json) { this.status = status; this.json = json; }
    }

    private Response route(String method, String path, String query, String body) {
        try {
            refreshNodeLiveness();

            if ("/health".equals(path)) {
                return new Response(200, "{\"status\":\"ok\"}");
            }
            if ("/api/v1/cluster".equals(path)) {
                return new Response(200, clusterJson().toString());
            }
            if ("/api/v1/network/session".equals(path) || "/api/v1/cluster/session".equals(path)) {
                JSONObject res = new JSONObject();
                res.put("cluster", clusterJson());
                res.put("role", "ADMIN");
                res.put("local_node_id", localNodeId);
                res.put("is_admin", true);
                res.put("network_mode", networkMode);
                JSONObject pc = new JSONObject();
                pc.put("code", pairingCode);
                pc.put("expires_at_ms", pairingExpiresAt);
                pc.put("attempts_remaining", 5);
                res.put("pairing_code", pc);
                return new Response(200, res.toString());
            }
            if ("/api/v1/network/endpoints".equals(path)) {
                JSONArray ips = new JSONArray();
                ips.put(getLocalLanIp());
                JSONObject res = new JSONObject();
                res.put("status", "ok");
                res.put("ips", ips);
                res.put("port", HTTP_PORT);
                return new Response(200, res.toString());
            }
            if ("/api/v1/pairing".equals(path) && "POST".equals(method)) {
                rotatePairingCode();
                JSONObject pc = new JSONObject();
                pc.put("code", pairingCode);
                pc.put("expires_at_ms", pairingExpiresAt);
                pc.put("attempts_remaining", 5);
                return new Response(200, pc.toString());
            }
            if ("/api/v1/pairing/verify".equals(path) && "POST".equals(method)) {
                JSONObject req = body.isEmpty() ? new JSONObject() : new JSONObject(body);
                boolean ok = pairingCode.equals(req.optString("code", "").trim());
                return new Response(200, "{\"accepted\":" + ok + "}");
            }
            if (("/api/v1/network/join".equals(path) || "/api/v1/cluster/join".equals(path)) && "POST".equals(method)) {
                JSONObject req = new JSONObject(body);
                String code = req.optString("code", "").trim();
                if (!pairingCode.equals(code)) {
                    return new Response(403, "{\"error\":\"invalid pairing code\"}");
                }
                String nid = req.optString("node_id", "").trim();
                if (nid.isEmpty()) nid = "node-" + UUID.randomUUID().toString().substring(0, 8);
                String dname = req.optString("display_name", "Device");
                JSONObject caps = req.optJSONObject("capabilities");
                upsertJoinedNode(nid, dname, caps);

                JSONObject res = new JSONObject();
                res.put("accepted", true);
                res.put("cluster", clusterJson());
                res.put("node_id", nid);
                res.put("role", "WORKER");
                res.put("lease_duration_ms", 20000);
                return new Response(200, res.toString());
            }
            if ("/api/v1/nodes".equals(path)) {
                JSONArray arr = new JSONArray();
                for (JSONObject n : nodes.values()) arr.put(n);
                return new Response(200, arr.toString());
            }
            if ("/api/v1/worker/heartbeat".equals(path) && "POST".equals(method)) {
                JSONObject req = new JSONObject(body);
                String nid = req.optString("node_id", "");
                JSONObject existing = nodes.get(nid);
                if (existing != null) {
                    existing.put("last_seen_ms", System.currentTimeMillis());
                    existing.put("status", "online");
                    existing.put("rtt_ms", req.optDouble("rtt_ms", 2.0));
                    JSONObject caps = req.optJSONObject("capabilities");
                    if (caps != null) updateNodeCaps(existing, caps);
                }
                JSONObject res = new JSONObject();
                res.put("ok", true);
                res.put("server_time_ms", System.currentTimeMillis());
                res.put("lease_duration_ms", 20000);
                return new Response(200, res.toString());
            }
            if ("/api/v1/tasks".equals(path) && "GET".equals(method)) {
                JSONArray arr = new JSONArray();
                for (JSONObject t : tasks) arr.put(t);
                return new Response(200, arr.toString());
            }
            if ("/api/v1/tasks".equals(path) && "POST".equals(method)) {
                JSONObject req = new JSONObject(body);
                JSONObject task = createTask(req);
                JSONObject res = new JSONObject();
                res.put("task_id", task.getString("task_id"));
                res.put("status", task.getString("state"));
                res.put("assigned_node_id", task.opt("assigned_node_id"));
                return new Response(200, res.toString());
            }
            if ("/api/v1/tasks/batch".equals(path) && "POST".equals(method)) {
                JSONObject req = new JSONObject(body);
                JSONArray shards = req.optJSONArray("shards");
                JSONArray created = new JSONArray();
                if (shards != null) {
                    for (int i = 0; i < shards.length(); i++) {
                        JSONObject item = new JSONObject(req.toString());
                        item.put("name", req.optString("name", "Batch") + " [" + (i + 1) + "]");
                        JSONObject p = req.optJSONObject("payload") != null ? new JSONObject(req.optJSONObject("payload").toString()) : new JSONObject();
                        JSONObject sObj = shards.optJSONObject(i);
                        if (sObj != null) {
                            Iterator<String> keys = sObj.keys();
                            while (keys.hasNext()) {
                                String k = keys.next();
                                p.put(k, sObj.get(k));
                            }
                        }
                        item.put("payload", p);
                        JSONObject t = createTask(item);
                        created.put(t.getString("task_id"));
                    }
                }
                JSONObject res = new JSONObject();
                res.put("task_ids", created);
                return new Response(200, res.toString());
            }
            if ("/api/v1/worker/next".equals(path) && "POST".equals(method)) {
                JSONObject req = new JSONObject(body);
                String nid = req.optString("node_id", "");
                JSONObject claimed = claimNextTask(nid);
                JSONObject res = new JSONObject();
                res.put("task", claimed != null ? claimed : JSONObject.NULL);
                return new Response(200, res.toString());
            }
            if ("/api/v1/worker/progress".equals(path) && "POST".equals(method)) {
                JSONObject req = new JSONObject(body);
                String tid = req.optString("task_id", "");
                double prog = req.optDouble("progress", 0.0);
                for (JSONObject t : tasks) {
                    if (tid.equals(t.optString("task_id"))) {
                        t.put("progress", prog);
                        break;
                    }
                }
                return new Response(200, "{\"ok\":true}");
            }
            if ("/api/v1/worker/complete".equals(path) && "POST".equals(method)) {
                JSONObject req = new JSONObject(body);
                boolean ok = completeTask(req);
                return new Response(200, "{\"ok\":" + ok + "}");
            }
            if (path.startsWith("/api/v1/tasks/") && path.endsWith("/cancel") && "POST".equals(method)) {
                String tid = path.substring("/api/v1/tasks/".length(), path.length() - "/cancel".length());
                for (JSONObject t : tasks) {
                    if (tid.equals(t.optString("task_id"))) {
                        t.put("state", "CANCELLED");
                        t.put("completed_at_ms", System.currentTimeMillis());
                        break;
                    }
                }
                return new Response(200, "{\"cancelled\":true}");
            }
            if ("/api/v1/stream/summary".equals(path)) {
                return new Response(200, "{\"revision\":1,\"game_count\":0,\"games\":[],\"session\":null,\"ready\":false}");
            }
            if ("/api/v1/stream/library".equals(path)) {
                return new Response(200, "{\"games\":[],\"revision\":1}");
            }
            if ("/api/v1/stream/session".equals(path)) {
                return new Response(200, "{\"session\":null}");
            }
            if ("/api/v1/stream/probe".equals(path)) {
                JSONObject p = new JSONObject();
                p.put("host_name", Build.MODEL);
                p.put("os", "Android");
                p.put("address", getLocalLanIp() + ":8080");
                p.put("lan_ips", new JSONArray(Collections.singletonList(getLocalLanIp())));
                p.put("sunshine_installed", false);
                p.put("sunshine_running", false);
                p.put("ffmpeg", false);
                p.put("gpu_model", "");
                p.put("encoders", new JSONArray());
                p.put("codec", "mesh-stream");
                p.put("ready", false);
                p.put("can_host", false);
                p.put("player_platforms", new JSONArray(Collections.singletonList("Android (Mesh-Compute app)")));
                p.put("blockers", new JSONArray(Collections.singletonList("A phone room can schedule compute tasks across phones and laptops; connect a desktop host to stream PC games.")));
                p.put("notes", new JSONArray());
                return new Response(200, p.toString());
            }
            if (("/api/v1/network/reset".equals(path) || "/api/v1/network/room".equals(path))) {
                rotatePairingCode();
                tasks.clear();
                return new Response(200, "{\"reset\":true}");
            }
            return new Response(404, "{\"error\":\"not found\"}");
        } catch (Exception e) {
            return new Response(400, "{\"error\":\"" + e.getMessage() + "\"}");
        }
    }

    private void upsertJoinedNode(String nid, String dname, JSONObject caps) throws Exception {
        long now = System.currentTimeMillis();
        JSONObject n = new JSONObject();
        n.put("node_id", nid);
        n.put("display_name", dname);
        n.put("role", "WORKER");
        n.put("status", "online");
        n.put("trust_state", "trusted");
        n.put("os_name", "Android");
        n.put("os_version", "");
        n.put("architecture", "aarch64");
        n.put("hostname", dname);
        n.put("cpu_model", dname);
        n.put("cpu_cores", 4);
        n.put("cpu_utilization", 0.0);
        n.put("memory_total_bytes", 0);
        n.put("memory_available_bytes", 0);
        n.put("gpu_model", "");
        n.put("vram_total_bytes", 0);
        n.put("storage_available_bytes", 0);
        n.put("runtimes", new JSONArray(Collections.singletonList("native")));
        n.put("queue_depth", 0);
        n.put("rtt_ms", 2.0);
        n.put("last_seen_ms", now);
        n.put("registered_at_ms", now);
        if (caps != null) updateNodeCaps(n, caps);
        nodes.put(nid, n);
    }

    private void updateNodeCaps(JSONObject n, JSONObject caps) {
        try {
            JSONObject plat = caps.optJSONObject("platform");
            if (plat != null) {
                n.put("os_name", plat.optString("os_name", n.optString("os_name")));
                n.put("os_version", plat.optString("os_version", ""));
                n.put("architecture", plat.optString("architecture", "aarch64"));
                n.put("hostname", plat.optString("hostname", n.optString("hostname")));
            }
            JSONObject cpu = caps.optJSONObject("cpu");
            if (cpu != null) {
                n.put("cpu_model", cpu.optString("model", n.optString("cpu_model")));
                int cores = cpu.optInt("logical_cores", cpu.optInt("physical_cores", 0));
                if (cores > 0) n.put("cpu_cores", cores);
                n.put("cpu_utilization", cpu.optDouble("utilization_percent", 0.0));
            }
            JSONObject mem = caps.optJSONObject("memory");
            if (mem != null) {
                n.put("memory_total_bytes", mem.optLong("total_bytes", 0));
                n.put("memory_available_bytes", mem.optLong("available_bytes", 0));
            }
            JSONArray rt = caps.optJSONArray("runtimes");
            if (rt != null && rt.length() > 0) n.put("runtimes", rt);
        } catch (Exception ignored) {}
    }

    private JSONObject createTask(JSONObject req) throws Exception {
        long now = System.currentTimeMillis();
        String tid = "task-" + UUID.randomUUID().toString().substring(0, 12);
        String name = req.optString("name", "Mobile Compute Task");
        String workload = req.optString("workload_type", "compute");
        String submittedBy = req.optString("submitted_by", localNodeId);
        JSONObject payload = req.optJSONObject("payload");
        if (payload == null) payload = new JSONObject();

        // Pick best online worker (prefer non-origin peer if available and online)
        String bestId = pickBestWorker(submittedBy);
        String bestName = bestId != null && nodes.containsKey(bestId) ? nodes.get(bestId).optString("display_name") : null;

        JSONObject t = new JSONObject();
        t.put("task_id", tid);
        t.put("name", name);
        t.put("workload_type", workload);
        t.put("state", bestId != null ? "ASSIGNED" : "PENDING");
        t.put("priority", 5);
        t.put("progress", 0.0);
        t.put("created_at_ms", now);
        t.put("started_at_ms", JSONObject.NULL);
        t.put("completed_at_ms", JSONObject.NULL);
        t.put("assigned_node_id", bestId != null ? bestId : JSONObject.NULL);
        t.put("assigned_node_name", bestName != null ? bestName : JSONObject.NULL);
        t.put("submitted_by", submittedBy);
        t.put("submitted_by_name", nodes.containsKey(submittedBy) ? nodes.get(submittedBy).optString("display_name") : submittedBy);
        t.put("origin_node_id", submittedBy);
        t.put("mechanism", bestId != null && !bestId.equals(submittedBy) ? "remote_single" : "local");
        t.put("plan_reason", bestId != null && !bestId.equals(submittedBy)
                ? "Offloaded by mobile scheduler to peer with highest available capacity"
                : "Scheduled on local mobile host");
        t.put("payload", payload);
        t.put("result", JSONObject.NULL);
        t.put("error", JSONObject.NULL);
        t.put("attempts", 0);
        t.put("fencing_token", fenceSeq.getAndIncrement());
        t.put("restore_state", "none");
        t.put("input_transfer_state", "none");
        t.put("output_transfer_state", "none");
        t.put("input_bytes", payload.toString().length());
        t.put("output_bytes", 0);
        t.put("output_paths", new JSONArray());
        tasks.add(t);
        return t;
    }

    private String pickBestWorker(String originId) {
        String bestPeer = null;
        double bestPeerScore = -1.0;
        String localFallback = null;
        for (JSONObject n : nodes.values()) {
            if (!"online".equalsIgnoreCase(n.optString("status"))) continue;
            String nid = n.optString("node_id");
            double cores = Math.max(1, n.optInt("cpu_cores", 1));
            double memGb = n.optLong("memory_available_bytes", 512L * 1024 * 1024) / (1024.0 * 1024.0 * 1024.0);
            double q = n.optInt("queue_depth", 0);
            double score = (cores * 2.0 + memGb * 3.0) / (1.0 + q);
            if (!nid.equals(originId)) {
                if (score > bestPeerScore) {
                    bestPeerScore = score;
                    bestPeer = nid;
                }
            } else {
                localFallback = nid;
            }
        }
        return bestPeer != null ? bestPeer : localFallback;
    }

    private synchronized JSONObject claimNextTask(String nid) throws Exception {
        for (JSONObject t : tasks) {
            String state = t.optString("state");
            String assigned = t.optString("assigned_node_id", "");
            if ("PENDING".equals(state) || ("ASSIGNED".equals(state) && nid.equals(assigned))) {
                t.put("state", "RUNNING");
                t.put("started_at_ms", System.currentTimeMillis());
                t.put("assigned_node_id", nid);
                if (nodes.containsKey(nid)) {
                    t.put("assigned_node_name", nodes.get(nid).optString("display_name"));
                }
                t.put("attempts", t.optInt("attempts", 0) + 1);
                long token = fenceSeq.getAndIncrement();
                t.put("fencing_token", token);

                JSONObject assign = new JSONObject();
                assign.put("task_id", t.getString("task_id"));
                assign.put("name", t.getString("name"));
                assign.put("workload_type", t.getString("workload_type"));
                assign.put("payload", t.getJSONObject("payload"));
                assign.put("fencing_token", token);
                return assign;
            }
        }
        return null;
    }

    private synchronized boolean completeTask(JSONObject req) throws Exception {
        String tid = req.optString("task_id", "");
        String nid = req.optString("node_id", "");
        boolean success = req.optBoolean("success", true);
        for (JSONObject t : tasks) {
            if (tid.equals(t.optString("task_id"))) {
                t.put("state", success ? "COMPLETED" : "FAILED");
                t.put("progress", 1.0);
                t.put("completed_at_ms", System.currentTimeMillis());
                t.put("assigned_node_id", nid);
                if (nodes.containsKey(nid)) {
                    t.put("assigned_node_name", nodes.get(nid).optString("display_name"));
                }
                Object resObj = req.opt("result");
                t.put("result", resObj != null ? resObj : JSONObject.NULL);
                t.put("output_bytes", resObj != null ? resObj.toString().length() : 0);
                t.put("error", req.opt("error"));
                return true;
            }
        }
        return false;
    }

    private void refreshNodeLiveness() {
        long now = System.currentTimeMillis();
        for (JSONObject n : nodes.values()) {
            String nid = n.optString("node_id");
            if (nid.equals(localNodeId)) {
                try { n.put("last_seen_ms", now); n.put("status", "online"); } catch (Exception ignored) {}
                continue;
            }
            long last = n.optLong("last_seen_ms", now);
            try {
                n.put("status", (now - last > 25000) ? "offline" : "online");
            } catch (Exception ignored) {}
        }
    }

    private JSONObject clusterJson() throws Exception {
        int online = 0;
        for (JSONObject n : nodes.values()) {
            if ("online".equalsIgnoreCase(n.optString("status"))) online++;
        }
        JSONObject c = new JSONObject();
        c.put("cluster_id", clusterId);
        c.put("room_name", roomName);
        c.put("coordinator_node_id", localNodeId);
        c.put("governance", "MASTER_SLAVE");
        c.put("network_mode", networkMode);
        c.put("protocol_version", 1);
        c.put("status", "running");
        c.put("created_at_ms", createdAtMs);
        c.put("version", "0.1.0");
        c.put("node_count", nodes.size());
        c.put("online_nodes", online);
        c.put("task_count", tasks.size());
        return c;
    }

    public String getLocalLanIp() {
        try {
            WifiManager wm = (WifiManager) context.getSystemService(Context.WIFI_SERVICE);
            if (wm != null) {
                int ip = wm.getConnectionInfo().getIpAddress();
                if (ip != 0) {
                    return (ip & 0xFF) + "." + ((ip >> 8) & 0xFF) + "." + ((ip >> 16) & 0xFF) + "." + ((ip >> 24) & 0xFF);
                }
            }
            Enumeration<NetworkInterface> ifaces = NetworkInterface.getNetworkInterfaces();
            while (ifaces.hasMoreElements()) {
                NetworkInterface ni = ifaces.nextElement();
                if (!ni.isUp() || ni.isLoopback()) continue;
                Enumeration<InetAddress> addrs = ni.getInetAddresses();
                while (addrs.hasMoreElements()) {
                    InetAddress addr = addrs.nextElement();
                    if (addr instanceof Inet4Address && !addr.isLoopbackAddress()) {
                        return addr.getHostAddress();
                    }
                }
            }
        } catch (Exception ignored) {}
        return "127.0.0.1";
    }

    private static String readLine(InputStream in) throws Exception {
        ByteArrayOutputStream bos = new ByteArrayOutputStream();
        int prev = -1;
        int cur;
        while ((cur = in.read()) != -1) {
            if (cur == '\n') {
                byte[] bytes = bos.toByteArray();
                int len = bytes.length;
                if (len > 0 && bytes[len - 1] == '\r') len--;
                return new String(bytes, 0, len, StandardCharsets.UTF_8);
            }
            bos.write(cur);
            prev = cur;
        }
        return bos.size() == 0 && prev == -1 ? null : bos.toString("UTF-8");
    }

    private static void writeResponse(OutputStream os, int status, String json) throws Exception {
        byte[] body = json.getBytes(StandardCharsets.UTF_8);
        String reason = status == 200 ? "OK" : status == 204 ? "No Content" : status == 403 ? "Forbidden" : status == 404 ? "Not Found" : "Bad Request";
        String hdr = "HTTP/1.1 " + status + " " + reason + "\r\n"
                + "Content-Type: application/json\r\n"
                + "Access-Control-Allow-Origin: *\r\n"
                + "Access-Control-Allow-Methods: GET, POST, DELETE, OPTIONS\r\n"
                + "Access-Control-Allow-Headers: *\r\n"
                + "Content-Length: " + body.length + "\r\n"
                + "Connection: close\r\n\r\n";
        os.write(hdr.getBytes(StandardCharsets.US_ASCII));
        if (body.length > 0) os.write(body);
        os.flush();
    }
}
