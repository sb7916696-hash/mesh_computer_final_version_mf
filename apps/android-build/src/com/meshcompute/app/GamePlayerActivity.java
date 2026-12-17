package com.meshcompute.app;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.DialogInterface;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Rect;
import android.graphics.drawable.GradientDrawable;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.Gravity;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.EOFException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Fullscreen cloud-gaming player inside Mesh-Compute.
 *
 * Features PPSSPP-style neutral monochrome 16-button + dual-stick controls
 * dynamically mapped to the host game, profile switcher + per-button remapper,
 * hideable top menu bar, live video + WASAPI audio, and physical controller support.
 */
public class GamePlayerActivity extends Activity implements SurfaceHolder.Callback, GameControlsView.InputSink {

    private static final String TAG = "MeshGamePlayer";
    private static final int PACKET_VIDEO_JPEG = 1;
    private static final int PACKET_AUDIO_PCM16 = 2;

    private static final String[] REMAP_KEY_CHOICES = new String[]{
            "M", "ESC", "ENTER", "SPACE", "TAB", "SHIFT", "CTRL", "ALT", "BACKSPACE",
            "MOUSE_LEFT", "MOUSE_RIGHT", "WHEEL_UP", "WHEEL_DOWN",
            "W", "A", "S", "D", "Q", "E", "R", "F", "G", "H", "V", "C", "X", "Z",
            "T", "Y", "U", "I", "O", "P", "J", "K", "L", "B", "N",
            "1", "2", "3", "4", "5", "6", "7", "8", "9", "0",
            "UP", "DOWN", "LEFT", "RIGHT", "F1", "F2", "F3", "F4", "F5"
    };

    private boolean bgWindowEnabled = true;
    private boolean bgInputEnabled = true;

    private String hostUrl;
    private String gameId;
    private String gameName;
    private String nodeId;

    private SurfaceView surfaceView;
    private SurfaceHolder surfaceHolder;
    private volatile boolean surfaceReady = false;
    private GameControlsView controlsView;

    private LinearLayout topHud;
    private TextView showBarHandle;
    private TextView statusText;
    private Button mouseBtn;
    private Button muteBtn;

    private final List<String> profileIds = new ArrayList<>();
    private final List<String> profileLabels = new ArrayList<>();

    private final AtomicBoolean running = new AtomicBoolean(true);
    private final AtomicBoolean muted = new AtomicBoolean(false);
    private final LinkedBlockingQueue<String> inputQueue = new LinkedBlockingQueue<>(128);
    private final Handler uiHandler = new Handler(Looper.getMainLooper());

    private Thread mediaThread;
    private Thread inputThread;
    private AudioTrack audioTrack;
    private int currentSampleRate = 0;
    private int currentChannels = 0;

    private volatile int fpsCounter = 0;
    private long lastFpsTick = System.currentTimeMillis();
    private volatile String currentFpsLabel = "Connecting...";

    private final Paint bitmapPaint = new Paint(Paint.FILTER_BITMAP_FLAG);
    private final Rect srcRect = new Rect();
    private final Rect dstRect = new Rect();

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        hostUrl = getIntent().getStringExtra("hostUrl");
        gameId = getIntent().getStringExtra("gameId");
        gameName = getIntent().getStringExtra("gameName");
        nodeId = getIntent().getStringExtra("nodeId");
        String initialMode = getIntent().getStringExtra("mode");

        if (hostUrl == null || hostUrl.trim().isEmpty()) {
            finish();
            return;
        }
        hostUrl = hostUrl.replaceAll("/+$", "");
        if (gameId == null) gameId = "";
        if (gameName == null || gameName.trim().isEmpty()) gameName = "Cloud Game";
        if (nodeId == null) nodeId = "";

        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        enterImmersiveMode();

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);

        surfaceView = new SurfaceView(this);
        surfaceView.setLayoutParams(new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
        ));
        surfaceHolder = surfaceView.getHolder();
        surfaceHolder.addCallback(this);
        root.addView(surfaceView);

        controlsView = new GameControlsView(this, this);
        controlsView.setLayoutParams(new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
        ));
        if ("mouse".equalsIgnoreCase(initialMode)) {
            controlsView.setMouseMode(true);
        }
        root.addView(controlsView);

        topHud = buildTopHud();
        FrameLayout.LayoutParams hudLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT
        );
        hudLp.gravity = Gravity.TOP | Gravity.CENTER_HORIZONTAL;
        hudLp.topMargin = dp(6);
        root.addView(topHud, hudLp);

        // Tiny subtle peek pill shown only when the user hides the top menu
        showBarHandle = new TextView(this);
        showBarHandle.setText("•••");
        showBarHandle.setTextColor(Color.argb(180, 255, 255, 255));
        showBarHandle.setTextSize(11f);
        showBarHandle.setPadding(dp(12), dp(2), dp(12), dp(2));
        GradientDrawable handleBg = new GradientDrawable();
        handleBg.setColor(Color.argb(90, 15, 23, 42));
        handleBg.setCornerRadius(dp(10));
        showBarHandle.setBackground(handleBg);
        showBarHandle.setVisibility(View.GONE);
        showBarHandle.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                showBarHandle.setVisibility(View.GONE);
                topHud.setVisibility(View.VISIBLE);
                enterImmersiveMode();
            }
        });
        FrameLayout.LayoutParams handleLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT
        );
        handleLp.gravity = Gravity.TOP | Gravity.CENTER_HORIZONTAL;
        handleLp.topMargin = dp(3);
        root.addView(showBarHandle, handleLp);

        setContentView(root);

        loadGameBindings(null);
        startInputThread();
        startMediaThread();
    }

    private LinearLayout buildTopHud() {
        LinearLayout bar = new LinearLayout(this);
        bar.setOrientation(LinearLayout.HORIZONTAL);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        bar.setPadding(dp(8), dp(3), dp(8), dp(3));

        GradientDrawable bg = new GradientDrawable();
        bg.setColor(Color.argb(165, 18, 22, 30));
        bg.setCornerRadius(dp(16));
        bg.setStroke(dp(1), Color.argb(65, 255, 255, 255));
        bar.setBackground(bg);

        statusText = new TextView(this);
        statusText.setText(gameName + " · Connecting...");
        statusText.setTextColor(Color.argb(235, 255, 255, 255));
        statusText.setTextSize(11f);
        statusText.setPadding(dp(4), 0, dp(6), 0);
        bar.addView(statusText);

        Button mapBtn = makeHudButton("Map", new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                showControlMapperDialog();
            }
        });
        bar.addView(mapBtn);

        mouseBtn = makeHudButton(controlsView.isMouseMode() ? "Pad" : "Mouse", new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                boolean nextMouse = !controlsView.isMouseMode();
                controlsView.setMouseMode(nextMouse);
                mouseBtn.setText(nextMouse ? "Pad" : "Mouse");
            }
        });
        bar.addView(mouseBtn);

        Button kbBtn = makeHudButton("Keys", new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                showKeyboardInputDialog();
            }
        });
        bar.addView(kbBtn);

        muteBtn = makeHudButton("Sound", new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                boolean nowMuted = !muted.get();
                muted.set(nowMuted);
                muteBtn.setText(nowMuted ? "Muted" : "Sound");
            }
        });
        bar.addView(muteBtn);

        Button hideBtn = makeHudButton("Hide", new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                topHud.setVisibility(View.GONE);
                showBarHandle.setVisibility(View.VISIBLE);
                enterImmersiveMode();
            }
        });
        bar.addView(hideBtn);

        Button exitBtn = makeHudButton("Exit", new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                finish();
            }
        });
        bar.addView(exitBtn);

        return bar;
    }

    private Button makeHudButton(String text, View.OnClickListener listener) {
        Button b = new Button(this);
        b.setText(text);
        b.setAllCaps(false);
        b.setTextColor(Color.argb(235, 241, 245, 249));
        b.setTextSize(10.5f);
        b.setMinHeight(0);
        b.setMinimumHeight(0);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setPadding(dp(7), dp(3), dp(7), dp(3));
        GradientDrawable btnBg = new GradientDrawable();
        btnBg.setColor(Color.argb(70, 255, 255, 255));
        btnBg.setCornerRadius(dp(10));
        b.setBackground(btnBg);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
        );
        lp.leftMargin = dp(4);
        b.setLayoutParams(lp);
        b.setOnClickListener(listener);
        return b;
    }

    private void loadGameBindings(final String overrideProfile) {
        new Thread(new Runnable() {
            @Override
            public void run() {
                HttpURLConnection conn = null;
                try {
                    String q = "?game_id=" + URLEncoder.encode(gameId, "UTF-8");
                    if (overrideProfile != null && !overrideProfile.isEmpty()) {
                        q += "&profile=" + URLEncoder.encode(overrideProfile, "UTF-8");
                    }
                    conn = (HttpURLConnection) new URL(hostUrl + "/api/v1/stream/bindings" + q).openConnection();
                    conn.setConnectTimeout(3000);
                    conn.setReadTimeout(3000);
                    if (conn.getResponseCode() == 200) {
                        String body = readAllUtf8(conn.getInputStream());
                        final JSONObject obj = new JSONObject(body);
                        final JSONObject controls = obj.optJSONObject("controls");
                        final JSONArray profs = obj.optJSONArray("profiles");
                        uiHandler.post(new Runnable() {
                            @Override
                            public void run() {
                                if (controls != null) {
                                    controlsView.applyControlMap(controls);
                                }
                                if (profs != null) {
                                    profileIds.clear();
                                    profileLabels.clear();
                                    for (int i = 0; i < profs.length(); i++) {
                                        JSONObject p = profs.optJSONObject(i);
                                        if (p != null) {
                                            profileIds.add(p.optString("id"));
                                            profileLabels.add(p.optString("label"));
                                        }
                                    }
                                }
                            }
                        });
                    }
                } catch (Exception e) {
                    Log.w(TAG, "loadGameBindings failed: " + e.getMessage());
                } finally {
                    if (conn != null) conn.disconnect();
                }
            }
        }, "mesh-bindings-rx").start();
    }

    private void saveGameBindings(final JSONObject payload) {
        new Thread(new Runnable() {
            @Override
            public void run() {
                HttpURLConnection conn = null;
                try {
                    String q = "?node_id=" + URLEncoder.encode(nodeId, "UTF-8");
                    byte[] bytes = payload.toString().getBytes(StandardCharsets.UTF_8);
                    conn = (HttpURLConnection) new URL(hostUrl + "/api/v1/stream/bindings" + q).openConnection();
                    conn.setRequestMethod("POST");
                    conn.setDoOutput(true);
                    conn.setFixedLengthStreamingMode(bytes.length);
                    conn.setRequestProperty("Content-Type", "application/json");
                    OutputStream os = conn.getOutputStream();
                    os.write(bytes);
                    os.flush();
                    os.close();
                    if (conn.getResponseCode() == 200) {
                        String body = readAllUtf8(conn.getInputStream());
                        final JSONObject controls = new JSONObject(body).optJSONObject("controls");
                        uiHandler.post(new Runnable() {
                            @Override
                            public void run() {
                                if (controls != null) controlsView.applyControlMap(controls);
                            }
                        });
                    }
                } catch (Exception e) {
                    Log.w(TAG, "saveGameBindings failed: " + e.getMessage());
                } finally {
                    if (conn != null) conn.disconnect();
                }
            }
        }, "mesh-bindings-tx").start();
    }

    private void showControlMapperDialog() {
        String[] actions = new String[]{
                "Game Control Preset: " + controlsView.getProfileLabel(),
                "Button Key Settings (Per-Game, e.g. SEL=M, START=ESC)",
                bgInputEnabled
                        ? "Input Routing: Background Window (No Cursor Steal)"
                        : "Input Routing: Direct Focus (RawInput Games)",
                bgWindowEnabled
                        ? "Host Display: Background Hidden Capture"
                        : "Host Display: Normal Desktop Window",
                controlsView.isControlsVisible() ? "Hide On-Screen Controls" : "Show On-Screen Controls",
                "Reset to Auto-Detected Controls"
        };
        new AlertDialog.Builder(this)
                .setTitle("Game Control Settings · " + gameName)
                .setItems(actions, new DialogInterface.OnClickListener() {
                    @Override
                    public void onClick(DialogInterface dialog, int which) {
                        if (which == 0) {
                            showPresetPickerDialog();
                        } else if (which == 1) {
                            showButtonPickerDialog();
                        } else if (which == 2) {
                            bgInputEnabled = !bgInputEnabled;
                            enqueueEvent("{\"type\":\"set_mode\",\"background_input\":" + bgInputEnabled + "}");
                            Toast.makeText(GamePlayerActivity.this,
                                    bgInputEnabled ? "Background window input ON" : "Direct focus input ON",
                                    Toast.LENGTH_SHORT).show();
                            enterImmersiveMode();
                        } else if (which == 3) {
                            bgWindowEnabled = !bgWindowEnabled;
                            enqueueEvent("{\"type\":\"set_mode\",\"background_mode\":" + bgWindowEnabled + "}");
                            Toast.makeText(GamePlayerActivity.this,
                                    bgWindowEnabled ? "Host game kept hidden in background" : "Host game normal window",
                                    Toast.LENGTH_SHORT).show();
                            enterImmersiveMode();
                        } else if (which == 4) {
                            controlsView.setControlsVisible(!controlsView.isControlsVisible());
                            enterImmersiveMode();
                        } else if (which == 5) {
                            try {
                                JSONObject req = new JSONObject();
                                req.put("game_id", gameId);
                                req.put("reset", true);
                                saveGameBindings(req);
                            } catch (Exception ignored) {}
                            enterImmersiveMode();
                        }
                    }
                })
                .setOnCancelListener(new DialogInterface.OnCancelListener() {
                    @Override
                    public void onCancel(DialogInterface dialog) {
                        enterImmersiveMode();
                    }
                })
                .show();
    }

    private void showPresetPickerDialog() {
        if (profileLabels.isEmpty()) {
            loadGameBindings(null);
            return;
        }
        final String[] labels = profileLabels.toArray(new String[0]);
        new AlertDialog.Builder(this)
                .setTitle("Choose Game Control Profile")
                .setItems(labels, new DialogInterface.OnClickListener() {
                    @Override
                    public void onClick(DialogInterface dialog, int which) {
                        String pid = profileIds.get(which);
                        try {
                            JSONObject req = new JSONObject();
                            req.put("game_id", gameId);
                            req.put("profile_id", pid);
                            saveGameBindings(req);
                        } catch (Exception ignored) {}
                        enterImmersiveMode();
                    }
                })
                .show();
    }

    private void showButtonPickerDialog() {
        final List<GameControlsView.ButtonSlot> slots = controlsView.getButtonSlots();
        String[] items = new String[slots.size()];
        for (int i = 0; i < slots.size(); i++) {
            GameControlsView.ButtonSlot s = slots.get(i);
            items[i] = s.pspLabel + " (" + s.actionLabel + ")  →  " + s.binding;
        }
        new AlertDialog.Builder(this)
                .setTitle("Tap Button to Remap")
                .setItems(items, new DialogInterface.OnClickListener() {
                    @Override
                    public void onClick(DialogInterface dialog, int which) {
                        showKeyChoiceDialog(slots.get(which));
                    }
                })
                .show();
    }

    private void showKeyChoiceDialog(final GameControlsView.ButtonSlot slot) {
        new AlertDialog.Builder(this)
                .setTitle("Assign PC Key for " + slot.pspLabel)
                .setItems(REMAP_KEY_CHOICES, new DialogInterface.OnClickListener() {
                    @Override
                    public void onClick(DialogInterface dialog, int which) {
                        String chosen = REMAP_KEY_CHOICES[which];
                        slot.binding = chosen;
                        slot.actionLabel = chosen.replace("MOUSE_", "M-").replace("WHEEL_", "WHL-");
                        controlsView.invalidate();
                        try {
                            JSONObject req = new JSONObject();
                            req.put("game_id", gameId);
                            req.put("controls", controlsView.exportControlMap());
                            saveGameBindings(req);
                        } catch (Exception ignored) {}
                        enterImmersiveMode();
                    }
                })
                .show();
    }

    private void showKeyboardInputDialog() {
        final EditText input = new EditText(this);
        input.setHint("Type text to send to game...");
        new AlertDialog.Builder(this)
                .setTitle("Send Text to Game")
                .setView(input)
                .setPositiveButton("Send", new DialogInterface.OnClickListener() {
                    @Override
                    public void onClick(DialogInterface dialog, int which) {
                        String text = input.getText().toString();
                        if (!text.isEmpty()) {
                            enqueueEvent("{\"type\":\"text\",\"text\":" + jsonString(text) + "}");
                        }
                        enterImmersiveMode();
                    }
                })
                .setNegativeButton("Cancel", new DialogInterface.OnClickListener() {
                    @Override
                    public void onClick(DialogInterface dialog, int which) {
                        enterImmersiveMode();
                    }
                })
                .show();
    }

    private static String readAllUtf8(InputStream is) throws Exception {
        ByteArrayOutputStream bos = new ByteArrayOutputStream();
        byte[] buf = new byte[4096];
        int n;
        while ((n = is.read(buf)) != -1) {
            bos.write(buf, 0, n);
        }
        return bos.toString("UTF-8");
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private void enterImmersiveMode() {
        View decor = getWindow().getDecorView();
        decor.setSystemUiVisibility(
                View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                        | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                        | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                        | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                        | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        | View.SYSTEM_UI_FLAG_FULLSCREEN
        );
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            enterImmersiveMode();
        } else {
            controlsView.releaseActiveControls();
        }
    }

    @Override
    public void surfaceCreated(SurfaceHolder holder) {
        surfaceReady = true;
    }

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
        surfaceReady = true;
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        surfaceReady = false;
    }

    private void startMediaThread() {
        mediaThread = new Thread(new Runnable() {
            @Override
            public void run() {
                BitmapFactory.Options opts = new BitmapFactory.Options();
                opts.inPreferredConfig = Bitmap.Config.RGB_565;

                while (running.get()) {
                    HttpURLConnection conn = null;
                    try {
                        String encodedNode = URLEncoder.encode(nodeId, "UTF-8");
                        String streamUrl = hostUrl + "/api/v1/stream/media?w=1280&h=720&fps=30&q=62&audio=1&node_id=" + encodedNode;
                        conn = (HttpURLConnection) new URL(streamUrl).openConnection();
                        conn.setConnectTimeout(4000);
                        conn.setReadTimeout(6000);
                        conn.setRequestProperty("Accept", "application/octet-stream");
                        int code = conn.getResponseCode();
                        if (code != 200) {
                            updateHudStatus("HTTP " + code + " · Retrying...");
                            Thread.sleep(900);
                            continue;
                        }

                        InputStream rawIn = conn.getInputStream();
                        DataInputStream in = new DataInputStream(new BufferedInputStream(rawIn, 65536));
                        byte[] header = new byte[9];
                        byte[] payloadBuf = new byte[262144];

                        while (running.get()) {
                            in.readFully(header);
                            int kind = header[0] & 0xFF;
                            int len = (header[1] & 0xFF)
                                    | ((header[2] & 0xFF) << 8)
                                    | ((header[3] & 0xFF) << 16)
                                    | ((header[4] & 0xFF) << 24);
                            int p1 = (header[5] & 0xFF) | ((header[6] & 0xFF) << 8);
                            int p2 = (header[7] & 0xFF) | ((header[8] & 0xFF) << 8);

                            if (len < 0 || len > 8 * 1024 * 1024) {
                                break;
                            }
                            if (len > payloadBuf.length) {
                                payloadBuf = new byte[len];
                            }
                            if (len > 0) {
                                in.readFully(payloadBuf, 0, len);
                            }

                            if (kind == PACKET_VIDEO_JPEG) {
                                Bitmap bmp = BitmapFactory.decodeByteArray(payloadBuf, 0, len, opts);
                                if (bmp != null) {
                                    drawFrameToSurface(bmp);
                                    bmp.recycle();
                                    trackFps();
                                }
                            } else if (kind == PACKET_AUDIO_PCM16 && !muted.get()) {
                                int sampleRate = p1 * 10;
                                int channels = p2;
                                playAudioChunk(sampleRate, channels, payloadBuf, len);
                            }
                        }
                    } catch (EOFException eof) {
                        if (running.get()) updateHudStatus("Reconnecting...");
                    } catch (Exception e) {
                        if (running.get()) {
                            Log.w(TAG, "media stream error: " + e.getMessage());
                            updateHudStatus("Reconnecting...");
                            try { Thread.sleep(800); } catch (InterruptedException ignored) {}
                        }
                    } finally {
                        if (conn != null) conn.disconnect();
                    }
                }
            }
        }, "mesh-media-rx");
        mediaThread.start();
    }

    private void drawFrameToSurface(Bitmap bmp) {
        if (!surfaceReady) return;
        Canvas canvas = null;
        try {
            canvas = surfaceHolder.lockCanvas();
            if (canvas == null) return;
            int cw = canvas.getWidth();
            int ch = canvas.getHeight();
            int bw = bmp.getWidth();
            int bh = bmp.getHeight();
            if (cw <= 0 || ch <= 0 || bw <= 0 || bh <= 0) return;

            float scale = Math.min((float) cw / bw, (float) ch / bh);
            int dw = Math.round(bw * scale);
            int dh = Math.round(bh * scale);
            int left = (cw - dw) / 2;
            int top = (ch - dh) / 2;

            canvas.drawColor(Color.BLACK);
            srcRect.set(0, 0, bw, bh);
            dstRect.set(left, top, left + dw, top + dh);
            canvas.drawBitmap(bmp, srcRect, dstRect, bitmapPaint);
            controlsView.setVideoBounds(left, top, left + dw, top + dh);
        } catch (Exception ignored) {
        } finally {
            if (canvas != null) {
                try {
                    surfaceHolder.unlockCanvasAndPost(canvas);
                } catch (Exception ignored) {}
            }
        }
    }

    private void playAudioChunk(int sampleRate, int channels, byte[] data, int len) {
        if (sampleRate < 8000 || (channels != 1 && channels != 2) || len <= 0) return;
        if (audioTrack == null || currentSampleRate != sampleRate || currentChannels != channels) {
            releaseAudioTrack();
            int chMask = channels == 2 ? AudioFormat.CHANNEL_OUT_STEREO : AudioFormat.CHANNEL_OUT_MONO;
            int minBuf = AudioTrack.getMinBufferSize(sampleRate, chMask, AudioFormat.ENCODING_PCM_16BIT);
            if (minBuf <= 0) return;
            int bufSize = Math.max(minBuf, sampleRate * channels * 2 / 15);
            try {
                audioTrack = new AudioTrack.Builder()
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_GAME)
                                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                                .build())
                        .setAudioFormat(new AudioFormat.Builder()
                                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                                .setSampleRate(sampleRate)
                                .setChannelMask(chMask)
                                .build())
                        .setBufferSizeInBytes(bufSize)
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .build();
                audioTrack.play();
                currentSampleRate = sampleRate;
                currentChannels = channels;
            } catch (Exception e) {
                Log.w(TAG, "AudioTrack init failed: " + e.getMessage());
                audioTrack = null;
                return;
            }
        }
        try {
            audioTrack.write(data, 0, len);
        } catch (Exception ignored) {}
    }

    private void releaseAudioTrack() {
        if (audioTrack != null) {
            try {
                audioTrack.stop();
                audioTrack.release();
            } catch (Exception ignored) {}
            audioTrack = null;
        }
    }

    private void trackFps() {
        fpsCounter++;
        long now = System.currentTimeMillis();
        long elapsed = now - lastFpsTick;
        if (elapsed >= 1000) {
            int fps = Math.round(fpsCounter * 1000f / elapsed);
            fpsCounter = 0;
            lastFpsTick = now;
            updateHudStatus(fps + " FPS");
        }
    }

    private void updateHudStatus(final String label) {
        if (label.equals(currentFpsLabel)) return;
        currentFpsLabel = label;
        uiHandler.post(new Runnable() {
            @Override
            public void run() {
                if (statusText != null) {
                    statusText.setText(gameName + " · " + label);
                }
            }
        });
    }

    private void startInputThread() {
        inputThread = new Thread(new Runnable() {
            @Override
            public void run() {
                List<String> batch = new ArrayList<>(16);
                while (running.get() || !inputQueue.isEmpty()) {
                    try {
                        String first = inputQueue.poll(200, TimeUnit.MILLISECONDS);
                        if (first == null) continue;
                        batch.clear();
                        batch.add(first);
                        inputQueue.drainTo(batch, 24);
                        postInputBatch(batch);
                    } catch (InterruptedException ignored) {
                    }
                }
            }
        }, "mesh-input-tx");
        inputThread.start();
    }

    private void postInputBatch(List<String> events) {
        if (events.isEmpty()) return;
        HttpURLConnection conn = null;
        try {
            StringBuilder sb = new StringBuilder("{\"events\":[");
            for (int i = 0; i < events.size(); i++) {
                if (i > 0) sb.append(',');
                sb.append(events.get(i));
            }
            sb.append("]}");
            byte[] payload = sb.toString().getBytes(StandardCharsets.UTF_8);

            String encodedNode = URLEncoder.encode(nodeId, "UTF-8");
            URL url = new URL(hostUrl + "/api/v1/stream/input?node_id=" + encodedNode);
            conn = (HttpURLConnection) url.openConnection();
            conn.setRequestMethod("POST");
            conn.setConnectTimeout(1500);
            conn.setReadTimeout(1500);
            conn.setDoOutput(true);
            conn.setFixedLengthStreamingMode(payload.length);
            conn.setRequestProperty("Content-Type", "application/json");
            OutputStream os = conn.getOutputStream();
            os.write(payload);
            os.flush();
            os.close();
            conn.getResponseCode();
        } catch (Exception ignored) {
        } finally {
            if (conn != null) conn.disconnect();
        }
    }

    private void enqueueEvent(String json) {
        if (!inputQueue.offer(json)) {
            inputQueue.poll();
            inputQueue.offer(json);
        }
    }

    @Override
    public void sendKey(String code, boolean down) {
        enqueueEvent("{\"type\":\"key\",\"code\":" + jsonString(code) + ",\"down\":" + down + "}");
    }

    @Override
    public void sendMouseButton(String button, boolean down) {
        enqueueEvent("{\"type\":\"mouse_button\",\"button\":" + jsonString(button) + ",\"down\":" + down + "}");
    }

    @Override
    public void sendMouseMoveRel(int dx, int dy) {
        enqueueEvent("{\"type\":\"mouse_move_rel\",\"dx\":" + dx + ",\"dy\":" + dy + "}");
    }

    @Override
    public void sendMouseMoveAbs(float normX, float normY) {
        enqueueEvent("{\"type\":\"mouse_move_abs\",\"x\":" + normX + ",\"y\":" + normY + "}");
    }

    @Override
    public void releaseAll() {
        enqueueEvent("{\"type\":\"release_all\"}");
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        String mapped = mapAndroidKey(keyCode);
        if (mapped != null) {
            if (event.getRepeatCount() == 0) sendKey(mapped, true);
            return true;
        }
        return super.onKeyDown(keyCode, event);
    }

    @Override
    public boolean onKeyUp(int keyCode, KeyEvent event) {
        String mapped = mapAndroidKey(keyCode);
        if (mapped != null) {
            sendKey(mapped, false);
            return true;
        }
        return super.onKeyUp(keyCode, event);
    }

    @Override
    public boolean onGenericMotionEvent(MotionEvent event) {
        if ((event.getSource() & InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
                && event.getAction() == MotionEvent.ACTION_MOVE) {
            float lx = event.getAxisValue(MotionEvent.AXIS_X);
            float ly = event.getAxisValue(MotionEvent.AXIS_Y);
            sendKey("W", ly < -0.35f);
            sendKey("S", ly > 0.35f);
            sendKey("A", lx < -0.35f);
            sendKey("D", lx > 0.35f);

            float rx = event.getAxisValue(MotionEvent.AXIS_Z);
            float ry = event.getAxisValue(MotionEvent.AXIS_RZ);
            if (Math.abs(rx) > 0.15f || Math.abs(ry) > 0.15f) {
                sendMouseMoveRel(Math.round(rx * 18f), Math.round(ry * 14f));
            }
            return true;
        }
        return super.onGenericMotionEvent(event);
    }

    private String mapAndroidKey(int keyCode) {
        switch (keyCode) {
            case KeyEvent.KEYCODE_BUTTON_A:
            case KeyEvent.KEYCODE_SPACE:
                return "SPACE";
            case KeyEvent.KEYCODE_BUTTON_B:
            case KeyEvent.KEYCODE_C:
                return "C";
            case KeyEvent.KEYCODE_BUTTON_X:
            case KeyEvent.KEYCODE_R:
                return "R";
            case KeyEvent.KEYCODE_BUTTON_Y:
            case KeyEvent.KEYCODE_F:
                return "F";
            case KeyEvent.KEYCODE_BUTTON_L1:
                return "Q";
            case KeyEvent.KEYCODE_BUTTON_R1:
                return "E";
            case KeyEvent.KEYCODE_BUTTON_START:
                return "ESC";
            case KeyEvent.KEYCODE_BUTTON_SELECT:
                return "TAB";
            case KeyEvent.KEYCODE_DPAD_UP:
                return "UP";
            case KeyEvent.KEYCODE_DPAD_DOWN:
                return "DOWN";
            case KeyEvent.KEYCODE_DPAD_LEFT:
                return "LEFT";
            case KeyEvent.KEYCODE_DPAD_RIGHT:
                return "RIGHT";
            case KeyEvent.KEYCODE_W:
                return "W";
            case KeyEvent.KEYCODE_A:
                return "A";
            case KeyEvent.KEYCODE_S:
                return "S";
            case KeyEvent.KEYCODE_D:
                return "D";
            default:
                return null;
        }
    }

    private String jsonString(String s) {
        if (s == null) return "\"\"";
        return "\"" + s.replace("\\", "\\\\").replace("\"", "\\\"") + "\"";
    }

    @Override
    protected void onDestroy() {
        running.set(false);
        controlsView.releaseActiveControls();
        releaseAudioTrack();
        if (mediaThread != null) mediaThread.interrupt();
        if (inputThread != null) inputThread.interrupt();
        super.onDestroy();
    }
}
