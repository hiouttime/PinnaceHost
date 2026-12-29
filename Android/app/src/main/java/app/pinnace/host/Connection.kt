package app.pinnace.host

import android.content.ClipData
import android.content.ClipboardManager
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.ColorMatrix
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import org.json.JSONObject

/**
 * The ways other devices reach this one, as the host reports them. [nat] is null while it probes the network; [servers]
 * are the person's own for STUN and TURN, one to a line, and [serversInvalid] the line given last that isn't one.
 */
data class Reach(
    val addresses: List<Address>,
    val tailscale: Tailscale,
    val cloudflare: Cloudflare?,
    val nat: Nat?,
    val servers: String,
    val serversInvalid: String?,
) {
    companion object {
        fun parse(json: JSONObject): Reach {
            val addresses = json.getJSONArray("addresses")
            return Reach(
                addresses = List(addresses.length(), addresses::getJSONObject).map { Address(it.getString("ip"), it.getBoolean("shown")) },
                tailscale = Tailscale.parse(json.getJSONObject("tailscale")),
                cloudflare = json.optJSONObject("cloudflare")?.let(Cloudflare::parse),
                nat = json.textOrNull("nat")?.let { Nat.valueOf(it.uppercase()) },
                servers = json.getString("servers"),
                serversInvalid = json.textOrNull("servers_invalid"),
            )
        }
    }
}

/** An address on the local network; one not [shown] is kept from the devices the host tells where it is. */
data class Address(val ip: String, val shown: Boolean)

/** What the network lets through; one that [strains] could be better. */
enum class Nat(val rating: Int, val detail: Int, val strains: Boolean) {
    OPEN(R.string.nat_open, R.string.nat_open_detail, false),
    CONE(R.string.nat_cone, R.string.nat_cone_detail, false),
    SYMMETRIC(R.string.nat_symmetric, R.string.nat_symmetric_detail, true),
    BLOCKED(R.string.nat_blocked, R.string.nat_blocked_detail, true),
    UNKNOWN(R.string.nat_unknown, R.string.nat_unknown_detail, true),
}

/** What went wrong with Tailscale or Cloudflare: the [error], and its [detail] in the service's words or the log's. */
data class Failure(val error: String, val detail: String) {
    companion object {
        fun parse(json: JSONObject) = Failure(json.getString("error"), json.getString("detail"))
    }
}

fun JSONObject.textOrNull(key: String) = if (isNull(key)) null else getString(key)

private enum class Way { LOCAL_NETWORK, TAILSCALE, CLOUDFLARE, NETWORK_STATUS }

/**
 * How other devices reach this one, as the Mac and Windows hosts lay it out: the local network, Tailscale and
 * Cloudflare for other networks, and what this network lets through. Each row unfolds, one at a time.
 */
@Composable
fun ConnectionSection(host: Host, reach: Reach) {
    var open by rememberSaveable { mutableStateOf<Way?>(null) }
    // The network may be another one each time the screen comes back.
    LifecycleStartEffect(Unit) {
        host.probeNetwork()
        onStopOrDispose {}
    }
    Text(
        stringResource(R.string.connection),
        style = MaterialTheme.typography.titleSmall,
        color = MaterialTheme.colorScheme.primary,
        modifier = Modifier.padding(start = 16.dp, top = 8.dp),
    )
    Column(verticalArrangement = Arrangement.spacedBy(ListItemDefaults.SegmentedGap)) {
        val ways = Way.entries.filter { it != Way.CLOUDFLARE || reach.cloudflare != null }
        ways.forEachIndexed { index, way ->
            val shape = ListItemDefaults.segmentedShapes(index, ways.size).shape
            val toggle = { open = way.takeIf { open != way } }
            when (way) {
                Way.LOCAL_NETWORK -> LocalNetworkRow(reach.addresses, host, shape, open == way, toggle)
                Way.TAILSCALE -> TailscaleRow(reach.tailscale, host, shape, open == way, toggle)
                Way.CLOUDFLARE -> reach.cloudflare?.let { CloudflareRow(it, host, shape, open == way, toggle) }
                Way.NETWORK_STATUS -> NetworkStatusRow(reach, host, shape, open == way, toggle)
            }
        }
    }
}

@Composable
private fun LocalNetworkRow(addresses: List<Address>, host: Host, shape: Shape, open: Boolean, onToggle: () -> Unit) {
    val first = addresses.firstOrNull()?.ip
    ConnectionRow(
        title = stringResource(R.string.local_network),
        status = when {
            first == null -> stringResource(R.string.not_connected)
            addresses.size == 1 -> first
            else -> "$first +${addresses.size - 1}"
        },
        copy = first,
        mark = { Mark(R.drawable.mark_local_network, lit = first != null) },
        shape = shape,
        open = open,
        onToggle = onToggle,
    ) {
        if (addresses.isEmpty()) Detail(stringResource(R.string.no_local_network))
        // Unchecked, an address is not given to devices. The boxes stand under the title, without the room around them.
        Column(Modifier.offset(x = (-14).dp)) {
            addresses.forEach { address ->
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Checkbox(address.shown, onCheckedChange = { host.showAddress(address.ip, it) })
                    Text(address.ip, Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium, fontFamily = FontFamily.Monospace)
                    CopyButton(address.ip)
                }
            }
        }
    }
}

@Composable
private fun NetworkStatusRow(reach: Reach, host: Host, shape: Shape, open: Boolean, onToggle: () -> Unit) {
    val context = LocalContext.current
    val nat = reach.nat
    val relays = reach.tailscale is Tailscale.On || reach.cloudflare?.phase == CloudflarePhase.ON
    // With neither on, only the local network reaches this device, whatever the network lets through.
    val lanOnly = !relays && (nat == Nat.OPEN || nat == Nat.CONE || nat == Nat.SYMMETRIC)
    val strains = nat?.strains == true && !lanOnly
    ConnectionRow(
        title = stringResource(R.string.network_status),
        status = stringResource(if (lanOnly) R.string.reach_lan_only else nat?.rating ?: R.string.nat_probing),
        warning = strains,
        mark = { Icon(painterResource(R.drawable.hub), null, tint = MaterialTheme.colorScheme.onSurfaceVariant) },
        shape = shape,
        open = open,
        onToggle = onToggle,
    ) {
        nat?.let { Detail(stringResource(if (lanOnly) R.string.reach_lan_only_detail else it.detail)) }
        Actions {
            if (strains) TextButton(onClick = { openTab(context, NAT_HELP) }) { Text(stringResource(R.string.nat_improve)) }
            OutlinedButton(onClick = host::probeNetwork, enabled = nat != null) { Text(stringResource(R.string.nat_probe_again)) }
        }
        Servers(reach, host)
    }
}

/** The STUN and TURN servers of the person's own. */
@Composable
private fun Servers(reach: Reach, host: Host) {
    var text by remember(reach.servers) { mutableStateOf(reach.servers) }
    OutlinedTextField(
        text,
        onValueChange = { text = it },
        modifier = Modifier.fillMaxWidth(),
        label = { Text(stringResource(R.string.servers)) },
        supportingText = {
            Text(reach.serversInvalid?.let { stringResource(R.string.servers_invalid, it) } ?: stringResource(R.string.servers_hint))
        },
        isError = reach.serversInvalid != null,
        textStyle = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
        keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, keyboardType = KeyboardType.Uri),
        minLines = 2,
    )
    Actions {
        OutlinedButton(onClick = { host.setServers(text) }, enabled = text != reach.servers) { Text(stringResource(R.string.save)) }
    }
}

/** A way to reach this device: its mark, name and status, and [details] under them once unfolded. */
@Composable
fun ConnectionRow(
    title: String,
    status: String,
    mark: @Composable () -> Unit,
    shape: Shape,
    open: Boolean,
    onToggle: () -> Unit,
    warning: Boolean = false,
    /** What can be copied without unfolding the row. */
    copy: String? = null,
    details: @Composable ColumnScope.() -> Unit,
) {
    val turn by animateFloatAsState(if (open) 180f else 0f)
    Surface(Modifier.fillMaxWidth(), shape = shape, color = MaterialTheme.colorScheme.surfaceBright) {
        Column {
            ListItem(
                modifier = Modifier.clickable(
                    onClickLabel = stringResource(if (open) R.string.hide_details else R.string.show_details),
                    onClick = onToggle,
                ),
                leadingContent = mark,
                supportingContent = {
                    Text(
                        status,
                        color = if (warning) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                },
                trailingContent = {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        copy?.let { CopyButton(it) }
                        Icon(painterResource(R.drawable.keyboard_arrow_down), null, Modifier.rotate(turn))
                    }
                },
                colors = ListItemDefaults.colors(containerColor = Color.Transparent),
            ) { Text(title) }
            AnimatedVisibility(open) {
                // Under the title, past the mark.
                Column(
                    Modifier.fillMaxWidth().padding(start = 52.dp, end = 16.dp, bottom = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                    content = details,
                )
            }
        }
    }
}

/** A way's mark, faint and nearly grey while it is not up, as on the other hosts. One without colours takes a [tint]. */
@Composable
fun Mark(mark: Int, lit: Boolean, tint: Color? = null) = Image(
    painterResource(mark),
    null,
    Modifier.size(24.dp),
    alpha = if (lit) 1f else 0.45f,
    colorFilter = tint?.let { ColorFilter.tint(it) }
        ?: ColorFilter.colorMatrix(ColorMatrix().apply { setToSaturation(0.25f) }).takeIf { !lit },
)

@Composable
fun Detail(text: String, warning: Boolean = false) = Text(
    text,
    style = MaterialTheme.typography.bodyMedium,
    color = if (warning) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
)

/** What is under way. */
@Composable
fun Waiting(text: String) {
    Row(horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
        CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
        Detail(text)
    }
}

/** A row's buttons, at its end. */
@Composable
fun Actions(buttons: @Composable () -> Unit) =
    FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End)) { buttons() }

@Composable
fun CopyButton(value: String) {
    val context = LocalContext.current
    IconButton(
        onClick = { context.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText(null, value)) },
    ) { Icon(painterResource(R.drawable.content_copy), stringResource(R.string.copy_value, value), Modifier.size(20.dp)) }
}

/** The page the other hosts send to as well. */
private const val NAT_HELP = "https://pinnace.app/help/network"
