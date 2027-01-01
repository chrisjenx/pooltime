package dev.pooltime.ui.screens

import dev.pooltime.core.util.webLink
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.InputChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.foundation.interaction.collectIsDraggedAsState
import androidx.compose.material3.SmallFloatingActionButton
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import dev.pooltime.ui.components.focusOnShow
import dev.pooltime.ui.components.ComposerField
import dev.pooltime.ui.components.ComposerActions
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.widthIn
import dev.pooltime.ui.components.FullScreenEditor
import dev.pooltime.ui.components.TabletopSplit
import dev.pooltime.ui.components.imeVisible
import dev.pooltime.ui.components.rememberComposerFocus
import kotlinx.coroutines.launch
import androidx.compose.ui.Alignment
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.background
import androidx.compose.material.icons.filled.Search
import dev.pooltime.ui.components.BackPress
import dev.pooltime.ui.theme.LocalStatusColors
import dev.pooltime.ui.theme.Spacing
import dev.pooltime.ui.components.barHeight
import dev.pooltime.ui.components.bottomContentPadding
import dev.pooltime.ui.components.scaffoldTopAndSides
import androidx.compose.foundation.horizontalScroll
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.pooltime.core.chat.ChatMessage
import dev.pooltime.core.chat.MessageStatus
import dev.pooltime.core.sessions.age
import dev.pooltime.core.util.nowMs
import dev.pooltime.core.vm.ChatAccess
import dev.pooltime.core.vm.ChatListViewModel
import dev.pooltime.core.vm.ChatViewModel
import dev.pooltime.ui.components.CenteredMessage
import dev.pooltime.ui.components.LinkHandler
import dev.pooltime.ui.components.MarkdownText
import dev.pooltime.ui.components.rememberHaptics
import dev.pooltime.ui.components.FleetLinkBanner
import dev.pooltime.ui.platform.DictateButton
import dev.pooltime.ui.platform.rememberImagePicker
import dev.pooltime.ui.platform.rememberShare
import org.koin.compose.viewmodel.koinViewModel
import org.koin.core.parameter.parametersOf

@Composable
fun ChatListScreen(selectedId: String? = null, onOpen: (String) -> Unit) {
    val vm: ChatListViewModel = koinViewModel()
    val access by vm.access.collectAsStateWithLifecycle()
    val list by vm.conversations.collectAsStateWithLifecycle()
    val query by vm.query.collectAsStateWithLifecycle()
    var searching by rememberSaveable { mutableStateOf(false) }
    var menuFor by remember { mutableStateOf<String?>(null) }
    var renaming by remember { mutableStateOf<Pair<String, String>?>(null) }
    val haptics = rememberHaptics()
    LaunchedEffect(access) { if (access == ChatAccess.Ok) vm.loadModels() }
    // Back closes the search first (D49).
    BackPress(enabled = searching) {
        searching = false
        vm.setQuery("")
    }
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Chat") },
                actions = {
                    if (access == ChatAccess.Ok) {
                        IconButton(onClick = {
                            searching = !searching
                            if (!searching) vm.setQuery("")
                        }) { Icon(Icons.Default.Search, "Search chats") }
                    }
                },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        floatingActionButton = {
            if (access == ChatAccess.Ok) {
                ExtendedFloatingActionButton(onClick = { haptics.tap(); onOpen(vm.newConversation()) }, icon = { Icon(Icons.Default.Add, null) }, text = { Text("New chat") })
            }
        },
    ) { pad ->
        Column(Modifier.scaffoldTopAndSides(pad).fillMaxSize()) {
            FleetLinkBanner()
            if (searching) {
                OutlinedTextField(
                    value = query,
                    onValueChange = vm::setQuery,
                    placeholder = { Text("Search titles and messages") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth().padding(horizontal = Spacing.edge, vertical = Spacing.xs).focusOnShow(),
                )
            }
            Box(Modifier.fillMaxSize()) {
                when {
                    access is ChatAccess.Unavailable -> CenteredMessage("Chat needs an admin code", (access as ChatAccess.Unavailable).reason)
                    list.isEmpty() && query.isNotBlank() -> CenteredMessage("No matches", "No conversation mentions “$query”.")
                    list.isEmpty() -> CenteredMessage("No conversations yet", "Chat with Claude through your pool. Conversations stay on this device.")
                    // The last conversation scrolls above the FAB and the navigation bar.
                    else -> LazyColumn(contentPadding = bottomContentPadding(pad, Spacing.fabClearance)) {
                        items(list, key = { it.id }) { c ->
                            Box(Modifier.animateItem()) {
                                @OptIn(ExperimentalFoundationApi::class)
                                Column(
                                    Modifier.fillMaxWidth()
                                        .background(if (c.id == selectedId) LocalStatusColors.current.selected else androidx.compose.ui.graphics.Color.Transparent)
                                        .combinedClickable(onClick = { onOpen(c.id) }, onLongClick = { haptics.confirm(); menuFor = c.id })
                                        .padding(horizontal = 20.dp, vertical = 14.dp),
                                ) {
                                    Row(verticalAlignment = Alignment.CenterVertically) {
                                        if (c.pinned) {
                                            dev.pooltime.ui.components.Pill("Pinned", MaterialTheme.colorScheme.primary)
                                            Spacer(Modifier.width(8.dp))
                                        }
                                        Text(c.title, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                                        Spacer(Modifier.width(Spacing.s))
                                        Text(age(nowMs(), c.updatedAt), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1)
                                    }
                                    Text(c.model, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                }
                                DropdownMenu(menuFor == c.id, { menuFor = null }) {
                                    DropdownMenuItem(text = { Text(if (c.pinned) "Unpin" else "Pin to top") }, onClick = { vm.setPinned(c.id, !c.pinned); menuFor = null })
                                    DropdownMenuItem(text = { Text("Rename") }, onClick = { renaming = c.id to c.title; menuFor = null })
                                    DropdownMenuItem(text = { Text("Delete", color = MaterialTheme.colorScheme.error) }, onClick = { vm.delete(c.id); menuFor = null })
                                }
                            }
                            HorizontalDivider(Modifier.padding(start = 20.dp))
                        }
                    }
                }
            }
        }
    }
    renaming?.let { (id, title) ->
        var name by remember(id) { mutableStateOf(title) }
        AlertDialog(
            onDismissRequest = { renaming = null },
            title = { Text("Rename conversation") },
            text = { OutlinedTextField(name, { name = it }, label = { Text("Name") }, singleLine = true) },
            confirmButton = {
                TextButton(enabled = name.isNotBlank(), onClick = { vm.rename(id, name.trim()); renaming = null }) { Text("Rename") }
            },
            dismissButton = { TextButton(onClick = { renaming = null }) { Text("Cancel") } },
        )
    }
}

@Composable
fun ChatScreen(conversationId: String, onBack: () -> Unit) {
    val vm: ChatViewModel = koinViewModel(key = conversationId) { parametersOf(conversationId) }
    val messages by vm.messages.collectAsStateWithLifecycle()
    val streaming by vm.streaming.collectAsStateWithLifecycle()
    val draft by vm.draft.collectAsStateWithLifecycle()
    val conv by vm.conversation.collectAsStateWithLifecycle()
    val models by vm.models.collectAsStateWithLifecycle()
    val haptics = rememberHaptics()
    val uri = LocalUriHandler.current
    val links = remember { LinkHandler { t -> webLink(t)?.let { runCatching { uri.openUri(it) } } } }
    val pickImage = rememberImagePicker { vm.addImage(it.base64) }
    val focus = rememberComposerFocus()
    val pick = {
        focus.leave()
        pickImage()
    }
    var modelMenu by remember { mutableStateOf(false) }
    val list = rememberLazyListState()
    // The box's own text and cursor; the ViewModel keeps (and saves) the draft text (D53).
    var box by remember { mutableStateOf(TextFieldValue(draft.draft, TextRange(draft.draft.length))) }
    LaunchedEffect(draft.draft) {
        if (draft.draft != box.text) box = TextFieldValue(draft.draft, TextRange(draft.draft.length))
    }
    val typing = imeVisible()
    LaunchedEffect(Unit) { vm.loadModels() }
    // Follow the answer as it grows while the user is at the bottom; scrolled up, a "Jump to latest"
    // button brings them back instead of yanking the list.
    var follow by rememberSaveable { mutableStateOf(true) }
    val dragged by list.interactionSource.collectIsDraggedAsState()
    LaunchedEffect(dragged) { if (dragged && list.canScrollForward) follow = false }
    LaunchedEffect(list) { snapshotFlow { list.canScrollForward || list.layoutInfo.totalItemsCount == 0 }.collect { if (!it) follow = true } }
    LaunchedEffect(messages.size, streaming?.text?.length?.div(200)) {
        if (follow && messages.isNotEmpty()) list.animateScrollToItem(messages.size - 1, scrollOffset = Int.MAX_VALUE / 2)
    }
    val scope = rememberCoroutineScope()
    val composer: @Composable (Modifier) -> Unit = { mod ->
        ChatComposer(
            value = box,
            onValue = { box = it; vm.setDraft(it.text) },
            images = draft.images.size,
            onRemoveImage = vm::removeImage,
            onAttach = pick,
            editing = draft.editing,
            onCancelEdit = vm::cancelEdit,
            streaming = streaming != null,
            onStop = { haptics.confirm(); vm.stop() },
            onSend = { haptics.confirm(); follow = true; vm.send() },
            modifier = mod,
            focus = focus,
            extra = {
                // The model, next to attach: the top bar's model line goes while typing.
                if (typing) {
                    Box {
                        TextButton(onClick = { modelMenu = true }, modifier = Modifier.widthIn(max = 180.dp)) {
                            Text(conv?.model.orEmpty(), style = MaterialTheme.typography.labelMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                        ModelMenu(modelMenu, models, onPick = { vm.setModel(it); modelMenu = false }, onDismiss = { modelMenu = false })
                    }
                }
            },
        )
    }
    val screen: @Composable (Boolean) -> Unit = { withComposer ->
        Scaffold(
            topBar = {
                Column {
                    TopAppBar(
                        title = {
                            Column {
                                Text(conv?.title ?: "Chat", maxLines = 1, overflow = TextOverflow.Ellipsis)
                                // Compact while typing (D52): the model line goes, the bar shrinks.
                                if (!typing) {
                                    Box {
                                        Row(Modifier.padding(top = 2.dp).combinedClickableCompat { modelMenu = true }, verticalAlignment = Alignment.CenterVertically) {
                                            Text(conv?.model ?: "", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
                                            Icon(Icons.Default.ArrowDropDown, "Model", Modifier.size(18.dp), tint = MaterialTheme.colorScheme.primary)
                                        }
                                        ModelMenu(modelMenu, models, onPick = { vm.setModel(it); modelMenu = false }, onDismiss = { modelMenu = false })
                                    }
                                }
                            }
                        },
                        navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") } },
                        // Tall enough for the title and the model line at any font scale.
                        expandedHeight = barHeight(lines = if (typing) 1 else 2, compact = typing),
                        colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
                    )
                    if (!typing) FleetLinkBanner()
                }
            },
            bottomBar = { if (withComposer) composer(Modifier) },
        ) { pad ->
            if (messages.isEmpty()) {
                Box(Modifier.padding(pad).fillMaxSize()) { CenteredMessage("Ask anything", "Answers stream from your pool's accounts.") }
                return@Scaffold
            }
            val lastUser = messages.lastOrNull { it.role == "user" }?.id
            val lastAssistant = messages.lastOrNull()?.takeIf { it.role == "assistant" }?.id
            Box(Modifier.padding(pad).fillMaxSize()) {
                LazyColumn(state = list, contentPadding = PaddingValues(horizontal = 16.dp, vertical = 8.dp), modifier = Modifier.fillMaxSize()) {
                    items(messages, key = { it.id }, contentType = { it.role }) { m ->
                        val live = streaming?.takeIf { it.messageId == m.id }
                        MessageRow(
                            m, live?.text, links,
                            canEdit = m.id == lastUser && streaming == null,
                            canRegenerate = m.id == lastAssistant && streaming == null,
                            onEdit = vm::editLast,
                            onRegenerate = vm::regenerate,
                            onQuote = { quoted -> box = quoteInto(box, quoted).also { vm.setDraft(it.text) } },
                        )
                    }
                }
                if (!follow) {
                    SmallFloatingActionButton(
                        onClick = {
                            follow = true
                            scope.launch { list.animateScrollToItem(messages.size - 1, scrollOffset = Int.MAX_VALUE / 2) }
                        },
                        modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 12.dp),
                    ) { Text("  Jump to latest ↓  ", style = MaterialTheme.typography.labelLarge) }
                }
            }
        }
    }
    TabletopSplit(normal = { screen(true) }, top = { screen(false) }, bottom = { composer(Modifier.fillMaxSize()) })
}

/** [box] with [quoted] added as a markdown quote above the cursor's paragraph, ready to reply to. */
private fun quoteInto(box: TextFieldValue, quoted: String): TextFieldValue {
    val text = dev.pooltime.core.markdown.quoteReply(box.text, quoted)
    return TextFieldValue(text, TextRange(text.length))
}

@OptIn(ExperimentalFoundationApi::class)
private fun Modifier.combinedClickableCompat(onClick: () -> Unit) = this.combinedClickable(onClick = onClick)

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun MessageRow(
    m: ChatMessage,
    liveText: String?,
    links: LinkHandler,
    canEdit: Boolean,
    canRegenerate: Boolean,
    onEdit: () -> Unit,
    onRegenerate: () -> Unit,
    onQuote: (String) -> Unit,
) {
    val clipboard = LocalClipboardManager.current
    val share = rememberShare()
    var menu by remember { mutableStateOf(false) }
    var selecting by remember { mutableStateOf(false) }
    val text = liveText ?: m.text
    if (selecting) {
        // The raw text, selectable a word at a time (the rendered markdown selects poorly).
        AlertDialog(
            onDismissRequest = { selecting = false },
            title = { Text("Select text") },
            text = {
                androidx.compose.foundation.text.selection.SelectionContainer {
                    Text(text, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.heightIn(max = 420.dp).verticalScroll(rememberScrollState()))
                }
            },
            confirmButton = { TextButton(onClick = { selecting = false }) { Text("Done") } },
        )
    }
    Box(Modifier.fillMaxWidth().padding(vertical = 6.dp), contentAlignment = if (m.role == "user") Alignment.CenterEnd else Alignment.CenterStart) {
        val mod = Modifier.combinedClickable(onClick = {}, onLongClick = { menu = true })
        if (m.role == "user") {
            Surface(shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.primaryContainer, modifier = mod.widthIn(max = 330.dp)) {
                Column(Modifier.padding(horizontal = 14.dp, vertical = 10.dp)) {
                    if (m.images.isNotEmpty()) Text(if (m.images.size == 1) "1 image" else "${m.images.size} images", style = MaterialTheme.typography.labelMedium)
                    Text(text, style = MaterialTheme.typography.bodyLarge, color = MaterialTheme.colorScheme.onPrimaryContainer)
                }
            }
        } else {
            Column(mod.fillMaxWidth()) {
                if (text.isEmpty() && liveText != null) CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                else MarkdownText(text, links)
                when (m.status) {
                    MessageStatus.Error -> Text(m.error ?: "The answer failed.", style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                    MessageStatus.Stopped -> Text("Stopped", style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    else -> {}
                }
            }
        }
        DropdownMenu(menu, { menu = false }) {
            DropdownMenuItem(text = { Text("Copy") }, onClick = { clipboard.setText(AnnotatedString(text)); menu = false })
            DropdownMenuItem(text = { Text("Share") }, onClick = { share(text); menu = false })
            if (canEdit) DropdownMenuItem(text = { Text("Edit and resend") }, onClick = { onEdit(); menu = false })
            if (canRegenerate) DropdownMenuItem(text = { Text("Regenerate") }, onClick = { onRegenerate(); menu = false })
            DropdownMenuItem(text = { Text("Quote in reply") }, onClick = { onQuote(text); menu = false })
            DropdownMenuItem(text = { Text("Select text") }, onClick = { selecting = true; menu = false })
        }
    }
}

@Composable
private fun ChatComposer(
    value: TextFieldValue,
    onValue: (TextFieldValue) -> Unit,
    images: Int,
    onRemoveImage: (Int) -> Unit,
    onAttach: () -> Unit,
    editing: Boolean,
    onCancelEdit: () -> Unit,
    streaming: Boolean,
    onStop: () -> Unit,
    onSend: () -> Unit,
    modifier: Modifier = Modifier,
    extra: @Composable RowScope.() -> Unit = {},
    focus: dev.pooltime.ui.components.ComposerFocus? = null,
) {
    var expanded by rememberSaveable { mutableStateOf(false) }
    val canSend = value.text.isNotBlank() || images > 0
    Surface(color = MaterialTheme.colorScheme.surfaceContainer, tonalElevation = 2.dp, modifier = modifier) {
        // Clear of the navigation bar, the keyboard and a landscape cutout (safeDrawing is all three).
        Column(Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom))) {
            if (editing || images > 0) {
                // Scrolls sideways: "Editing…" and four image chips do not fit a phone's width.
                Row(
                    Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = Spacing.m).padding(top = Spacing.xs),
                    horizontalArrangement = Arrangement.spacedBy(Spacing.s),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (editing) {
                        Text("Editing your last message", style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.Medium)
                        TextButton(onClick = onCancelEdit) { Text("Cancel") }
                    }
                    repeat(images) { i ->
                        InputChip(false, { onRemoveImage(i) }, { Text("Image ${i + 1}") }, trailingIcon = { Icon(Icons.Default.Close, "Remove", Modifier.size(16.dp)) })
                    }
                }
            }
            // The field takes the whole width; the buttons sit in a slim row under it (D52).
            ComposerField(value, onValue, "Message Claude", enabled = true, onExpand = { expanded = true }, focus = focus)
            ComposerActions(
                start = {
                    IconButton(onClick = onAttach) { Icon(Icons.Default.Add, "Attach a photo") }
                    if (value.text.isBlank()) DictateButton(value, onValue)
                    extra()
                },
                end = {
                    if (streaming) {
                        FilledIconButton(onClick = onStop, modifier = Modifier.size(40.dp).semantics { contentDescription = "Stop" }) { Box(Modifier.size(14.dp).padding(1.dp)) { Surface(color = MaterialTheme.colorScheme.onPrimary, modifier = Modifier.fillMaxSize()) {} } }
                    } else {
                        FilledIconButton(onClick = onSend, enabled = canSend, modifier = Modifier.size(40.dp)) { Icon(Icons.AutoMirrored.Filled.Send, "Send", Modifier.size(20.dp)) }
                    }
                },
            )
        }
    }
    if (expanded) {
        FullScreenEditor("Message", value, onValue, canSend && !streaming, onSend = { expanded = false; onSend() }, onClose = { expanded = false })
    }
}

/** The model picker's menu: the pool's models, or why there are none. */
@Composable
private fun ModelMenu(open: Boolean, models: dev.pooltime.core.vm.ModelsUi, onPick: (String) -> Unit, onDismiss: () -> Unit) {
    DropdownMenu(open, onDismiss) {
        when {
            models.loading -> DropdownMenuItem(text = { Text("Loading models…") }, onClick = {})
            models.error != null -> DropdownMenuItem(text = { Text(models.error!!) }, onClick = onDismiss)
            else -> models.models.forEach { m ->
                DropdownMenuItem(text = { Text(m.displayName.ifBlank { m.id }) }, onClick = { onPick(m.id) })
            }
        }
    }
}
