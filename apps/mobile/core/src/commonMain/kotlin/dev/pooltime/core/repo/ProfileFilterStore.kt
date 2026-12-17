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
 * list and the new-session form (which defaults to it).
 */
class ProfileFilterStore(private val prefs: Preferences, private val credentials: StateFlow<Credentials?>) {
    /** Bumped on every change, so [filter] re-reads. */
    private val changes = MutableStateFlow(0)

    /** Not joined (previews and tests) keeps it under an empty server. */
    private fun key(server: String?) = "profile.filter.${server.orEmpty()}"

    private fun load(server: String?): ProfileFilter {
        val id = prefs.get(key(server))?.takeIf { it.isNotEmpty() }
        return if (id == null) ProfileFilter.All else ProfileFilter.Only(id)
    }

    /** The current fleet's choice; All before one is made. */
    fun current(): ProfileFilter = load(credentials.value?.server)

    val filter: Flow<ProfileFilter> = combine(credentials, changes) { c, _ -> load(c?.server) }.distinctUntilChanged()

    fun set(f: ProfileFilter) {
        prefs.set(key(credentials.value?.server), (f as? ProfileFilter.Only)?.id)
        changes.value++
    }

    /** Forgets the current fleet's choice (leaving it). */
    fun forget() {
        prefs.set(key(credentials.value?.server), null)
        changes.value++
    }
}
