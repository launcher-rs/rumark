package launcher.rgpui;

import android.app.Activity;
import android.app.Application;
import android.app.UiModeManager;
import android.content.Context;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.os.Build;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.view.Window;
import android.view.WindowInsetsController;

import java.io.File;
import java.io.FileInputStream;

/**
 * 应用级启动主题同步（不依赖框架胶水 Java，避免被 rgpui android sync 覆盖）。
 *
 * <p>Rust 侧每次应用主题时把当前背景色写入 {@code files/launch-theme}；这里在 Rust
 * 首帧绘制之前把窗口背景、状态栏/导航栏底色与图标深浅设成同色，并在离开前台时
 * 同步 {@code UiModeManager.setApplicationNightMode}。这样系统启动画面、原生窗口底
 * 与 Rumark 当前主题一致，消除冷启动与切后台返回时的白闪。
 */
public final class RumarkApp extends Application {
    private static final String TAG = "RumarkApp";
    private static final String THEME_FILE = "launch-theme";
    /** 尚未记录主题时的兜底颜色：与默认浅色主题 rumark-light 的背景一致。 */
    private static final int DEFAULT_BACKGROUND = 0xFFFFFFFF;

    /** 上一次同步给系统的应用明暗模式，避免每次回调重复触发配置变更。 */
    private static int lastNightMode = Integer.MIN_VALUE;

    @Override
    public void onCreate() {
        super.onCreate();
        // 尽早把应用明暗模式同步给系统（影响本次/下次冷启动系统启动画面的配色）。
        syncApplicationNightMode(this, readLaunchBackground(this));
        registerActivityLifecycleCallbacks(
                new ActivityLifecycleCallbacks() {
                    @Override
                    public void onActivityPreCreated(Activity activity, Bundle savedInstanceState) {
                        // API 29+：在 Activity.onCreate（NativeActivity 创建 surface）之前铺好底色。
                        applyLaunchTheme(activity);
                    }

                    @Override
                    public void onActivityCreated(Activity activity, Bundle savedInstanceState) {
                        // API 26–28 没有 preCreated 回调，退到 onCreate 之后立即设置。
                        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) {
                            applyLaunchTheme(activity);
                        }
                        // 冷启动启动页：盖住系统启动窗撤下到首帧 present 之间的黑面。
                        if (savedInstanceState == null) {
                            RumarkSplash.show(activity);
                        }
                    }

                    @Override
                    public void onActivityStarted(Activity activity) {}

                    @Override
                    public void onActivityResumed(Activity activity) {}

                    @Override
                    public void onActivityPaused(Activity activity) {
                        // 用户可能刚在应用内切换了主题：离开前台前刷新窗口底色并同步
                        // 应用明暗模式，保证返回前台 surface 重建与下次冷启动都不闪白。
                        applyLaunchTheme(activity);
                    }

                    @Override
                    public void onActivityStopped(Activity activity) {
                        // 用户中途切走时撤掉启动页，避免浮层停留在别的界面之上。
                        RumarkSplash.hideFor(activity);
                    }

                    @Override
                    public void onActivitySaveInstanceState(Activity activity, Bundle outState) {}

                    @Override
                    public void onActivityDestroyed(Activity activity) {
                        RumarkSplash.hideFor(activity);
                    }
                });
    }

    /** 只处理主编辑器 Activity，避免影响透明主题的选择器/权限代理页。 */
    private static void applyLaunchTheme(Activity activity) {
        if (!(activity instanceof RgpuiInputActivity)) {
            return;
        }
        try {
            int background = readLaunchBackground(activity);
            applyWindowChrome(activity, background);
            syncApplicationNightMode(activity, background);
        } catch (Throwable t) {
            Log.w(TAG, "应用启动主题失败: " + t, t);
        }
    }

    /** 读取 Rust 侧写入的启动背景色；文件缺失或内容非法时回退默认浅色。 */
    static int readLaunchBackground(Context context) {
        File file = new File(context.getFilesDir(), THEME_FILE);
        if (!file.isFile()) {
            return DEFAULT_BACKGROUND;
        }
        try (FileInputStream input = new FileInputStream(file)) {
            byte[] buffer = new byte[64];
            int length = 0;
            int read;
            while (length < buffer.length && (read = input.read(buffer, length, buffer.length - length)) > 0) {
                length += read;
            }
            if (length <= 0) {
                return DEFAULT_BACKGROUND;
            }
            String text = new String(buffer, 0, length, "US-ASCII").trim();
            if (!text.startsWith("#")) {
                return DEFAULT_BACKGROUND;
            }
            return Color.parseColor(text) | 0xFF000000;
        } catch (Throwable t) {
            Log.w(TAG, "读取启动主题颜色失败: " + t);
            return DEFAULT_BACKGROUND;
        }
    }

    /** 在原生首帧前把窗口底与系统栏设成主题色，并切换状态栏图标深浅。 */
    @SuppressWarnings("deprecation")
    private static void applyWindowChrome(Activity activity, int background) {
        Window window = activity.getWindow();
        if (window == null) {
            return;
        }
        window.setBackgroundDrawable(new ColorDrawable(background));
        window.setStatusBarColor(background);
        window.setNavigationBarColor(background);

        boolean lightBackground = isLightColor(background);
        View decor = window.getDecorView();
        if (decor == null) {
            return;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            WindowInsetsController controller = window.getInsetsController();
            if (controller != null) {
                int mask = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                        | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                controller.setSystemBarsAppearance(lightBackground ? mask : 0, mask);
            }
        } else {
            int flags = decor.getSystemUiVisibility();
            if (lightBackground) {
                flags |= View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR
                        | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
            } else {
                flags &= ~(View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR
                        | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR);
            }
            decor.setSystemUiVisibility(flags);
        }
    }

    /**
     * API 31+ 把应用明暗模式持久化给系统，使下次冷启动的系统启动画面按
     * values-night-v31/drawable-night-v31 资源选色（见 Android 深色主题文档）。
     */
    private static void syncApplicationNightMode(Context context, int background) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
            return;
        }
        int mode = isLightColor(background)
                ? UiModeManager.MODE_NIGHT_NO
                : UiModeManager.MODE_NIGHT_YES;
        if (mode == lastNightMode) {
            return;
        }
        try {
            UiModeManager manager = (UiModeManager) context.getSystemService(Context.UI_MODE_SERVICE);
            if (manager != null) {
                manager.setApplicationNightMode(mode);
                lastNightMode = mode;
            }
        } catch (Throwable t) {
            Log.w(TAG, "同步应用明暗模式失败: " + t);
        }
    }

    static boolean isLightColor(int color) {
        double luminance = (0.299 * Color.red(color)
                + 0.587 * Color.green(color)
                + 0.114 * Color.blue(color)) / 255.0;
        return luminance >= 0.5;
    }
}
