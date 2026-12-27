package app.pinnace.host

import android.app.Application
import android.content.Context

/** Holds the one [Host] the app's screen and services share, and keeps the launcher icon synced with client presence. */
class App : Application() {
    val host by lazy { Host(this) }

    override fun onCreate() {
        super.onCreate()
        LauncherIcon.watch(this)
    }
}

val Context.host get() = (applicationContext as App).host
