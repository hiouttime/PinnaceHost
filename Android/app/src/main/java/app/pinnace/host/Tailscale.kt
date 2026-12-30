package app.pinnace.host

import androidx.activity.ComponentActivity
import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedSecureTextField
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import org.json.JSONException
import org.json.JSONObject

/** The host's own Tailscale node. [On.connected] is false while the tailnet reconnects. */
sealed interface Tailscale : SignsIn {
    val failure: Failure?
    override val signingIn get() = this is SigningIn
    override val page: String? get() = null

    data class Off(override val failure: Failure?) : Tailscale
    /** [page] is null before the server gave it, and again once the person signed in there. */
    data class SigningIn(override val page: String?) : Tailscale {
        override val failure get() = null
    }
    data class On(
        val connected: Boolean,
        val account: String,
        val ip: String,
        val devicesOnline: Int,
        override val failure: Failure?,
    ) : Tailscale

    companion object {
        fun parse(json: JSONObject): Tailscale {
            val failure = json.optJSONObject("failure")?.let(Failure::parse)
            return when (val phase = json.getString("phase")) {
                "off" -> Off(failure)
                "signing_in" -> SigningIn(json.textOrNull("page"))
                "on" -> On(
                    connected = json.getBoolean("connected"),
                    account = json.getString("account"),
                    ip = json.getString("ip"),
                    devicesOnline = json.getInt("devices_online"),
                    failure = failure,
                )
                else -> throw JSONException("Unknown Tailscale phase $phase")
            }
        }
    }
}

@Composable
fun TailscaleRow(tailscale: Tailscale, host: Host, shape: Shape, open: Boolean, onToggle: () -> Unit) {
    val activity = LocalActivity.current as ComponentActivity
    var choosingServer by remember { mutableStateOf(false) }
    fun signIn(server: String? = null, authKey: String? = null) {
        host.tailscaleSignIn(server, authKey)
        SignInPage.follow(activity, Reach::tailscale)
    }
    val on = tailscale as? Tailscale.On
    ConnectionRow(
        title = stringResource(R.string.tailscale),
        status = when (tailscale) {
            is Tailscale.Off -> stringResource(if (tailscale.failure == null) R.string.not_connected else R.string.error)
            is Tailscale.SigningIn -> stringResource(R.string.connecting)
            is Tailscale.On -> if (tailscale.connected) online(tailscale.devicesOnline) else stringResource(R.string.reconnecting)
        },
        warning = tailscale.failure != null || on?.connected == false,
        mark = { Mark(R.drawable.mark_tailscale, lit = tailscale.signingIn || on?.connected == true, tint = MaterialTheme.colorScheme.onSurface) },
        shape = shape,
        open = open || tailscale.signingIn,
        onToggle = onToggle,
    ) {
        Detail(stringResource(R.string.tailscale_hint))
        when (tailscale) {
            is Tailscale.Off -> {
                tailscale.failure?.let { Detail(tailscaleFailure(it), warning = true) }
                Actions {
                    TextButton(onClick = { choosingServer = true }) { Text(stringResource(R.string.custom_server)) }
                    Button(onClick = { signIn() }) { Text(stringResource(R.string.sign_in)) }
                }
            }
            is Tailscale.SigningIn -> {
                Waiting(stringResource(if (tailscale.page == null) R.string.connecting else R.string.waiting_for_browser))
                Actions {
                    TextButton(onClick = host::tailscaleSignOut) { Text(stringResource(R.string.cancel)) }
                    if (tailscale.page != null) {
                        OutlinedButton(onClick = { SignInPage.follow(activity, Reach::tailscale) }) { Text(stringResource(R.string.reopen_page)) }
                    }
                }
            }
            is Tailscale.On -> {
                if (tailscale.ip.isNotEmpty()) {
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                        Detail(stringResource(R.string.node_ip))
                        Text(
                            tailscale.ip,
                            style = MaterialTheme.typography.bodyMedium,
                            fontFamily = FontFamily.Monospace,
                            modifier = Modifier.weight(1f),
                        )
                        CopyButton(tailscale.ip)
                    }
                }
                Detail(if (tailscale.connected) tailscale.account else stringResource(R.string.reconnecting))
                tailscale.failure?.let { Detail(tailscaleFailure(it), warning = true) }
                Actions { OutlinedButton(onClick = host::tailscaleSignOut) { Text(stringResource(R.string.sign_out)) } }
            }
        }
    }
    if (choosingServer) {
        CustomServerDialog(
            onDismiss = { choosingServer = false },
            onSignIn = { server, authKey ->
                choosingServer = false
                signIn(server, authKey)
            },
        )
    }
}

/** A control server of the person's own, such as Headscale, and a key to sign in with instead of a page. */
@Composable
private fun CustomServerDialog(onDismiss: () -> Unit, onSignIn: (server: String?, authKey: String?) -> Unit) {
    val server = rememberTextFieldState()
    // Not saved with the screen's state, as it lets a device into the tailnet.
    val authKey = remember { TextFieldState() }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.custom_server_title)) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                OutlinedTextField(
                    server,
                    label = { Text(stringResource(R.string.control_server)) },
                    supportingText = { Text(stringResource(R.string.control_server_hint)) },
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri),
                    lineLimits = TextFieldLineLimits.SingleLine,
                )
                OutlinedSecureTextField(authKey, label = { Text(stringResource(R.string.auth_key)) })
            }
        },
        confirmButton = {
            TextButton(onClick = { onSignIn(server.text.trim().toString().ifEmpty { null }, authKey.text.trim().toString().ifEmpty { null }) }) {
                Text(stringResource(if (authKey.text.isBlank()) R.string.sign_in else R.string.sign_in_with_key))
            }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(stringResource(R.string.cancel)) } },
    )
}

@Composable
private fun tailscaleFailure(failure: Failure) = when (failure.error) {
    "node_removed" -> stringResource(R.string.tailscale_node_removed)
    "key_expired" -> stringResource(R.string.tailscale_key_expired)
    "no_login_link" -> stringResource(R.string.tailscale_no_login_link)
    "login_timed_out" -> stringResource(R.string.tailscale_login_timed_out)
    "login_ended" -> stringResource(R.string.tailscale_login_ended)
    "bad_state" -> stringResource(R.string.tailscale_bad_state, failure.detail)
    "refused" -> stringResource(R.string.tailscale_refused, failure.detail)
    else -> stringResource(R.string.tailscale_other, failure.detail)
}
