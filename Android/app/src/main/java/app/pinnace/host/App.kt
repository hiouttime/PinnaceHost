package app.pinnace.host

import android.app.Application
import android.content.Context

/** Holds the one [Host] the app's screen and services share. */
class App : Application() {
    val host by lazy { Host(this) }
}

val Context.host get() = (applicationContext as App).host
