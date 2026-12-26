package app.pinnace.host

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.ui.graphics.toArgb
import androidx.lifecycle.withResumed
import kotlinx.coroutines.Job
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** What the person signs in to at a page of its own. The [page] is there while the host waits for them. */
interface SignsIn {
    val signingIn: Boolean
    val page: String?
}

/**
 * The page of a sign-in the person began here, in a tab over the app. The host asks for the page and waits for its
 * answer; the app only shows it. Once the sign-in is through or has failed, the host starts [Home] again, which closes
 * the tab: by then Android may have frozen the app behind it.
 */
object SignInPage {
    private val scope = MainScope()
    private var following: Job? = null

    /** Shows the page of the sign-in just begun, once the host has it, or again that of one under way. */
    fun follow(activity: ComponentActivity, service: (Reach) -> SignsIn?) {
        val states = activity.host.status.map { status -> (status as? HostStatus.Running)?.let { service(it.state.reach) } }
        following?.cancel()
        following = scope.launch {
            withTimeoutOrNull(BEGIN_MS) { states.first { it?.signingIn == true } } ?: return@launch
            val page = states.first { it?.signingIn != true || it.page != null }?.page ?: return@launch
            activity.withResumed { openTab(activity, page) }
            // Nothing else follows the host while the screen is behind the tab, and one no longer followed is looked
            // for anew: the screen would come back without the row the person left open.
            states.first { it?.page != page }
        }
    }

    /** The host answers a command at once; one it never got begins nothing. */
    private const val BEGIN_MS = 5_000L
}

/**
 * Opens [page] in a Custom Tab, the person's own browser within this app's task, where they may be signed in already;
 * Google turns a sign-in in a WebView away. The session extra is what asks for a tab, and may hold none. A browser
 * without Custom Tabs opens the page as any other.
 */
fun openTab(context: Context, page: String) {
    val dark = context.resources.configuration.isNightModeActive
    val colours = if (dark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
    val tab = Intent(Intent.ACTION_VIEW, Uri.parse(page))
        .putExtras(Bundle().apply { putBinder("android.support.customtabs.extra.SESSION", null) })
        .putExtra("android.support.customtabs.extra.TOOLBAR_COLOR", colours.surfaceContainer.toArgb())
        .putExtra("androidx.browser.customtabs.extra.COLOR_SCHEME", if (dark) 2 else 1)
    try {
        context.startActivity(tab)
    } catch (e: ActivityNotFoundException) {
        Toast.makeText(context, R.string.no_browser, Toast.LENGTH_LONG).show()
    }
}
