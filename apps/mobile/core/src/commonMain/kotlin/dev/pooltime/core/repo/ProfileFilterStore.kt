package dev.pooltime.core.repo

import dev.pooltime.core.sessions.ProfileFilter
import dev.pooltime.core.store.Credentials
import dev.pooltime.core.store.Preferences
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged

/**
 * The profile the session list shows, remembered per fleet (by its server's address), shared by the
 * list and the new-session form (which defaults to it). The one shown before it is remembered too, so
 * a tap on the chip flips between the last two.
 */
class ProfileFilterStore(private val prefs: Preferences, private val credentials: StateFlow<Credentials?>) {
    /** Bumped on every change, so [filter] re-reads. */
    private val changes = MutableStateFlow(0)

    /** Not joined (previews and tests) keeps it under an empty server. */
    private fun key(server: String?) = "profile.filter.${server.orEmpty()}"

    private fun previousKey(server: String?) = "profile.filter.previous.${server.orEmpty()}"

    private fun load(server: String?): ProfileFilter = decode(prefs.get(key(server)))

    /** Empty (or absent) is All, anything else a profile's id. */
    private fun decode(v: String?): ProfileFilter = v?.takeIf { it.isNotEmpty() }?.let(ProfileFilter::Only) ?: ProfileFilter.All

    private fun encode(f: ProfileFilter): String = (f as? ProfileFilter.Only)?.id.orEmpty()

    /** The current fleet's choice; All before one is made. */
    fun current(): ProfileFilter = load(credentials.value?.server)

    val filter: Flow<ProfileFilter> = combine(credentials, changes) { c, _ -> load(c?.server) }.distinctUntilChanged()

    /** The current fleet's filter before the last change; null until it has changed once. */
    fun previous(): ProfileFilter? = prefs.get(previousKey(credentials.value?.server))?.let(::decode)

    /** Shows [f]; the filter it replaces becomes [previous] (setting the same one changes nothing). */
    fun set(f: ProfileFilter) {
        val server = credentials.value?.server
        val was = load(server)
        if (was != f) prefs.set(previousKey(server), encode(was))
        prefs.set(key(server), (f as? ProfileFilter.Only)?.id)
        changes.value++
    }

    /** Forgets the current fleet's choice and the one before it (leaving it). */
    fun forget() {
        val server = credentials.value?.server
        prefs.set(key(server), null)
        prefs.set(previousKey(server), null)
        changes.value++
    }
}
