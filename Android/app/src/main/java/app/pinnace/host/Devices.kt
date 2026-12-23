package app.pinnace.host

import android.text.format.DateUtils
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.ListItemShapes
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay

/**
 * An open pairing window, as the other hosts show it: the code in two groups of three over how long it has left, and
 * who is typing it; once a device's code passed, that it gives this device's lock screen password next.
 */
@Composable
fun PairingCard(pairing: Pairing, onCancel: () -> Unit) {
    val now by produceState(System.currentTimeMillis()) {
        while (true) {
            delay(TICK_MS)
            value = System.currentTimeMillis()
        }
    }
    Card(Modifier.fillMaxWidth(), colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.secondaryContainer)) {
        Column(Modifier.padding(start = 16.dp, end = 4.dp, bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(stringResource(R.string.add_new_device), style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                val left = ((pairing.end - now + 999) / 1000).coerceAtLeast(0)
                Text(stringResource(R.string.closes_in, DateUtils.formatElapsedTime(left)), style = MaterialTheme.typography.labelLarge)
                IconButton(onClick = onCancel) { Icon(painterResource(R.drawable.close), stringResource(R.string.cancel)) }
            }
            if (pairing.codePassed) {
                Row(Modifier.padding(end = 12.dp), horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
                    Icon(painterResource(R.drawable.lock), null)
                    Text(pairing.typing?.let { stringResource(R.string.enter_password_on, it) } ?: stringResource(R.string.enter_password))
                }
                return@Column
            }
            Row(Modifier.align(Alignment.CenterHorizontally), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                pairing.code.chunked(3).forEachIndexed { group, digits ->
                    if (group > 0) Spacer(Modifier.width(8.dp))
                    digits.forEach {
                        Surface(shape = MaterialTheme.shapes.medium, color = MaterialTheme.colorScheme.surfaceBright) {
                            Box(Modifier.size(width = 40.dp, height = 52.dp), contentAlignment = Alignment.Center) {
                                Text(it.toString(), style = MaterialTheme.typography.headlineMedium, fontFamily = FontFamily.Monospace)
                            }
                        }
                    }
                }
            }
            // How long the code has left; it turns when the next is about to come.
            val codeLeft = pairing.codeUntil - now
            LinearProgressIndicator(
                progress = { (codeLeft.toFloat() / (pairing.codeUntil - pairing.codeFrom)).coerceIn(0f, 1f) },
                modifier = Modifier.fillMaxWidth().padding(end = 12.dp),
                color = if (codeLeft < CODE_ENDING_MS) MaterialTheme.colorScheme.tertiary else MaterialTheme.colorScheme.primary,
            )
            Text(
                pairing.typing?.let { stringResource(R.string.typing, it) } ?: stringResource(R.string.enter_code_on_device),
                style = MaterialTheme.typography.bodyMedium,
            )
        }
    }
}

/** The devices the host trusts, each to rename or remove. */
@Composable
fun DeviceList(devices: List<Device>, onRename: (Device, String) -> Unit, onRemove: (Device) -> Unit) {
    Text(
        stringResource(R.string.devices),
        style = MaterialTheme.typography.titleSmall,
        color = MaterialTheme.colorScheme.primary,
        modifier = Modifier.padding(start = 16.dp, top = 8.dp),
    )
    if (devices.isEmpty()) {
        ListItem(
            supportingContent = { Text(stringResource(R.string.no_devices_text)) },
            shapes = ListItemDefaults.segmentedShapes(0, 1),
            colors = ListItemDefaults.segmentedColors(containerColor = MaterialTheme.colorScheme.surfaceBright),
        ) { Text(stringResource(R.string.no_devices)) }
        return
    }
    Column(verticalArrangement = Arrangement.spacedBy(ListItemDefaults.SegmentedGap)) {
        devices.forEachIndexed { index, device ->
            DeviceRow(device, ListItemDefaults.segmentedShapes(index, devices.size), onRename = { onRename(device, it) }, onRemove = { onRemove(device) })
        }
    }
}

@Composable
private fun DeviceRow(device: Device, shapes: ListItemShapes, onRename: (String) -> Unit, onRemove: () -> Unit) {
    var menu by remember { mutableStateOf(false) }
    var renaming by remember { mutableStateOf(false) }
    var removing by remember { mutableStateOf(false) }
    val added = DateUtils.formatDateTime(LocalContext.current, device.addedAt, DateUtils.FORMAT_SHOW_DATE)
    ListItem(
        // Core's DeviceKind: iPhone, iPad, Duo, Android, HarmonyOS, Mac, PC.
        leadingContent = {
            val icon = when (device.kind) {
                0, 2 -> R.drawable.phone_iphone
                1 -> R.drawable.tablet_mac
                3, 4 -> R.drawable.phone_android
                5 -> R.drawable.laptop_mac
                else -> R.drawable.computer
            }
            Icon(painterResource(icon), null, tint = if (device.connected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant)
        },
        supportingContent = { Text(if (device.connected) stringResource(R.string.connected) else stringResource(R.string.added_on, added)) },
        trailingContent = {
            Box {
                IconButton(onClick = { menu = true }) { Icon(painterResource(R.drawable.more_vert), stringResource(R.string.more)) }
                DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                    DropdownMenuItem(
                        text = { Text(stringResource(R.string.rename)) },
                        leadingIcon = { Icon(painterResource(R.drawable.edit), null) },
                        onClick = {
                            menu = false
                            renaming = true
                        },
                    )
                    DropdownMenuItem(
                        text = { Text(stringResource(R.string.remove)) },
                        leadingIcon = { Icon(painterResource(R.drawable.delete), null) },
                        onClick = {
                            menu = false
                            removing = true
                        },
                    )
                }
            }
        },
        shapes = shapes,
        colors = ListItemDefaults.segmentedColors(containerColor = MaterialTheme.colorScheme.surfaceBright),
    ) { Text(device.name) }
    if (renaming) {
        // As the system's rename dialogs open: the field focused, the whole name selected to type over.
        val name = rememberTextFieldState(device.name, TextRange(0, device.name.length))
        val focus = remember { FocusRequester() }
        LaunchedEffect(Unit) { focus.requestFocus() }
        AlertDialog(
            onDismissRequest = { renaming = false },
            title = { Text(stringResource(R.string.rename)) },
            text = {
                OutlinedTextField(
                    name,
                    Modifier.focusRequester(focus),
                    label = { Text(stringResource(R.string.device_name)) },
                    lineLimits = TextFieldLineLimits.SingleLine,
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        renaming = false
                        onRename(name.text.trim().toString())
                    },
                    enabled = name.text.isNotBlank(),
                ) { Text(stringResource(R.string.save)) }
            },
            dismissButton = { TextButton(onClick = { renaming = false }) { Text(stringResource(R.string.cancel)) } },
        )
    }
    if (removing) {
        AlertDialog(
            onDismissRequest = { removing = false },
            title = { Text(stringResource(R.string.remove_title, device.name)) },
            text = { Text(stringResource(R.string.remove_text)) },
            confirmButton = {
                TextButton(
                    onClick = {
                        removing = false
                        onRemove()
                    },
                ) { Text(stringResource(R.string.remove), color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton(onClick = { removing = false }) { Text(stringResource(R.string.cancel)) } },
        )
    }
}

private const val TICK_MS = 200L
/** The other hosts mark a code's last seconds too. */
private const val CODE_ENDING_MS = 5_000L
