package launcher.rgpui;

import android.app.Activity;
import android.content.res.ColorStateList;
import android.graphics.Typeface;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.Drawable;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.PopupWindow;
import android.widget.ProgressBar;
import android.widget.TextView;

import java.util.Locale;

/**
 * Rumark 自绘冷启动页（不依赖框架胶水 Java，避免被 rgpui android sync 覆盖）。
 *
 * <p>NativeActivity 的 surface 在 GPU 渲染器建好并画出首帧前是黑色的，系统启动窗口
 * 又会在窗口创建时被撤掉，于是首次安装后冷启动会看到「白闪 → 黑屏 → 内容」。
 * 这里从 Activity 创建起铺一层与当前主题同色的全屏浮层（图标 + 名称 + 进度动画），
 * 直到 Rust 侧真正 present 首帧才淡出，盖住中间的空窗期。
 */
final class RumarkSplash {
    private static final String TAG = "RumarkSplash";
    private static final long POLL_MS = 16L;
    private static final long FADE_MS = 180L;
    /** 兜底：极端情况下一直没收到首帧标记也要撤掉，不能永远挡着界面。 */
    private static final long MAX_SHOW_MS = 15000L;

    private static PopupWindow popup;
    private static Handler handler;
    private static Runnable poll;
    private static View root;
    private static Activity owner;
    private static long shownAt;
    private static boolean fading;
    /** 等待 decorView 挂到窗口后再弹浮层；hide() 会清掉它使延迟任务作废。 */
    private static Activity pendingOwner;

    private RumarkSplash() {}

    /** 为指定 Activity 显示启动页；非主编辑器 Activity 忽略。 */
    static void show(Activity activity) {
        if (!(activity instanceof RgpuiInputActivity)) {
            return;
        }
        hide();
        try {
            // 重置框架的首帧标记：重新创建的 Activity 需要等这一次的新首帧。
            nativeSplashShown();
        } catch (Throwable t) {
            Log.w(TAG, "重置首帧标记失败: " + t);
        }
        // onActivityCreated 时 decorView 还没挂到 WindowManager（token 为空），
        // 直接 showAtLocation 会抛 BadTokenException；等挂载后的第一次消息再弹。
        pendingOwner = activity;
        activity.getWindow().getDecorView().post(() -> {
            if (pendingOwner != activity) {
                return;
            }
            pendingOwner = null;
            if (activity.isFinishing() || activity.isDestroyed()) {
                return;
            }
            showInternal(activity);
        });
    }

    private static void showInternal(Activity activity) {
        try {
            boolean ready;
            try {
                ready = nativeFirstFramePresented();
            } catch (Throwable t) {
                ready = false;
            }
            // 首帧已经出来就不必再弹，避免热启动时多闪一层。
            if (ready) {
                return;
            }
            int background = RumarkApp.readLaunchBackground(activity);
            boolean light = RumarkApp.isLightColor(background);
            int titleColor = light ? 0xFF16181A : 0xFFF1F3F5;
            int subtitleColor = light ? 0xFF667085 : 0xFF9AA3AD;
            int accentColor = light ? 0xFF153C46 : 0xFF7FD4E6;

            LinearLayout content = new LinearLayout(activity);
            content.setOrientation(LinearLayout.VERTICAL);
            content.setGravity(Gravity.CENTER);
            content.setBackgroundColor(background);

            int iconSize = dp(activity, 92f);
            ImageView icon = new ImageView(activity);
            Drawable appIcon = activity.getPackageManager()
                    .getApplicationIcon(activity.getApplicationInfo());
            icon.setImageDrawable(appIcon);
            icon.setScaleType(ImageView.ScaleType.FIT_CENTER);
            content.addView(icon, new LinearLayout.LayoutParams(iconSize, iconSize));

            TextView title = new TextView(activity);
            CharSequence label = activity.getApplicationInfo().loadLabel(
                    activity.getPackageManager());
            title.setText(label == null || label.length() == 0 ? "Rumark" : label);
            title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 24f);
            title.setTextColor(titleColor);
            title.setTypeface(Typeface.DEFAULT_BOLD);
            title.setGravity(Gravity.CENTER);
            LinearLayout.LayoutParams titleParams = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT);
            titleParams.topMargin = dp(activity, 20f);
            content.addView(title, titleParams);

            TextView status = new TextView(activity);
            boolean chinese = Locale.getDefault().getLanguage().startsWith("zh");
            status.setText(chinese ? "正在启动…" : "Starting…");
            status.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f);
            status.setTextColor(subtitleColor);
            status.setGravity(Gravity.CENTER);
            LinearLayout.LayoutParams statusParams = new LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT);
            statusParams.topMargin = dp(activity, 6f);
            content.addView(status, statusParams);

            ProgressBar progress = new ProgressBar(
                    activity, null, android.R.attr.progressBarStyleSmall);
            progress.setIndeterminate(true);
            progress.setIndeterminateTintList(ColorStateList.valueOf(accentColor));
            int progressSize = dp(activity, 22f);
            LinearLayout.LayoutParams progressParams = new LinearLayout.LayoutParams(
                    progressSize, progressSize);
            progressParams.topMargin = dp(activity, 22f);
            content.addView(progress, progressParams);

            PopupWindow window = new PopupWindow(
                    content,
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    false);
            window.setFocusable(false);
            window.setOutsideTouchable(false);
            window.setClippingEnabled(false);
            window.setBackgroundDrawable(new ColorDrawable(background));
            window.showAtLocation(
                    activity.getWindow().getDecorView(), Gravity.CENTER, 0, 0);

            popup = window;
            root = content;
            owner = activity;
            shownAt = SystemClock.uptimeMillis();
            fading = false;
            handler = new Handler(Looper.getMainLooper());
            poll = new Runnable() {
                @Override
                public void run() {
                    Handler current = handler;
                    if (current == null || popup == null) {
                        return;
                    }
                    long elapsed = SystemClock.uptimeMillis() - shownAt;
                    boolean ready;
                    try {
                        ready = nativeFirstFramePresented();
                    } catch (Throwable t) {
                        ready = elapsed >= 1500L;
                    }
                    if (ready || elapsed >= MAX_SHOW_MS) {
                        fadeOutAndDismiss(current);
                    } else {
                        current.postDelayed(this, POLL_MS);
                    }
                }
            };
            handler.postDelayed(poll, POLL_MS);
        } catch (Throwable t) {
            Log.e(TAG, "启动页显示失败: " + t, t);
        }
    }

    /** 首帧已出：淡出后撤掉启动页。 */
    private static void fadeOutAndDismiss(Handler current) {
        if (fading) {
            return;
        }
        fading = true;
        final View view = root;
        final PopupWindow window = popup;
        if (view == null || window == null) {
            hide();
            return;
        }
        view.animate()
                .alpha(0f)
                .setDuration(FADE_MS)
                .withEndAction(RumarkSplash::hide)
                .start();
    }

    /** 撤掉启动页；幂等。传入 Activity 时只撤该 Activity 持有的那一层。 */
    static void hide() {
        if (handler != null && poll != null) {
            handler.removeCallbacks(poll);
        }
        handler = null;
        poll = null;
        fading = false;
        root = null;
        owner = null;
        pendingOwner = null;
        PopupWindow window = popup;
        popup = null;
        if (window != null) {
            try {
                window.dismiss();
            } catch (Throwable ignored) {
                // Activity 已销毁时 dismiss 可能抛 WindowLeaked，忽略即可。
            }
        }
    }

    static void hideFor(Activity activity) {
        if (owner == activity || pendingOwner == activity) {
            hide();
        }
    }

    private static int dp(Activity activity, float value) {
        return Math.round(value * activity.getResources().getDisplayMetrics().density);
    }

    /** 复用 rgpui-android 的首帧原子标志（Rust 侧实现，见 src/lib.rs）。 */
    private static native void nativeSplashShown();

    private static native boolean nativeFirstFramePresented();
}
