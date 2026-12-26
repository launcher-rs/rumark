package launcher.rgpui;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.Context;

/**
 * Java helper for clipboard access on Android.
 *
 * <p>All public methods are {@code static} and called from Rust via JNI.</p>
 */
public final class RgpuiClipboard {

    /**
     * Copy text to the clipboard.
     *
     * @param activity The current Activity.
     * @param text     The text to copy.
     */
    public static void setText(Activity activity, String text) {
        ClipboardManager cm = (ClipboardManager) activity.getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm != null) {
            ClipData clip = ClipData.newPlainText("text", text);
            cm.setPrimaryClip(clip);
        }
    }

    /**
     * Copy rich HTML together with a plain-text fallback to the clipboard.
     *
     * <p>Unlike {@link ClipData#newHtmlText}, which only declares {@code text/html}
     * in its {@link ClipDescription}, this explicitly declares both {@code text/html}
     * and {@code text/plain}. Many Android editors (including WebView-based ones)
     * first check {@code hasMimeType(MIMETYPE_TEXT_PLAIN)} to decide whether the
     * paste action is available; declaring both MIME types keeps the HTML branch
     * intact while remaining compatible with plain-text receivers such as
     * Toutiao's mobile editor.</p>
     *
     * @param activity The current Activity.
     * @param html     The formatted HTML content.
     * @param plainText The plain-text fallback (original Markdown).
     */
    public static void setHtml(Activity activity, String html, String plainText) {
        ClipboardManager cm = (ClipboardManager) activity.getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm != null) {
            ClipData.Item item = new ClipData.Item(plainText, html);
            ClipData clip = new ClipData(
                    "html",
                    new String[] {
                            ClipDescription.MIMETYPE_TEXT_HTML,
                            ClipDescription.MIMETYPE_TEXT_PLAIN
                    },
                    item);
            cm.setPrimaryClip(clip);
        }
    }

    /**
     * Read text from the clipboard.
     *
     * @param activity The current Activity.
     * @return The clipboard text, or {@code null} if empty or not text.
     */
    public static String getText(Activity activity) {
        ClipboardManager cm = (ClipboardManager) activity.getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm == null || !cm.hasPrimaryClip()) return null;
        ClipData clip = cm.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) return null;
        CharSequence text = clip.getItemAt(0).getText();
        return text != null ? text.toString() : null;
    }

    /**
     * Check if the clipboard has text content.
     *
     * @param activity The current Activity.
     * @return {@code true} if the clipboard contains text.
     */
    public static boolean hasText(Activity activity) {
        ClipboardManager cm = (ClipboardManager) activity.getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm == null || !cm.hasPrimaryClip()) return false;
        ClipData clip = cm.getPrimaryClip();
        return clip != null && clip.getItemCount() > 0 && clip.getItemAt(0).getText() != null;
    }

    private RgpuiClipboard() {}
}
