package app.pinnace.host

import android.annotation.SuppressLint
import android.content.Intent
import android.net.Uri
import android.os.PowerManager
import android.provider.Settings
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Icon
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect

/** A row that is not a switch: how something stands, and what a tap does about it, if anything is left to do. */
private class Standing(val title: Int, val text: Int, val good: Boolean, val onClick: (() -> Unit)?)

/**
 * What keeps the host running: the switches of [KeepAlive], and how the device stands on what they need. Tapping
 * [onPair] pairs with wireless debugging, by which the host can start without Shizuku.
 */
@SuppressLint("BatteryLife")
@Composable
fun KeepAliveSection(paired: Boolean, onPair: () -> Unit) {
    val context = LocalContext.current
    var on by remember { mutableStateOf(KeepAliveOption.entries.filter { KeepAlive.on(context, it) }.toSet()) }
    var exempt by remember { mutableStateOf(false) }
    var usbDebugging by remember { mutableStateOf(false) }
    // Read again each time the screen comes back, as they change in Settings.
    LifecycleResumeEffect(Unit) {
        exempt = context.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(context.packageName)
        usbDebugging = Settings.Global.getInt(context.contentResolver, Settings.Global.ADB_ENABLED, 0) == 1
        onPauseOrDispose {}
    }
    val standings = listOfNotNull(
        Standing(R.string.keep_pair, R.string.keep_pair_text, good = false, onClick = onPair)
            .takeIf { !paired && (KeepAliveOption.START in on || KeepAliveOption.RESTART in on) },
        Standing(
            R.string.battery_optimization,
            if (exempt) R.string.battery_exempt else R.string.battery_optimized,
            exempt,
            { context.startActivity(Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.fromParts("package", context.packageName, null))) }.takeIf { !exempt },
        ),
        Standing(
            R.string.usb_debugging,
            if (usbDebugging) R.string.usb_debugging_on else R.string.usb_debugging_off,
            usbDebugging,
            { context.startActivity(WirelessDebugging.developerOptions()) }.takeIf { !usbDebugging },
        ),
    )
    val count = KeepAliveOption.entries.size + standings.size
    val background = MaterialTheme.colorScheme.surfaceBright
    val colors = ListItemDefaults.segmentedColors(containerColor = background, selectedContainerColor = background)

    Text(
        stringResource(R.string.keep_running),
        style = MaterialTheme.typography.titleSmall,
        color = MaterialTheme.colorScheme.primary,
        modifier = Modifier.padding(start = 16.dp, top = 8.dp),
    )
    Column(verticalArrangement = Arrangement.spacedBy(ListItemDefaults.SegmentedGap)) {
        KeepAliveOption.entries.forEachIndexed { index, option ->
            ListItem(
                checked = option in on,
                onCheckedChange = { checked ->
                    on = if (checked) on + option else on - option
                    KeepAlive.turn(context, option, checked)
                },
                supportingContent = { Text(stringResource(option.text)) },
                trailingContent = { Switch(option in on, onCheckedChange = null) },
                shapes = ListItemDefaults.segmentedShapes(index, count),
                colors = colors,
            ) { Text(stringResource(option.title)) }
        }
        standings.forEachIndexed { index, standing ->
            val shapes = ListItemDefaults.segmentedShapes(KeepAliveOption.entries.size + index, count)
            val text = @Composable { Text(stringResource(standing.text)) }
            val mark = @Composable { Icon(painterResource(if (standing.good) R.drawable.check_circle else R.drawable.error), null, tint = MaterialTheme.colorScheme.onSurfaceVariant) }
            // Both branches in one if: with an early return between them, Compose took one kind of row for the other and
            // crashed once a row had nothing left to do.
            if (standing.onClick == null) {
                ListItem(supportingContent = text, trailingContent = mark, shapes = shapes, colors = colors) { Text(stringResource(standing.title)) }
            } else {
                ListItem(onClick = standing.onClick, supportingContent = text, trailingContent = mark, shapes = shapes, colors = colors) { Text(stringResource(standing.title)) }
            }
        }
    }
}
