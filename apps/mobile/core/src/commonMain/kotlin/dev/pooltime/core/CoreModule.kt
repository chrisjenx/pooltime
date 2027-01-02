package dev.pooltime.core

import dev.pooltime.core.net.FleetApi
import dev.pooltime.core.net.fleetHttpEngine
import dev.pooltime.core.repo.ConnectionRepository
import dev.pooltime.core.repo.FleetApiFactory
import dev.pooltime.core.repo.SessionsRepository
import dev.pooltime.core.repo.SettingsRepository
import dev.pooltime.core.store.CredentialStore
import dev.pooltime.core.store.Preferences
import dev.pooltime.core.util.debugLog
import dev.pooltime.core.vm.NewSessionViewModel
import dev.pooltime.core.vm.OnboardingViewModel
import dev.pooltime.core.vm.ChatListViewModel
import dev.pooltime.core.vm.FileViewerViewModel
import dev.pooltime.core.vm.SessionDetailViewModel
import dev.pooltime.core.vm.SessionsViewModel
import dev.pooltime.core.vm.SettingsViewModel
import dev.pooltime.core.vm.WeightsViewModel
import dev.pooltime.core.vm.PoolViewModel
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.map
import dev.pooltime.core.tunnel.TunnelSessionFactory
import dev.pooltime.core.tunnel.fleetTunnels
import dev.pooltime.core.vm.BrowserViewModel
import org.koin.core.module.Module
import org.koin.core.module.dsl.viewModel
import org.koin.core.module.dsl.viewModelOf
import org.koin.dsl.module

/** Platform bindings: a `SecureStore` (and on Android the context). */
expect fun platformModule(): Module

/** iOS: the token the Swift shell gets from Firebase; Android: none here (the app module adds FCM). */
expect fun defaultPushProvider(): dev.pooltime.core.push.PushProvider

val coreModule: Module = module {
    single { CoroutineScope(SupervisorJob() + Dispatchers.Default) }
    single { CredentialStore(get()) }
    single { Preferences(get()) }
    single<FleetApiFactory> { FleetApiFactory { server, trust, token -> FleetApi(fleetHttpEngine(trust), server, token) } }
    single { ConnectionRepository(get(), get()) }
    single { SessionsRepository(get(), get(), cache = get(), log = ::debugLog) }
    single { SettingsRepository(get()) }
    single { dev.pooltime.core.repo.NewsReader(get(), get()) }
    single { dev.pooltime.core.repo.ProfileFilterStore(get(), get<ConnectionRepository>().credentials) }
    single { dev.pooltime.core.repo.PaneWidthStore(get()) }
    single { dev.pooltime.core.repo.UpdateNoticeStore(get()) }
    single { dev.pooltime.core.notify.WaitingNotifications(get<SessionsRepository>(), get<dev.pooltime.core.repo.SettingsRepository>(), get(), get()) { get<dev.pooltime.core.push.PushRegistrar>().isRegistered() } }
    single { dev.pooltime.core.chat.ChatRepository(get(), get(), get(), get()) }
    // Drafts are written on the main thread: small rows, and one thread owns the pending map.
    // Remote push (M5b): a platform module or the Android app replaces NoPush.
    single<dev.pooltime.core.push.PushProvider> { defaultPushProvider() }
    single { dev.pooltime.core.push.InUse(get<SessionsRepository>().state, get()) { get<ConnectionRepository>().api() } }
    single { dev.pooltime.core.push.PushRegistrar(get(), get(), get(), get(), get()) }
    single { dev.pooltime.core.drafts.DraftStore(get(), CoroutineScope(SupervisorJob() + Dispatchers.Main)) }
    // On the main thread as well, as its rows are.
    single { dev.pooltime.core.outbox.Outbox(get(), get<SessionsRepository>(), CoroutineScope(SupervisorJob() + Dispatchers.Main)) }
    viewModelOf(::ChatListViewModel)
    viewModel { (id: String) -> dev.pooltime.core.vm.ChatViewModel(id, get(), get()) }
    viewModelOf(::OnboardingViewModel)
    viewModel { SessionsViewModel(get(), get(), get(), get(), get<dev.pooltime.core.lists.Assistants>().state, get(), get<dev.pooltime.core.lists.Lists>().state, get<dev.pooltime.core.lists.Assistants>().settingUp, get<dev.pooltime.core.lists.SetUps>().state, get(), get()) }
    viewModelOf(::NewSessionViewModel)
    viewModelOf(::SettingsViewModel)
    viewModelOf(::PoolViewModel)
    viewModelOf(::WeightsViewModel)
    single { dev.pooltime.core.repo.TranscriptCache(get()) { dev.pooltime.core.util.nowMs() } }
    // Rewinds outlive the session screen (one can take minutes): app-wide, like the repositories.
    single { dev.pooltime.core.rewind.Rewinds(get(), { get<ConnectionRepository>().api() }, get()) }
    // Uploads outlive the session screen too (a video takes a while on a phone's uplink).
    single { dev.pooltime.core.upload.Uploads(get(), { get<ConnectionRepository>().api() }, get()) }
    viewModel { (id: String) -> SessionDetailViewModel(id, get(), get(), get(), getOrNull(), get(), uploads = getOrNull(), outbox = get(), news = getOrNull()) }
    viewModel { (machine: String, path: String, session: String) -> FileViewerViewModel(machine, path, get(), session, getOrNull(), getOrNull()) }
    // An APK's download goes on when its screen is left (Android only: it needs AppPackages).
    single { dev.pooltime.core.update.AppDownloads(get(), get(), CoroutineScope(SupervisorJob() + Dispatchers.Main)) }
    viewModel { p -> dev.pooltime.core.vm.AppFileViewModel(p[0], p[1], p[2], p.values.getOrNull(3) as String?, get()) }
    // A session's board: answers outlive the screen (one still held goes when it is left), and are
    // kept with the drafts, on the main thread like them.
    single {
        val main = CoroutineScope(SupervisorJob() + Dispatchers.Main)
        val fleet = get<SessionsRepository>().state
        val reader = dev.pooltime.core.board.BoardReader(fleet, get(), dev.pooltime.core.board.BoardCache(get()), main)
        dev.pooltime.core.board.Boards(
            dev.pooltime.core.board.BoardAnswers(dev.pooltime.core.board.AnswerSender(get(), fleet), reader, get(), main, dev.pooltime.core.board.LastSaid(main, { dev.pooltime.core.util.nowMs() }) { id -> (get<ConnectionRepository>().api() ?: error("not joined")).lastMessage(id) }),
            reader,
            dev.pooltime.core.board.BoardPictures(get(), main),
        )
    }
    // The assistants' lists, and what their owner answers on them: on the main thread, as the drafts.
    single { dev.pooltime.core.lists.Lists(get<SessionsRepository>().state, CoroutineScope(SupervisorJob() + Dispatchers.Main), files = get()) { get<ConnectionRepository>().api() } }
    single { dev.pooltime.core.lists.ListAnswers(get<SessionsRepository>().state, get(), get(), CoroutineScope(SupervisorJob() + Dispatchers.Main)) { get<ConnectionRepository>().api() } }
    single { dev.pooltime.core.lists.Assistants(get(), get(), get<SessionsRepository>().state, get(), CoroutineScope(SupervisorJob() + Dispatchers.Main), get<dev.pooltime.core.needs.NeedAnswers>().state) }
    single {
        val typed = get<dev.pooltime.core.lists.ListAnswers>()
        dev.pooltime.core.needs.NeedAnswers(
            get<SessionsRepository>().state, get(), CoroutineScope(SupervisorJob() + Dispatchers.Main),
            // Newer words than those that went stay.
            arrived = { a -> if (a.words != null && typed.typed(a.list, a.item).trim() == a.words) typed.type(a.list, a.item, "") },
        ) { get<ConnectionRepository>().api() }
    }
    single { dev.pooltime.core.lists.Turns(get(), CoroutineScope(SupervisorJob() + Dispatchers.Main)) { get<ConnectionRepository>().api() } }
    single { dev.pooltime.core.lists.SetUps(get(), get(), CoroutineScope(SupervisorJob() + Dispatchers.Main)) { get<ConnectionRepository>().api() } }
    viewModel { (project: String, profile: String) -> dev.pooltime.core.vm.SetUpViewModel(project.ifEmpty { null }, profile.ifEmpty { null }, get<SessionsRepository>().state, get(), get(), get(), get()) }
    viewModel { (first: String, answering: Boolean) -> dev.pooltime.core.vm.AssistantViewModel(first, answering, get<SessionsRepository>().state, get(), get(), get<dev.pooltime.core.board.Boards>().pictures, get(), get(), get(), get(), { get<ConnectionRepository>().api() }) }
    single { dev.pooltime.core.repo.Presence(get(), get(), get(), CoroutineScope(SupervisorJob() + Dispatchers.Main), getOrNull(), get(), get()) }
    // Permission prompts: an answer under way outlives the screen. On the main thread, as its words' drafts are.
    single { dev.pooltime.core.prompt.Prompts(get<SessionsRepository>().state, { get<ConnectionRepository>().api() }, get(), CoroutineScope(SupervisorJob() + Dispatchers.Main)) }
    viewModel { (id: String) -> dev.pooltime.core.vm.BoardViewModel(id, get(), get(), prompts = get()) }
    single<TunnelSessionFactory> { fleetTunnels { get<ConnectionRepository>().api() } }
    single { dev.pooltime.core.tunnel.BrowserWebData(get()) }
    viewModel { (machine: String, session: String, port: Int) ->
        BrowserViewModel(machine, session, port, get<SessionsRepository>().state.map { it.snapshot }, get(), webData = get())
    }
}
