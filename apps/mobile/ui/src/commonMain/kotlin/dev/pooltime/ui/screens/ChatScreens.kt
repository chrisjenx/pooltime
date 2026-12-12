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
import androidx.compose.ui.Alignment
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
import dev.pooltime.ui.platform.rememberImagePicker
import dev.pooltime.ui.platform.rememberShare
import org.koin.compose.viewmodel.koinViewModel
import org.koin.core.parameter.parametersOf

@Composable
fun ChatListScreen(selectedId: String? = null, onOpen: (String) -> Unit) {
    val vm: ChatListViewModel = koinViewModel()
    val access by vm.access.collectAsStateWithLifecycle()
    val list by vm.conversations.collectAsStateWithLifecycle()
    var manage by remember { mutableStateOf<Pair<String, String>?>(null) }
    LaunchedEffect(access) { if (access == ChatAccess.Ok) vm.loadModels() }
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Chat") },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        floatingActionButton = {
            if (access == ChatAccess.Ok) {
                ExtendedFloatingActionButton(onClick = { onOpen(vm.newConversation()) }, icon = { Icon(Icons.Default.Add, null) }, text = { Text("New chat") })
            }
        },
    ) { pad ->
        Box(Modifier.padding(pad).fillMaxSize()) {
            when {
                access is ChatAccess.Unavailable -> CenteredMessage("Chat needs an admin code", (access as ChatAccess.Unavailable).reason)
                list.isEmpty() -> CenteredMessage("No conversations yet", "Chat with Claude through your pool. Conversations stay on this device.")
                else -> LazyColumn(contentPadding = PaddingValues(bottom = 96.dp)) {
                    items(list, key = { it.id }) { c ->
                        @OptIn(ExperimentalFoundationApi::class)
                        Column(
                            Modifier.fillMaxWidth()
                                .combinedClickable(onClick = { onOpen(c.id) }, onLongClick = { manage = c.id to c.title })
                                .padding(horizontal = 20.dp, vertical = 14.dp),
                        ) {
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Text(c.title, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                                Text(age(nowMs(), c.updatedAt), style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                            Text(c.model, style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                        HorizontalDivider(Modifier.padding(start = 20.dp))
                    }
                }
            }
        }
    }
    manage?.let { (id, title) ->
        var name by remember(id) { mutableStateOf(title) }
        AlertDialog(
            onDismissRequest = { manage = null },
            title = { Text("Conversation") },
            text = { OutlinedTextField(name, { name = it }, label = { Text("Name") }, singleLine = true) },
            confirmButton = {
                TextButton(onClick = { if (name.isNotBlank()) vm.rename(id, name.trim()); manage = null }) { Text("Rename") }
            },
            dismissButton = {
                Row {
                    TextButton(onClick = { vm.delete(id); manage = null }) { Text("Delete", color = MaterialTheme.colorScheme.error) }
                    TextButton(onClick = { manage = null }) { Text("Cancel") }
                }
            },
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
    val pick = rememberImagePicker { vm.addImage(it.base64) }
    var modelMenu by remember { mutableStateOf(false) }
    val list = rememberLazyListState()
    LaunchedEffect(Unit) { vm.loadModels() }
    // Follow the answer as it grows (and new messages), like a chat app.
    LaunchedEffect(messages.size, streaming?.text?.length?.div(200)) {
        if (messages.isNotEmpty()) list.animateScrollToItem(messages.size - 1, scrollOffset = Int.MAX_VALUE / 2)
    }
    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text(conv?.title ?: "Chat", maxLines = 1, overflow = TextOverflow.Ellipsis)
                        Box {
                            Row(Modifier.padding(top = 2.dp).combinedClickableCompat { modelMenu = true }, verticalAlignment = Alignment.CenterVertically) {
                                Text(conv?.model ?: "", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.primary)
                                Icon(Icons.Default.ArrowDropDown, "Model", Modifier.size(18.dp), tint = MaterialTheme.colorScheme.primary)
                            }
                            DropdownMenu(modelMenu, { modelMenu = false }) {
                                when {
                                    models.loading -> DropdownMenuItem(text = { Text("Loading models…") }, onClick = {})
                                    models.error != null -> DropdownMenuItem(text = { Text(models.error!!) }, onClick = { modelMenu = false })
                                    else -> models.models.forEach { m ->
                                        DropdownMenuItem(
                                            text = { Text(m.displayName.ifBlank { m.id }) },
                                            onClick = { vm.setModel(m.id); modelMenu = false },
                                        )
                                    }
                                }
                            }
                        }
                    }
                },
                navigationIcon = { IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") } },
                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background),
            )
        },
        bottomBar = {
            ChatComposer(
                text = draft.draft,
                onText = vm::setDraft,
                images = draft.images.size,
                onRemoveImage = vm::removeImage,
                onAttach = pick,
                editing = draft.editing,
                onCancelEdit = vm::cancelEdit,
                streaming = streaming != null,
                onStop = { haptics.confirm(); vm.stop() },
                onSend = { haptics.confirm(); vm.send() },
            )
        },
    ) { pad ->
        if (messages.isEmpty()) {
            Box(Modifier.padding(pad).fillMaxSize()) { CenteredMessage("Ask anything", "Answers stream from your pool's accounts.") }
            return@Scaffold
        }
        val lastUser = messages.lastOrNull { it.role == "user" }?.id
        val lastAssistant = messages.lastOrNull()?.takeIf { it.role == "assistant" }?.id
        LazyColumn(state = list, contentPadding = PaddingValues(16.dp), modifier = Modifier.padding(pad).fillMaxSize()) {
            items(messages, key = { it.id }, contentType = { it.role }) { m ->
                val live = streaming?.takeIf { it.messageId == m.id }
                MessageRow(
                    m, live?.text, links,
                    canEdit = m.id == lastUser && streaming == null,
                    canRegenerate = m.id == lastAssistant && streaming == null,
                    onEdit = vm::editLast,
                    onRegenerate = vm::regenerate,
                )
            }
        }
    }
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
) {
    val clipboard = LocalClipboardManager.current
    val share = rememberShare()
    var menu by remember { mutableStateOf(false) }
    val text = liveText ?: m.text
    Box(Modifier.fillMaxWidth().padding(vertical = 6.dp), contentAlignment = if (m.role == "user") Alignment.CenterEnd else Alignment.CenterStart) {
        val mod = Modifier.combinedClickable(onClick = {}, onLongClick = { menu = true })
        if (m.role == "user") {
            Surface(shape = MaterialTheme.shapes.large, color = MaterialTheme.colorScheme.primaryContainer, modifier = mod.widthIn(max = 330.dp)) {
                Column(Modifier.padding(horizontal = 14.dp, vertical = 10.dp)) {
                    if (m.images.isNotEmpty()) Text("${m.images.size} image(s)", style = MaterialTheme.typography.labelMedium)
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
        }
    }
}

@Composable
private fun ChatComposer(
    text: String,
    onText: (String) -> Unit,
    images: Int,
    onRemoveImage: (Int) -> Unit,
    onAttach: () -> Unit,
    editing: Boolean,
    onCancelEdit: () -> Unit,
    streaming: Boolean,
    onStop: () -> Unit,
    onSend: () -> Unit,
) {
    Surface(color = MaterialTheme.colorScheme.surfaceContainer, tonalElevation = 2.dp) {
        Column(Modifier.fillMaxWidth().navigationBarsPadding().imePadding()) {
            if (editing || images > 0) {
                Row(Modifier.padding(start = 12.dp, top = 6.dp), horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                    if (editing) {
                        Text("Editing your last message", style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.Medium)
                        TextButton(onClick = onCancelEdit) { Text("Cancel") }
                    }
                    repeat(images) { i ->
                        InputChip(false, { onRemoveImage(i) }, { Text("Image ${i + 1}") }, trailingIcon = { Icon(Icons.Default.Close, "Remove", Modifier.size(16.dp)) })
                    }
                }
            }
            Row(Modifier.fillMaxWidth().padding(8.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = onAttach) { Icon(Icons.Default.Add, "Attach a photo") }
                OutlinedTextField(text, onText, placeholder = { Text("Message Claude") }, maxLines = 6, modifier = Modifier.weight(1f))
                Spacer(Modifier.width(8.dp))
                if (streaming) {
                    FilledIconButton(onClick = onStop) { Box(Modifier.size(14.dp).padding(1.dp)) { Surface(color = MaterialTheme.colorScheme.onPrimary, modifier = Modifier.fillMaxSize()) {} } }
                } else {
                    FilledIconButton(onClick = onSend, enabled = text.isNotBlank() || images > 0) { Icon(Icons.AutoMirrored.Filled.Send, "Send") }
                }
            }
        }
    }
}
