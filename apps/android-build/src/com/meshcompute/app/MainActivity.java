package com.meshcompute.app;

import android.app.Activity;
import android.app.ActivityManager;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.res.AssetManager;
import android.graphics.Color;
import android.net.Uri;
import android.os.BatteryManager;
import android.os.Build;
import android.os.Bundle;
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

import java.io.IOException;
import java.io.InputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.SocketTimeoutException;
import java.util.HashMap;
import java.util.LinkedHashSet;
import java.util.Map;
import java.util.Set;

public class MainActivity extends Activity {

    private static final String TAG = "MeshCompute-App";
    private WebView webView;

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

        webView = new WebView(this);
        webView.setLayoutParams(new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT
        ));

        // Background color matching the light theme (#F5F7FB)
        webView.setBackgroundColor(Color.parseColor("#F5F7FB"));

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
        settings.setLoadWithOverviewMode(true);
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
        setContentView(webView);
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
            return null;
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

    @Override
    protected void onDestroy() {
        if (webView != null) {
            webView.destroy();
        }
        super.onDestroy();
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

        /**
         * Find Mesh-Compute hosts on this Wi-Fi without an IP address.
         *
         * The phone cannot cheaply sweep a subnet, and asking the user for the
         * host's address defeats the point of a 6-digit code. The coordinator
         * already answers "MESH_DISCOVER" broadcasts on UDP 50000 with its own
         * control endpoint, so the phone only has to listen.
         *
         * Returns a JSON array of endpoint strings, e.g.
         * ["http://192.168.1.5:8080"]. Empty when nothing answered.
         */
        @JavascriptInterface
        public String discoverRoomEndpoints() {
            Set<String> endpoints = new LinkedHashSet<>();
            DatagramSocket socket = null;
            try {
                socket = new DatagramSocket();
                socket.setBroadcast(true);
                socket.setSoTimeout(300);
                byte[] probe = "MESH_DISCOVER".getBytes("UTF-8");
                // Global broadcast, then the subnet broadcast: some access points
                // drop 255.255.255.255 but forward the directed address.
                sendProbe(socket, probe, "255.255.255.255");
                String directed = subnetBroadcast();
                if (directed != null) sendProbe(socket, probe, directed);

                long deadline = System.currentTimeMillis() + 1600;
                byte[] buf = new byte[2048];
                while (System.currentTimeMillis() < deadline) {
                    try {
                        DatagramPacket reply = new DatagramPacket(buf, buf.length);
                        socket.receive(reply);
                        String body = new String(reply.getData(), 0, reply.getLength(), "UTF-8").trim();
                        String endpoint = jsonStringField(body, "control_endpoint");
                        if (endpoint == null || endpoint.isEmpty()) {
                            endpoint = "http://" + reply.getAddress().getHostAddress() + ":8080";
                        }
                        endpoints.add(endpoint.replaceAll("/+$", ""));
                    } catch (SocketTimeoutException ignored) {
                        // keep listening until the deadline
                    }
                }
            } catch (Exception e) {
                Log.w(TAG, "discovery failed: " + e.getMessage());
            } finally {
                if (socket != null) socket.close();
            }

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
    }
}
