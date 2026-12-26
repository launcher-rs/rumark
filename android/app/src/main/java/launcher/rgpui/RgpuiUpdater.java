package launcher.rgpui;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import androidx.core.content.FileProvider;
import java.io.File;

/**
 * Java helper for installing a downloaded APK update on Android.
 *
 * <p>Called from Rust via JNI. Uses the app's existing FileProvider so the
 * package installer can read the APK from private storage on Android 7+.</p>
 */
public final class RgpuiUpdater {

    /**
     * Launch the system package installer for the given local APK path.
     *
     * @param activity The current Activity.
     * @param apkPath  Absolute path of the downloaded APK file.
     */
    public static void installApk(Activity activity, String apkPath) {
        File file = new File(apkPath);
        if (!file.isFile()) {
            throw new IllegalArgumentException("APK not found: " + apkPath);
        }
        Uri uri = FileProvider.getUriForFile(
                activity,
                activity.getPackageName() + ".fileprovider",
                file);
        Intent intent = new Intent(Intent.ACTION_VIEW);
        intent.setDataAndType(uri, "application/vnd.android.package-archive");
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
        activity.startActivity(intent);
    }

    private RgpuiUpdater() {}
}
