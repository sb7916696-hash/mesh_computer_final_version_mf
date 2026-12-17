package com.meshcompute.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.os.Build;
import android.util.Log;

/**
 * Shared push notification helper used by both MainActivity (WebView JS alerts)
 * and MeshBackgroundService (background / screen-off stream polling).
 */
final class MeshNotifications {
    private static final String TAG = "MeshNotifications";
    private static final String CHANNEL_ID = "mesh_stream_alerts";
    private static final String TASK_CHANNEL_ID = "mesh_task_alerts";
    private static final int NOTIF_ID = 4041;
    private static final int TASK_NOTIF_ID = 4043;
    private static volatile String lastNotifiedKey = "";

    private MeshNotifications() {}

    static synchronized boolean shouldNotify(String key) {
        if (key == null || key.isEmpty()) return true;
        if (key.equals(lastNotifiedKey)) return false;
        lastNotifiedKey = key;
        return true;
    }

    static synchronized void resetDedupe() {
        lastNotifiedKey = "";
    }

    @SuppressWarnings("deprecation")
    static void notifyGameStream(Context context, String title, String body, String gameId) {
        if (context == null) return;
        try {
            if (Build.VERSION.SDK_INT >= 33) {
                if (context.checkSelfPermission("android.permission.POST_NOTIFICATIONS")
                        != android.content.pm.PackageManager.PERMISSION_GRANTED) {
                    Log.w(TAG, "POST_NOTIFICATIONS permission not granted yet");
                    return;
                }
            }
            NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm == null) return;
            if (Build.VERSION.SDK_INT >= 24 && !nm.areNotificationsEnabled()) {
                Log.w(TAG, "Notifications are disabled for this app by OS settings");
                return;
            }
            if (Build.VERSION.SDK_INT >= 26) {
                NotificationChannel ch = new NotificationChannel(
                        CHANNEL_ID,
                        "Game Streams & Alerts",
                        NotificationManager.IMPORTANCE_HIGH
                );
                ch.setDescription("Alerts when a host game is detected or live to play");
                ch.enableVibration(true);
                ch.setShowBadge(true);
                nm.createNotificationChannel(ch);
            }
            Intent tapIntent = new Intent(context, MainActivity.class);
            tapIntent.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP | Intent.FLAG_ACTIVITY_NEW_TASK);
            tapIntent.putExtra("open_tab", "stream");
            if (gameId != null) tapIntent.putExtra("gameId", gameId);

            int flags = PendingIntent.FLAG_UPDATE_CURRENT;
            if (Build.VERSION.SDK_INT >= 23) flags |= PendingIntent.FLAG_IMMUTABLE;
            PendingIntent pi = PendingIntent.getActivity(context, NOTIF_ID, tapIntent, flags);

            Notification.Builder builder = Build.VERSION.SDK_INT >= 26
                    ? new Notification.Builder(context, CHANNEL_ID)
                    : new Notification.Builder(context);
            builder.setSmallIcon(R.drawable.ic_launcher)
                    .setContentTitle(title != null && !title.isEmpty() ? title : "Game Ready to Stream")
                    .setContentText(body != null && !body.isEmpty() ? body : "Tap Stream in Mesh-Compute to play")
                    .setAutoCancel(true)
                    .setContentIntent(pi);
            if (Build.VERSION.SDK_INT < 26) {
                builder.setPriority(Notification.PRIORITY_HIGH);
                builder.setDefaults(Notification.DEFAULT_ALL);
            }
            if (Build.VERSION.SDK_INT >= 21) {
                builder.setCategory(Notification.CATEGORY_RECOMMENDATION);
                builder.setVisibility(Notification.VISIBILITY_PUBLIC);
            }
            nm.notify(NOTIF_ID, builder.build());
        } catch (Throwable e) {
            Log.w(TAG, "notifyGameStream failed: " + e.getMessage());
        }
    }

    @SuppressWarnings("deprecation")
    static void notifyTaskEvent(Context context, String title, String body, String taskId) {
        if (context == null) return;
        try {
            if (Build.VERSION.SDK_INT >= 33) {
                if (context.checkSelfPermission("android.permission.POST_NOTIFICATIONS")
                        != android.content.pm.PackageManager.PERMISSION_GRANTED) {
                    return;
                }
            }
            NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm == null) return;
            if (Build.VERSION.SDK_INT >= 24 && !nm.areNotificationsEnabled()) {
                return;
            }
            if (Build.VERSION.SDK_INT >= 26) {
                NotificationChannel ch = new NotificationChannel(
                        TASK_CHANNEL_ID,
                        "Offload & Task Alerts",
                        NotificationManager.IMPORTANCE_HIGH
                );
                ch.setDescription("Alerts when tasks are offloaded or finish executing on the mesh");
                ch.enableVibration(true);
                nm.createNotificationChannel(ch);
            }
            Intent tapIntent = new Intent(context, MainActivity.class);
            tapIntent.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP | Intent.FLAG_ACTIVITY_NEW_TASK);
            tapIntent.putExtra("open_tab", "tasks");
            if (taskId != null) tapIntent.putExtra("taskId", taskId);

            int flags = PendingIntent.FLAG_UPDATE_CURRENT;
            if (Build.VERSION.SDK_INT >= 23) flags |= PendingIntent.FLAG_IMMUTABLE;
            PendingIntent pi = PendingIntent.getActivity(context, TASK_NOTIF_ID, tapIntent, flags);

            Notification.Builder builder = Build.VERSION.SDK_INT >= 26
                    ? new Notification.Builder(context, TASK_CHANNEL_ID)
                    : new Notification.Builder(context);
            builder.setSmallIcon(R.drawable.ic_launcher)
                    .setContentTitle(title != null && !title.isEmpty() ? title : "Mesh Offload Update")
                    .setContentText(body != null && !body.isEmpty() ? body : "Tap Tasks to view execution output")
                    .setAutoCancel(true)
                    .setContentIntent(pi);
            if (Build.VERSION.SDK_INT < 26) {
                builder.setPriority(Notification.PRIORITY_HIGH);
            }
            nm.notify(TASK_NOTIF_ID, builder.build());
        } catch (Throwable e) {
            Log.w(TAG, "notifyTaskEvent failed: " + e.getMessage());
        }
    }
}
