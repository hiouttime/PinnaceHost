package app.pinnace.host

import android.content.Context
import android.text.format.DateUtils
import androidx.activity.ComponentActivity
import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import java.text.NumberFormat
import java.time.LocalDate
import java.time.ZoneOffset
import org.json.JSONObject

/** Reaching the host through the person's own Cloudflare account. [account] is the account's name, while on. */
data class Cloudflare(
    val phase: CloudflarePhase,
    override val page: String?,
    val account: String?,
    /** Null until it was read; asked for by [Host.cloudflareUsage]. */
    val usage: CloudflareUsage?,
    val usageFailure: Failure?,
    /** What went wrong last, and at which [failedStep]. */
    val failure: Failure?,
    val failedStep: String?,
) : SignsIn {
    override val signingIn get() = phase == CloudflarePhase.SIGNING_IN

    companion object {
        fun parse(json: JSONObject): Cloudflare {
            val failure = json.optJSONObject("failure")
            return Cloudflare(
                phase = CloudflarePhase.valueOf(json.getString("phase").uppercase()),
                page = json.textOrNull("page"),
                account = json.textOrNull("account"),
                usage = json.optJSONObject("usage")?.let {
                    CloudflareUsage(
                        rowsReadToday = it.getLong("rows_read_today"),
                        rowsWrittenToday = it.getLong("rows_written_today"),
                        rowsReadThisMonth = it.getLong("rows_read_this_month"),
                        rowsWrittenThisMonth = it.getLong("rows_written_this_month"),
                        turnEgressThisMonth = it.getLong("turn_egress_this_month"),
                    )
                },
                usageFailure = json.optJSONObject("usage_failure")?.let(Failure::parse),
                failure = failure?.let(Failure::parse),
                failedStep = failure?.getString("step"),
            )
        }
    }
}

enum class CloudflarePhase { OFF, CONFIRMING, SIGNING_IN, SETTING_UP, ON, TURNING_OFF }

/** What the account used of its plan: rows of D1, and the bytes TURN sent. */
data class CloudflareUsage(
    val rowsReadToday: Long,
    val rowsWrittenToday: Long,
    val rowsReadThisMonth: Long,
    val rowsWrittenThisMonth: Long,
    val turnEgressThisMonth: Long,
)

@Composable
fun CloudflareRow(cloudflare: Cloudflare, host: Host, shape: Shape, open: Boolean, onToggle: () -> Unit) {
    val activity = LocalActivity.current as ComponentActivity
    val phase = cloudflare.phase
    val busy = phase == CloudflarePhase.SIGNING_IN || phase == CloudflarePhase.SETTING_UP || phase == CloudflarePhase.TURNING_OFF
    ConnectionRow(
        title = stringResource(R.string.cloudflare),
        status = when (phase) {
            CloudflarePhase.OFF, CloudflarePhase.CONFIRMING -> stringResource(R.string.cloudflare_off)
            CloudflarePhase.SIGNING_IN, CloudflarePhase.SETTING_UP -> stringResource(R.string.setting_up)
            CloudflarePhase.ON -> stringResource(R.string.cloudflare_on)
            CloudflarePhase.TURNING_OFF -> stringResource(R.string.turning_off)
        },
        warning = cloudflare.failure != null && (phase == CloudflarePhase.OFF || phase == CloudflarePhase.CONFIRMING),
        mark = { Mark(R.drawable.mark_cloudflare, lit = busy || phase == CloudflarePhase.ON) },
        shape = shape,
        open = open || busy,
        onToggle = onToggle,
    ) {
        Detail(stringResource(R.string.cloudflare_hint))
        // The host clears a failure when the next step starts, so it is shown in any phase.
        cloudflare.failure?.let { Detail(stepFailure(cloudflare.failedStep, cloudflareFailure(it)), warning = true) }
        when (phase) {
            CloudflarePhase.OFF, CloudflarePhase.CONFIRMING ->
                Actions { Button(onClick = host::cloudflareConfirm) { Text(stringResource(R.string.sign_in)) } }
            CloudflarePhase.SIGNING_IN -> {
                Waiting(stringResource(R.string.waiting_for_browser))
                Actions {
                    TextButton(onClick = host::cloudflareCancel) { Text(stringResource(R.string.cancel)) }
                    if (cloudflare.page != null) {
                        OutlinedButton(onClick = { SignInPage.follow(activity, Reach::cloudflare) }) { Text(stringResource(R.string.reopen_page)) }
                    }
                }
            }
            CloudflarePhase.SETTING_UP -> Waiting(stringResource(R.string.setting_up_resources))
            CloudflarePhase.ON -> Account(cloudflare, host)
            CloudflarePhase.TURNING_OFF -> Waiting(stringResource(R.string.turning_off))
        }
    }
    if (phase == CloudflarePhase.CONFIRMING) {
        PermissionsDialog(
            onCancel = host::cloudflareCancel,
            onContinue = {
                host.cloudflareTurnOn()
                SignInPage.follow(activity, Reach::cloudflare)
            },
        )
    }
}

/** The account while on: its name, what it used of its plan, and turning it off. */
@Composable
private fun Account(cloudflare: Cloudflare, host: Host) {
    val preferences = LocalContext.current.getSharedPreferences("cloudflare", Context.MODE_PRIVATE)
    var paysForWorkers by remember { mutableStateOf(preferences.getBoolean(PAYS_FOR_WORKERS, false)) }
    var menu by remember { mutableStateOf(false) }
    LifecycleStartEffect(Unit) {
        host.cloudflareUsage()
        onStopOrDispose {}
    }
    cloudflare.account?.let { Text(it, style = MaterialTheme.typography.bodyMedium) }
    cloudflare.usage?.let { usage -> meters(usage, paysForWorkers).forEach { UsageMeter(it) } }
    cloudflare.usageFailure?.let { Detail(stringResource(R.string.usage_failed, cloudflareFailure(it)), warning = true) }
    if (cloudflare.usage == null && cloudflare.usageFailure == null) Waiting(stringResource(R.string.reading_usage))
    // Cloudflare doesn't tell the app which plan the account is on, so the person does.
    Row(
        Modifier.fillMaxWidth().toggleable(paysForWorkers, role = Role.Switch) {
            paysForWorkers = it
            preferences.edit().putBoolean(PAYS_FOR_WORKERS, it).apply()
        },
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(stringResource(R.string.pays_for_workers), Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
        Switch(paysForWorkers, onCheckedChange = null)
    }
    Actions {
        Box {
            OutlinedButton(onClick = { menu = true }) { Text(stringResource(R.string.turn_off_menu)) }
            DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                DropdownMenuItem(
                    text = { Text(stringResource(R.string.turn_off)) },
                    onClick = {
                        menu = false
                        host.cloudflareTurnOff(false)
                    },
                )
                DropdownMenuItem(
                    text = { Text(stringResource(R.string.turn_off_and_delete), color = MaterialTheme.colorScheme.error) },
                    onClick = {
                        menu = false
                        host.cloudflareTurnOff(true)
                    },
                )
            }
        }
    }
}

/** [used] of what the plan includes, until it [resets], in milliseconds since 1970. */
private class Meter(val title: Int, val used: Long, val limit: Long, val resets: Long)

/** As the Mac host counts them: D1 by the day on the free plan and by the month on the paid one, TURN by the month. */
private fun meters(usage: CloudflareUsage, paysForWorkers: Boolean): List<Meter> {
    val today = LocalDate.now(ZoneOffset.UTC)
    fun start(day: LocalDate) = day.atStartOfDay(ZoneOffset.UTC).toInstant().toEpochMilli()
    val tomorrow = start(today.plusDays(1))
    val nextMonth = start(today.withDayOfMonth(1).plusMonths(1))
    val turn = Meter(R.string.usage_turn_traffic, usage.turnEgressThisMonth, 1_000_000_000_000, nextMonth)
    if (paysForWorkers) {
        return listOf(
            Meter(R.string.usage_d1_reads, usage.rowsReadThisMonth, 25_000_000_000, nextMonth),
            Meter(R.string.usage_d1_writes, usage.rowsWrittenThisMonth, 50_000_000, nextMonth),
            turn,
        )
    }
    return listOf(
        Meter(R.string.usage_d1_reads, usage.rowsReadToday, 5_000_000, tomorrow),
        Meter(R.string.usage_d1_writes, usage.rowsWrittenToday, 100_000, tomorrow),
        turn,
    )
}

@Composable
private fun UsageMeter(meter: Meter) {
    val fraction = (meter.used.toDouble() / meter.limit).coerceAtMost(1.0)
    val percent = NumberFormat.getPercentInstance()
    val soon = meter.resets - System.currentTimeMillis() < DateUtils.DAY_IN_MILLIS
    val date = DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_NO_YEAR or DateUtils.FORMAT_ABBREV_MONTH
    val resets = DateUtils.formatDateTime(LocalContext.current, meter.resets, if (soon) DateUtils.FORMAT_SHOW_TIME else date)
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(stringResource(meter.title), style = MaterialTheme.typography.bodyMedium)
        LinearProgressIndicator(
            progress = { fraction.toFloat() },
            modifier = Modifier.fillMaxWidth(),
            color = if (fraction < 0.8) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.error,
        )
        Text(
            stringResource(R.string.usage_summary, if (meter.used > 0 && fraction < 0.01) "<" + percent.format(0.01) else percent.format(fraction), resets),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}

/** What the sign-in asks of the account and what that costs, before the page opens. */
@Composable
private fun PermissionsDialog(onCancel: () -> Unit, onContinue: () -> Unit) {
    AlertDialog(
        onDismissRequest = onCancel,
        title = { Text(stringResource(R.string.permissions_intro)) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(16.dp)) {
                Permission(R.drawable.database, R.string.permission_d1_title, R.string.permission_d1_detail)
                Permission(R.drawable.call_split, R.string.permission_realtime_title, R.string.permission_realtime_detail)
                Permission(R.drawable.bar_chart, R.string.permission_account_title, R.string.permission_account_detail)
                Permission(R.drawable.autorenew, R.string.permission_offline_title, R.string.permission_offline_detail)
                HorizontalDivider()
                Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                    Icon(painterResource(R.drawable.verified_user), null, tint = FREE)
                    Text(stringResource(R.string.free_tier_summary), style = MaterialTheme.typography.bodyMedium)
                }
            }
        },
        confirmButton = { TextButton(onClick = onContinue) { Text(stringResource(R.string.continue_sign_in)) } },
        dismissButton = { TextButton(onClick = onCancel) { Text(stringResource(R.string.cancel)) } },
    )
}

@Composable
private fun Permission(icon: Int, title: Int, detail: Int) {
    Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
        Icon(painterResource(icon), null, tint = MaterialTheme.colorScheme.primary)
        Column {
            Text(stringResource(title), style = MaterialTheme.typography.titleSmall, color = MaterialTheme.colorScheme.onSurface)
            Text(stringResource(detail), style = MaterialTheme.typography.bodyMedium)
        }
    }
}

@Composable
private fun cloudflareFailure(failure: Failure) = when (failure.error) {
    "denied" -> stringResource(R.string.error_denied, failure.detail)
    "malformed" -> stringResource(R.string.error_malformed, failure.detail)
    "no_refresh_token" -> stringResource(R.string.error_no_refresh_token)
    "sign_in_expired" -> stringResource(R.string.error_sign_in_expired, failure.detail)
    "no_account" -> stringResource(R.string.error_no_account)
    "network" -> stringResource(R.string.error_unreachable, failure.detail)
    else -> failure.detail
}

/** The [problem] under the step it happened in. One that turned Cloudflare off by itself says only what went wrong. */
@Composable
private fun stepFailure(step: String?, problem: String) = when (step) {
    "turn_on" -> stringResource(R.string.turn_on_failed, problem)
    "tear_down" -> stringResource(R.string.teardown_failed, problem)
    "check" -> stringResource(R.string.check_failed, problem)
    else -> problem
}

private const val PAYS_FOR_WORKERS = "pays_for_workers"
/** The green the other hosts mark the free allowance with. */
private val FREE = Color(0xFF10B981)
