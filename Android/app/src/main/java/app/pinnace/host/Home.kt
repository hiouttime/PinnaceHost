package app.pinnace.host

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LargeTopAppBar
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

/**
 * The app's one screen: whether the host runs and how to start it, and while it runs, the devices it trusts and the
 * pairing of new ones. With Shizuku running as the shell user the host starts through it and wireless debugging is not
 * offered, so whoever set up Shizuku does not pair twice; otherwise the app pairs with wireless debugging once.
 */
class Home : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        if (handle(intent)) return
        setContent {
            MaterialTheme(colorScheme = if (isSystemInDarkTheme()) dynamicDarkColorScheme(this) else dynamicLightColorScheme(this)) {
                HomeScreen(onBack = if (!isTaskRoot) ({ finish() }) else null)
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handle(intent)
    }

    /** Handles `pinnace-host://enable` and `pinnace-host://disable`; returns true when the activity should close at once. */
    private fun handle(intent: Intent?): Boolean =
        when (intent?.data?.takeIf { it.scheme == "pinnace-host" }?.host) {
            "disable" -> {
                KeepAlive.stop(this)
                finish()
                true
            }
            "enable" -> {
                if (host.status.value !is HostStatus.Running) startIfReady(this, lifecycleScope)
                false
            }
            else -> false
        }
}

/**
 * Starts the host immediately when Shizuku is already granted or wireless debugging is already paired with permissions;
 * returns false when first-time setup in [Home] is needed instead.
 */
fun startIfReady(
    context: Context,
    scope: CoroutineScope,
    onDone: (Boolean) -> Unit = {},
): Boolean {
    val app = context.applicationContext
    val shizuku = Shizuku.server.value
    if (shizuku.usable && shizuku.granted) {
        scope.launch {
            val up = Shizuku.start(app.host)
            if (up) KeepAlive.update(app)
            onDone(up)
        }
        return true
    }
    if (WirelessDebugging.paired(app) && hasPermissions(app)) {
        WirelessDebugging.turnOn(app)
        WirelessDebugging.start(app)
        return true
    }
    return false
}

/**
 * Notifications, where codes show and go in, and from Android 17 the local network, for mDNS: wireless debugging's
 * services and the host's own advertisement.
 */
private val PERMISSIONS = listOfNotNull(
    Manifest.permission.POST_NOTIFICATIONS,
    Manifest.permission.ACCESS_LOCAL_NETWORK.takeIf { Build.VERSION.SDK_INT >= Build.VERSION_CODES.CINNAMON_BUN },
)

fun hasPermissions(context: Context): Boolean =
    PERMISSIONS.all { context.checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun HomeScreen(onBack: (() -> Unit)?) {
    val context = LocalContext.current
    val host = context.host
    val status by host.status.collectAsStateWithLifecycle()
    val shizuku by Shizuku.server.collectAsStateWithLifecycle()
    val snackbars = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    var starting by remember { mutableStateOf(false) }
    var paired by remember { mutableStateOf(false) }
    var shizukuInstalled by remember { mutableStateOf(false) }
    // Read again each time the screen comes back, as the user may have paired or installed Shizuku meanwhile.
    LifecycleResumeEffect(Unit) {
        paired = WirelessDebugging.paired(context)
        shizukuInstalled = Shizuku.opener(context) != null
        onPauseOrDispose {}
    }

    var granted by remember { mutableStateOf<(() -> Unit)?>(null) }
    val permissions = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { results ->
        val then = granted
        granted = null
        if (results.values.all { it }) {
            then?.invoke()
            return@rememberLauncherForActivityResult
        }
        scope.launch { snackbars.showSnackbar(context.getString(R.string.permissions_needed)) }
    }
    fun withPermissions(then: () -> Unit) {
        if (hasPermissions(context)) return then()
        granted = then
        permissions.launch(PERMISSIONS.toTypedArray())
    }

    fun startWithShizuku() = scope.launch {
        if (!shizuku.granted && !Shizuku.requestPermission()) return@launch
        starting = true
        val up = Shizuku.start(host)
        starting = false
        if (!up) snackbars.showSnackbar(context.getString(R.string.start_failed))
    }

    fun pair() {
        val developer = if (Build.TYPE == "eng") 1 else 0
        if (Settings.Global.getInt(context.contentResolver, Settings.Global.DEVELOPMENT_SETTINGS_ENABLED, developer) != 0) {
            return withPermissions { WirelessDebugging.pair(context) }
        }
        scope.launch {
            val result = snackbars.showSnackbar(
                context.getString(R.string.developer_options_off),
                context.getString(R.string.about_phone),
                duration = SnackbarDuration.Long,
            )
            if (result == SnackbarResult.ActionPerformed) context.startActivity(Intent(Settings.ACTION_DEVICE_INFO_SETTINGS))
        }
    }

    val running = status as? HostStatus.Running
    LaunchedEffect(running != null, paired) {
        if (running != null) KeepAlive.update(context)
    }
    val scrollBehavior = TopAppBarDefaults.exitUntilCollapsedScrollBehavior()
    // As the system's settings lay out: groups on a container, the bar in the same colour, scrolled or not.
    val background = MaterialTheme.colorScheme.surfaceContainer
    Scaffold(
        modifier = Modifier.nestedScroll(scrollBehavior.nestedScrollConnection),
        containerColor = background,
        topBar = {
            LargeTopAppBar(
                title = { Text(stringResource(R.string.name)) },
                navigationIcon = {
                    if (onBack != null) {
                        IconButton(onClick = onBack) {
                            Icon(painterResource(R.drawable.arrow_back), stringResource(R.string.back))
                        }
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = background, scrolledContainerColor = background),
                scrollBehavior = scrollBehavior,
            )
        },
        snackbarHost = { SnackbarHost(snackbars) },
        floatingActionButton = {
            if (running != null && running.state.pairing == null) {
                ExtendedFloatingActionButton(
                    text = { Text(stringResource(R.string.add_new_device)) },
                    icon = { Icon(painterResource(R.drawable.add), null) },
                    onClick = { withPermissions { context.startForegroundService(Intent(context, PairingService::class.java)) } },
                )
            }
        },
    ) { padding ->
        Column(
            Modifier.verticalScroll(rememberScrollState()).padding(padding).padding(horizontal = 16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            ListItem(
                leadingContent = { Icon(painterResource(if (running == null) R.drawable.power_settings_new else R.drawable.check_circle), null) },
                supportingContent = running?.let { { Text(it.state.name + " · " + stringResource(it.state.via.text)) } },
                trailingContent = running?.let { { OutlinedButton(onClick = { KeepAlive.stop(context) }) { Text(stringResource(R.string.stop)) } } },
                shapes = ListItemDefaults.segmentedShapes(0, 1),
                colors = if (running == null) ListItemDefaults.segmentedColors(containerColor = MaterialTheme.colorScheme.surfaceBright) else ListItemDefaults.segmentedColors(containerColor = MaterialTheme.colorScheme.primaryContainer),
            ) {
                Text(
                    when {
                        running != null -> stringResource(R.string.status_running)
                        starting -> stringResource(R.string.starting)
                        status == HostStatus.Checking -> stringResource(R.string.status_checking)
                        else -> stringResource(R.string.status_stopped)
                    }
                )
            }

            if (status == HostStatus.Stopped && (shizuku.running || shizukuInstalled)) {
                Option(
                    stringResource(R.string.shizuku),
                    when {
                        shizuku.usable -> stringResource(R.string.shizuku_ready)
                        shizuku.running -> stringResource(R.string.shizuku_root)
                        else -> stringResource(R.string.shizuku_stopped)
                    },
                ) {
                    if (shizuku.usable) Button(onClick = { startWithShizuku() }, enabled = !starting) { Text(stringResource(R.string.shizuku_start)) }
                    if (!shizuku.running) OutlinedButton(onClick = { Shizuku.opener(context)?.let(context::startActivity) }) { Text(stringResource(R.string.shizuku_open)) }
                }
            }
            if (status == HostStatus.Stopped && !shizuku.usable) {
                Option(stringResource(R.string.wireless_debugging), stringResource(R.string.wireless_text)) {
                    if (paired) TextButton(onClick = { pair() }, enabled = !starting) { Text(stringResource(R.string.wireless_pair_again)) }
                    if (paired) Button(onClick = { withPermissions { WirelessDebugging.start(context) } }, enabled = !starting) { Text(stringResource(R.string.wireless_start)) }
                    if (!paired) Button(onClick = { pair() }, enabled = !starting) { Text(stringResource(R.string.wireless_pair)) }
                }
            }

            if (running != null) {
                running.state.pairing?.let { PairingCard(it, onCancel = host::closePairing) }
                DeviceList(running.state.devices, onRename = { device, name -> host.rename(device.key, name) }, onRemove = { host.remove(it.key) })
                ConnectionSection(host, running.state.reach, running.state.devices)
            }
            KeepAliveSection(paired, onPair = { pair() })
            UpdateFooter()
            // Clear of the floating button at the end.
            Spacer(Modifier.height(80.dp))
        }
    }
}

/** A way to start the host: what it takes, and its buttons at the end. */
@Composable
private fun Option(title: String, text: String, buttons: @Composable RowScope.() -> Unit) {
    Card(Modifier.fillMaxWidth(), colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceBright)) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            Text(text, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End), content = buttons)
        }
    }
}
