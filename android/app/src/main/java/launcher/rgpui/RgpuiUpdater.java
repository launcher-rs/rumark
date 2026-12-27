package launcher.rgpui;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.util.Log;
import androidx.core.content.FileProvider;
import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;

/**
 * Java helper for checking and installing APK updates on Android.
 *
 * <p>Uses Android's own HTTP stack (system trust store and network settings)
 * instead of reqwest/rustls-platform-verifier, which requires an extra AAR and
 * explicit JNI initialization on Android.</p>
 */
public final class RgpuiUpdater {

    private static final int CONNECT_TIMEOUT_MS = 6000;
    private static final int READ_TIMEOUT_MS = 12000;
    private static final long MAX_JSON_BYTES = 4L * 1024 * 1024;
    private static final long MAX_APK_BYTES = 200L * 1024 * 1024;

    /** Fetch a UTF-8 text resource (typically the latest Release JSON). */
    public static String fetchText(String urlString) throws IOException {
        Log.d("RgpuiUpdater", "fetchText start: " + urlString);
        HttpURLConnection conn = (HttpURLConnection) new URL(urlString).openConnection();
        conn.setConnectTimeout(CONNECT_TIMEOUT_MS);
        conn.setReadTimeout(READ_TIMEOUT_MS);
        conn.setInstanceFollowRedirects(true);
        conn.setRequestProperty("Accept", "application/vnd.github+json");
        conn.setRequestProperty("User-Agent", "Rumark-Updater");
        try {
            int status = conn.getResponseCode();
            if (status < 200 || status >= 300) {
                throw new IOException("HTTP " + status + " fetching " + urlString);
            }
            try (InputStream in = new BufferedInputStream(conn.getInputStream())) {
                ByteArrayOutputStream out = new ByteArrayOutputStream();
                byte[] buf = new byte[8192];
                long total = 0;
                int read;
                while ((read = in.read(buf)) != -1) {
                    total += read;
                    if (total > MAX_JSON_BYTES) {
                        throw new IOException("Response too large: " + urlString);
                    }
                    out.write(buf, 0, read);
                }
                String result = new String(out.toByteArray(), StandardCharsets.UTF_8);
                Log.d("RgpuiUpdater", "fetchText ok: HTTP " + status + " bytes=" + result.length());
                return result;
            }
        } catch (IOException e) {
            Log.e("RgpuiUpdater", "fetchText failed: " + urlString, e);
            throw e;
        } finally {
            conn.disconnect();
        }
    }

    /** Download an APK to a local path, writing to a .part file first. */
    public static void downloadApk(String urlString, String destPath) throws IOException {
        HttpURLConnection conn = (HttpURLConnection) new URL(urlString).openConnection();
        conn.setConnectTimeout(CONNECT_TIMEOUT_MS);
        conn.setReadTimeout(READ_TIMEOUT_MS);
        conn.setInstanceFollowRedirects(true);
        conn.setRequestProperty("User-Agent", "Rumark-Updater");
        File dest = new File(destPath);
        File parent = dest.getParentFile();
        if (parent != null && !parent.exists() && !parent.mkdirs()) {
            throw new IOException("Cannot create directory: " + parent);
        }
        File part = new File(destPath + ".part");
        try {
            int status = conn.getResponseCode();
            if (status < 200 || status >= 300) {
                throw new IOException("HTTP " + status + " downloading " + urlString);
            }
            try (InputStream in = new BufferedInputStream(conn.getInputStream());
                 OutputStream out = new FileOutputStream(part)) {
                byte[] buf = new byte[16384];
                long total = 0;
                int read;
                while ((read = in.read(buf)) != -1) {
                    total += read;
                    if (total > MAX_APK_BYTES) {
                        throw new IOException("APK too large: " + urlString);
                    }
                    out.write(buf, 0, read);
                }
            }
            if (dest.exists() && !dest.delete()) {
                throw new IOException("Cannot replace existing APK: " + destPath);
            }
            if (!part.renameTo(dest)) {
                throw new IOException("Cannot rename APK: " + destPath);
            }
        } finally {
            conn.disconnect();
            if (part.exists()) {
                part.delete();
            }
        }
    }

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
