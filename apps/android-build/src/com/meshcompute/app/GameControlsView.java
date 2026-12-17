package com.meshcompute.app;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.RectF;
import android.util.SparseArray;
import android.view.MotionEvent;
import android.view.View;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * PPSSPP-style neutral monochrome multi-touch overlay for cloud-streamed PC games.
 *
 * Displays the complete 16-button + dual-stick PPSSPP layout in medium-sized
 * translucent neutral gray/white controls, dynamically bound to the active
 * game's profile from `/api/v1/stream/bindings`.
 */
public class GameControlsView extends View {

    public interface InputSink {
        void sendKey(String code, boolean down);
        void sendMouseButton(String button, boolean down);
        void sendMouseMoveRel(int dx, int dy);
        void sendMouseMoveAbs(float normX, float normY);
        void releaseAll();
    }

    public static class ButtonSlot {
        public final String id;
        public final String pspLabel;
        public String actionLabel;
        public String binding;
        public boolean allowDragAim;
        final float normX;
        final float normY;
        final float normW; // >0 for pill/rect buttons, 0 for circles
        final float normH;
        final float normR; // radius fraction of screen height for circular face buttons
        boolean pressed;
        int pointerId = -1;

        ButtonSlot(String id, String pspLabel, String actionLabel, String binding, boolean allowDragAim,
                   float normX, float normY, float normW, float normH, float normR) {
            this.id = id;
            this.pspLabel = pspLabel;
            this.actionLabel = actionLabel;
            this.binding = binding;
            this.allowDragAim = allowDragAim;
            this.normX = normX;
            this.normY = normY;
            this.normW = normW;
            this.normH = normH;
            this.normR = normR;
        }
    }

    private final InputSink sink;
    private boolean mouseMode = false;
    private boolean controlsVisible = true;
    private String profileId = "tps_survival_action";
    private String profileLabel = "Action TPS (RE6 / Dead Space)";
    private String rightStickMode = "mouse_look";
    private String stickUp = "W", stickDown = "S", stickLeft = "A", stickRight = "D", stickSprint = "SHIFT";
    private JSONObject rawControlMap;

    private final RectF videoBounds = new RectF(0, 0, 1, 1);
    private final List<ButtonSlot> buttons = new ArrayList<>();
    private final Map<String, Boolean> keyStates = new HashMap<>();
    private final SparseArray<float[]> activePointers = new SparseArray<>();

    // Left virtual analog stick
    private int movePointerId = -1;
    private float moveOriginX, moveOriginY;
    private float moveCurX, moveCurY;

    // Right look / camera drag
    private int lookPointerId = -1;
    private float lookLastX, lookLastY;

    // Direct touch mouse mode
    private int mousePointerId = -1;
    private float mouseDownX, mouseDownY;
    private long mouseDownTime;
    private boolean mouseDragging;

    private final Paint fillPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint strokePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint mainTextPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint subTextPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final RectF tmpRect = new RectF();

    public GameControlsView(Context context, InputSink sink) {
        super(context);
        this.sink = sink;

        strokePaint.setStyle(Paint.Style.STROKE);
        strokePaint.setStrokeWidth(2.2f);

        mainTextPaint.setColor(Color.argb(235, 255, 255, 255));
        mainTextPaint.setTextAlign(Paint.Align.CENTER);
        mainTextPaint.setFakeBoldText(true);

        subTextPaint.setColor(Color.argb(180, 226, 232, 240));
        subTextPaint.setTextAlign(Paint.Align.CENTER);

        initDefaultSlots();
    }

    private void initDefaultSlots() {
        buttons.clear();
        // Top shoulder & trigger pills (medium size, neutral monochrome)
        buttons.add(new ButtonSlot("l2", "L2", "Aim", "MOUSE_RIGHT", true, 0.075f, 0.115f, 0.085f, 0.072f, 0f));
        buttons.add(new ButtonSlot("l1", "L1", "Q-Shot", "Q", false, 0.175f, 0.115f, 0.085f, 0.072f, 0f));
        buttons.add(new ButtonSlot("r1", "R1", "Action", "E", false, 0.825f, 0.115f, 0.085f, 0.072f, 0f));
        buttons.add(new ButtonSlot("r2", "R2", "Shoot", "MOUSE_LEFT", true, 0.925f, 0.115f, 0.085f, 0.072f, 0f));

        // Left D-Pad (medium 4-way cross)
        buttons.add(new ButtonSlot("dpad_up", "▲", "Wpn-", "WHEEL_UP", false, 0.120f, 0.345f, 0.052f, 0.082f, 0f));
        buttons.add(new ButtonSlot("dpad_down", "▼", "Wpn+", "WHEEL_DOWN", false, 0.120f, 0.515f, 0.052f, 0.082f, 0f));
        buttons.add(new ButtonSlot("dpad_left", "◀", "Heal", "H", false, 0.068f, 0.430f, 0.058f, 0.078f, 0f));
        buttons.add(new ButtonSlot("dpad_right", "▶", "Item", "G", false, 0.172f, 0.430f, 0.058f, 0.078f, 0f));

        // Stick clicks & center menu pills
        buttons.add(new ButtonSlot("l3", "L3", "Sprint", "SHIFT", false, 0.275f, 0.895f, 0.068f, 0.062f, 0f));
        buttons.add(new ButtonSlot("r3", "R3", "Zoom", "V", false, 0.725f, 0.895f, 0.068f, 0.062f, 0f));
        buttons.add(new ButtonSlot("btn_select", "SEL", "Bag", "TAB", false, 0.435f, 0.905f, 0.075f, 0.058f, 0f));
        buttons.add(new ButtonSlot("btn_start", "START", "Pause", "ESC", false, 0.565f, 0.905f, 0.075f, 0.058f, 0f));

        // Classic PPSSPP 4-button diamond on bottom-right (medium circles)
        buttons.add(new ButtonSlot("btn_y", "△", "Use", "F", false, 0.865f, 0.545f, 0f, 0f, 0.062f));
        buttons.add(new ButtonSlot("btn_x", "□", "Reload", "R", false, 0.790f, 0.675f, 0f, 0f, 0.062f));
        buttons.add(new ButtonSlot("btn_b", "○", "Crouch", "C", false, 0.940f, 0.675f, 0f, 0f, 0.062f));
        buttons.add(new ButtonSlot("btn_a", "✕", "Dash", "SPACE", false, 0.865f, 0.805f, 0f, 0f, 0.062f));
    }

    public void applyControlMap(JSONObject map) {
        if (map == null) return;
        rawControlMap = map;
        profileId = map.optString("profile_id", profileId);
        profileLabel = map.optString("profile_label", profileLabel);
        rightStickMode = map.optString("right_stick_mode", "mouse_look");

        JSONObject stick = map.optJSONObject("left_stick");
        if (stick != null) {
            stickUp = stick.optString("up", "W");
            stickDown = stick.optString("down", "S");
            stickLeft = stick.optString("left", "A");
            stickRight = stick.optString("right", "D");
            stickSprint = stick.optString("sprint", "SHIFT");
        }

        JSONArray arr = map.optJSONArray("buttons");
        if (arr != null) {
            for (int i = 0; i < arr.length(); i++) {
                JSONObject item = arr.optJSONObject(i);
                if (item == null) continue;
                String id = item.optString("id");
                for (ButtonSlot slot : buttons) {
                    if (slot.id.equals(id)) {
                        slot.actionLabel = item.optString("action_label", slot.actionLabel);
                        slot.binding = item.optString("binding", slot.binding);
                        slot.allowDragAim = item.optBoolean("allow_drag_aim", slot.allowDragAim);
                        break;
                    }
                }
            }
        }
        invalidate();
    }

    public JSONObject exportControlMap() {
        try {
            JSONObject obj = rawControlMap != null ? new JSONObject(rawControlMap.toString()) : new JSONObject();
            obj.put("profile_id", profileId);
            obj.put("profile_label", profileLabel);
            obj.put("right_stick_mode", rightStickMode);
            JSONObject stick = new JSONObject();
            stick.put("up", stickUp);
            stick.put("down", stickDown);
            stick.put("left", stickLeft);
            stick.put("right", stickRight);
            stick.put("sprint", stickSprint);
            obj.put("left_stick", stick);
            JSONArray arr = new JSONArray();
            for (ButtonSlot s : buttons) {
                JSONObject b = new JSONObject();
                b.put("id", s.id);
                b.put("psp_label", s.pspLabel);
                b.put("action_label", s.actionLabel);
                b.put("binding", s.binding);
                b.put("allow_drag_aim", s.allowDragAim);
                arr.put(b);
            }
            obj.put("buttons", arr);
            return obj;
        } catch (Exception e) {
            return new JSONObject();
        }
    }

    public List<ButtonSlot> getButtonSlots() {
        return buttons;
    }

    public String getProfileLabel() {
        return profileLabel;
    }

    public String getProfileId() {
        return profileId;
    }

    public void setMouseMode(boolean enabled) {
        releaseActiveControls();
        this.mouseMode = enabled;
        invalidate();
    }

    public boolean isMouseMode() {
        return mouseMode;
    }

    public void setControlsVisible(boolean visible) {
        this.controlsVisible = visible;
        invalidate();
    }

    public boolean isControlsVisible() {
        return controlsVisible;
    }

    public void setVideoBounds(float left, float top, float right, float bottom) {
        videoBounds.set(left, top, right, bottom);
    }

    public void releaseActiveControls() {
        movePointerId = -1;
        lookPointerId = -1;
        mousePointerId = -1;
        for (ButtonSlot b : buttons) {
            b.pressed = false;
            b.pointerId = -1;
        }
        keyStates.clear();
        activePointers.clear();
        sink.releaseAll();
        invalidate();
    }

    @Override
    protected void onDraw(Canvas canvas) {
        super.onDraw(canvas);
        if (!controlsVisible || mouseMode) {
            return;
        }
        int w = getWidth();
        int h = getHeight();
        if (w <= 0 || h <= 0) return;

        // Medium-sized PPSSPP neutral monochrome left analog stick
        float baseRadius = h * 0.112f;
        float defaultCx = w * 0.135f;
        float defaultCy = h * 0.770f;
        float cx = movePointerId != -1 ? moveOriginX : defaultCx;
        float cy = movePointerId != -1 ? moveOriginY : defaultCy;

        fillPaint.setColor(Color.argb(34, 255, 255, 255));
        canvas.drawCircle(cx, cy, baseRadius, fillPaint);
        strokePaint.setColor(Color.argb(115, 255, 255, 255));
        canvas.drawCircle(cx, cy, baseRadius, strokePaint);

        float kx = cx;
        float ky = cy;
        if (movePointerId != -1) {
            float dx = moveCurX - cx;
            float dy = moveCurY - cy;
            float dist = (float) Math.hypot(dx, dy);
            if (dist > baseRadius) {
                dx = dx / dist * baseRadius;
                dy = dy / dist * baseRadius;
            }
            kx = cx + dx;
            ky = cy + dy;
        }
        fillPaint.setColor(movePointerId != -1 ? Color.argb(130, 255, 255, 255) : Color.argb(75, 255, 255, 255));
        canvas.drawCircle(kx, ky, baseRadius * 0.42f, fillPaint);

        // Draw all 16 neutral monochrome PPSSPP buttons
        for (ButtonSlot btn : buttons) {
            float bx = btn.normX * w;
            float by = btn.normY * h;
            fillPaint.setColor(btn.pressed ? Color.argb(128, 255, 255, 255) : Color.argb(42, 255, 255, 255));
            strokePaint.setColor(btn.pressed ? Color.argb(235, 255, 255, 255) : Color.argb(120, 255, 255, 255));

            if (btn.normR > 0f) {
                float r = btn.normR * h;
                canvas.drawCircle(bx, by, r, fillPaint);
                canvas.drawCircle(bx, by, r, strokePaint);

                mainTextPaint.setTextSize(Math.max(20f, r * 0.46f));
                canvas.drawText(btn.pspLabel, bx, by + r * 0.08f, mainTextPaint);
                if (btn.actionLabel != null && !btn.actionLabel.isEmpty()) {
                    subTextPaint.setTextSize(Math.max(13f, r * 0.25f));
                    canvas.drawText(btn.actionLabel, bx, by + r * 0.56f, subTextPaint);
                }
            } else {
                float bw = btn.normW * w;
                float bh = btn.normH * h;
                tmpRect.set(bx - bw * 0.5f, by - bh * 0.5f, bx + bw * 0.5f, by + bh * 0.5f);
                float corner = Math.min(bw, bh) * 0.28f;
                canvas.drawRoundRect(tmpRect, corner, corner, fillPaint);
                canvas.drawRoundRect(tmpRect, corner, corner, strokePaint);

                mainTextPaint.setTextSize(Math.max(16f, bh * 0.34f));
                boolean hasSub = btn.actionLabel != null && !btn.actionLabel.isEmpty();
                float mainY = hasSub ? by - bh * 0.02f : by + bh * 0.12f;
                canvas.drawText(btn.pspLabel, bx, mainY, mainTextPaint);
                if (hasSub) {
                    subTextPaint.setTextSize(Math.max(11f, bh * 0.23f));
                    canvas.drawText(btn.actionLabel, bx, by + bh * 0.30f, subTextPaint);
                }
            }
        }
    }

    @Override
    public boolean onTouchEvent(MotionEvent event) {
        int w = getWidth();
        int h = getHeight();
        if (w <= 0 || h <= 0) return true;

        int action = event.getActionMasked();
        int idx = event.getActionIndex();
        int pointerId = event.getPointerId(idx);

        if (mouseMode) {
            return handleMouseTouch(event, action, idx, pointerId);
        }

        switch (action) {
            case MotionEvent.ACTION_DOWN:
            case MotionEvent.ACTION_POINTER_DOWN: {
                float x = event.getX(idx);
                float y = event.getY(idx);
                activePointers.put(pointerId, new float[]{x, y});

                ButtonSlot hit = findHitButton(x, y, w, h);
                if (hit != null && hit.pointerId == -1) {
                    hit.pointerId = pointerId;
                    hit.pressed = true;
                    triggerButton(hit, true);
                    invalidate();
                    return true;
                }

                // Bottom-left zone activates the floating analog stick
                if (movePointerId == -1 && x < w * 0.36f && y > h * 0.58f) {
                    movePointerId = pointerId;
                    float maxR = h * 0.112f;
                    moveOriginX = Math.max(maxR + 8f, Math.min(w * 0.28f, x));
                    moveOriginY = Math.max(h * 0.62f, Math.min(h - maxR - 8f, y));
                    moveCurX = x;
                    moveCurY = y;
                    updateStickKeys();
                    invalidate();
                    return true;
                }

                // Open area controls right-stick camera look (or arrow keys for 2D/fighting)
                if (lookPointerId == -1) {
                    lookPointerId = pointerId;
                    lookLastX = x;
                    lookLastY = y;
                }
                return true;
            }

            case MotionEvent.ACTION_MOVE: {
                int count = event.getPointerCount();
                boolean needDraw = false;
                for (int i = 0; i < count; i++) {
                    int pid = event.getPointerId(i);
                    float x = event.getX(i);
                    float y = event.getY(i);

                    if (pid == movePointerId) {
                        moveCurX = x;
                        moveCurY = y;
                        updateStickKeys();
                        needDraw = true;
                    } else if (pid == lookPointerId) {
                        float dx = x - lookLastX;
                        float dy = y - lookLastY;
                        lookLastX = x;
                        lookLastY = y;
                        if ("mouse_look".equals(rightStickMode)) {
                            int mx = Math.round(dx * 1.85f);
                            int my = Math.round(dy * 1.85f);
                            if (mx != 0 || my != 0) {
                                sink.sendMouseMoveRel(mx, my);
                            }
                        } else if ("mouse_abs".equals(rightStickMode)) {
                            moveCursorToScreenPos(x, y);
                        }
                    } else {
                        // Allow subtle aiming while holding Fire / Aim triggers (R2 / L2)
                        float[] prev = activePointers.get(pid);
                        if (prev != null) {
                            for (ButtonSlot b : buttons) {
                                if (b.pointerId == pid && b.allowDragAim && "mouse_look".equals(rightStickMode)) {
                                    int mx = Math.round((x - prev[0]) * 1.65f);
                                    int my = Math.round((y - prev[1]) * 1.65f);
                                    if (mx != 0 || my != 0) {
                                        sink.sendMouseMoveRel(mx, my);
                                    }
                                    break;
                                }
                            }
                            prev[0] = x;
                            prev[1] = y;
                        }
                    }
                }
                if (needDraw) invalidate();
                return true;
            }

            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_POINTER_UP:
            case MotionEvent.ACTION_CANCEL: {
                activePointers.remove(pointerId);
                if (pointerId == movePointerId) {
                    movePointerId = -1;
                    clearStickKeys();
                    invalidate();
                } else if (pointerId == lookPointerId) {
                    lookPointerId = -1;
                } else {
                    for (ButtonSlot b : buttons) {
                        if (b.pointerId == pointerId) {
                            b.pointerId = -1;
                            b.pressed = false;
                            triggerButton(b, false);
                            invalidate();
                            break;
                        }
                    }
                }
                if (action == MotionEvent.ACTION_CANCEL) {
                    releaseActiveControls();
                }
                return true;
            }
        }
        return true;
    }

    private boolean handleMouseTouch(MotionEvent event, int action, int idx, int pointerId) {
        switch (action) {
            case MotionEvent.ACTION_DOWN: {
                mousePointerId = pointerId;
                mouseDownX = event.getX(idx);
                mouseDownY = event.getY(idx);
                mouseDownTime = System.currentTimeMillis();
                mouseDragging = false;
                moveCursorToScreenPos(mouseDownX, mouseDownY);
                return true;
            }
            case MotionEvent.ACTION_POINTER_DOWN: {
                if (event.getPointerCount() == 2) {
                    sink.sendMouseButton("right", true);
                    sink.sendMouseButton("right", false);
                }
                return true;
            }
            case MotionEvent.ACTION_MOVE: {
                if (mousePointerId != -1) {
                    int pIdx = event.findPointerIndex(mousePointerId);
                    if (pIdx >= 0) {
                        float x = event.getX(pIdx);
                        float y = event.getY(pIdx);
                        if (!mouseDragging && Math.hypot(x - mouseDownX, y - mouseDownY) > 18f) {
                            mouseDragging = true;
                            sink.sendMouseButton("left", true);
                        }
                        moveCursorToScreenPos(x, y);
                    }
                }
                return true;
            }
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL: {
                if (pointerId == mousePointerId) {
                    float x = event.getX(idx);
                    float y = event.getY(idx);
                    moveCursorToScreenPos(x, y);
                    if (mouseDragging) {
                        sink.sendMouseButton("left", false);
                    } else if (System.currentTimeMillis() - mouseDownTime < 350) {
                        sink.sendMouseButton("left", true);
                        sink.sendMouseButton("left", false);
                    }
                    mousePointerId = -1;
                    mouseDragging = false;
                }
                return true;
            }
        }
        return true;
    }

    private void moveCursorToScreenPos(float x, float y) {
        float vw = Math.max(1f, videoBounds.width());
        float vh = Math.max(1f, videoBounds.height());
        float nx = Math.max(0f, Math.min(1f, (x - videoBounds.left) / vw));
        float ny = Math.max(0f, Math.min(1f, (y - videoBounds.top) / vh));
        sink.sendMouseMoveAbs(nx, ny);
    }

    private ButtonSlot findHitButton(float x, float y, int w, int h) {
        ButtonSlot best = null;
        float bestDist = Float.MAX_VALUE;
        for (ButtonSlot b : buttons) {
            float bx = b.normX * w;
            float by = b.normY * h;
            if (b.normR > 0f) {
                float r = b.normR * h * 1.15f;
                float d = (float) Math.hypot(x - bx, y - by);
                if (d <= r && d < bestDist) {
                    bestDist = d;
                    best = b;
                }
            } else {
                float hw = b.normW * w * 0.56f;
                float hh = b.normH * h * 0.58f;
                if (Math.abs(x - bx) <= hw && Math.abs(y - by) <= hh) {
                    float d = (float) Math.hypot(x - bx, y - by);
                    if (d < bestDist) {
                        bestDist = d;
                        best = b;
                    }
                }
            }
        }
        return best;
    }

    private void triggerButton(ButtonSlot btn, boolean down) {
        String code = btn.binding;
        if (code == null || code.isEmpty()) return;
        if ("MOUSE_LEFT".equals(code)) {
            sink.sendMouseButton("left", down);
        } else if ("MOUSE_RIGHT".equals(code)) {
            sink.sendMouseButton("right", down);
        } else if ("MOUSE_MIDDLE".equals(code)) {
            sink.sendMouseButton("middle", down);
        } else {
            sink.sendKey(code, down);
        }
    }

    private void updateStickKeys() {
        float baseRadius = Math.max(36f, getHeight() * 0.112f);
        float dx = (moveCurX - moveOriginX) / baseRadius;
        float dy = (moveCurY - moveOriginY) / baseRadius;
        float mag = (float) Math.hypot(dx, dy);

        boolean upDown = dy < -0.24f;
        boolean downDown = dy > 0.24f;
        boolean leftDown = dx < -0.24f;
        boolean rightDown = dx > 0.24f;
        boolean sprintDown = mag > 0.88f && upDown && stickSprint != null && !stickSprint.isEmpty();

        setKeyIfChanged(stickUp, upDown);
        setKeyIfChanged(stickDown, downDown);
        setKeyIfChanged(stickLeft, leftDown);
        setKeyIfChanged(stickRight, rightDown);
        if (stickSprint != null && !stickSprint.isEmpty()) {
            setKeyIfChanged(stickSprint, sprintDown);
        }
    }

    private void clearStickKeys() {
        setKeyIfChanged(stickUp, false);
        setKeyIfChanged(stickDown, false);
        setKeyIfChanged(stickLeft, false);
        setKeyIfChanged(stickRight, false);
        if (stickSprint != null && !stickSprint.isEmpty()) {
            setKeyIfChanged(stickSprint, false);
        }
    }

    private void setKeyIfChanged(String code, boolean down) {
        if (code == null || code.isEmpty()) return;
        Boolean prev = keyStates.get(code);
        if (prev == null || prev != down) {
            keyStates.put(code, down);
            sink.sendKey(code, down);
        }
    }
}
