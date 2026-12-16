package org.openmesh.android.ui.screens

import android.content.Context
import android.graphics.Bitmap
import android.net.Uri
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.AttachFile
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.Public
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material.icons.filled.PhotoCamera
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Send
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import org.openmesh.android.data.model.DeliveryState
import org.openmesh.android.data.model.Message
import org.openmesh.android.data.model.key
import org.openmesh.android.data.model.MessageKind
import org.openmesh.android.data.model.PublicMesh
import org.openmesh.android.data.repository.MediaKind
import org.openmesh.android.data.repository.MeshRepository
import org.openmesh.android.media.AttachmentPlayer
import org.openmesh.android.media.AttachmentUiPolicy
import org.openmesh.android.media.AttachmentViewKind
import org.openmesh.android.media.ImageCompressor
import org.openmesh.android.media.OutgoingMediaPolicy
import org.openmesh.android.media.OutgoingMediaUi
import org.openmesh.android.media.OutgoingMediaUiState
import org.openmesh.android.media.VoicePlaybackUiState
import org.openmesh.android.ui.components.AirtimeEstimateDialog
import org.openmesh.android.ui.components.AttachmentImageViewerDialog
import org.openmesh.android.ui.components.AttachmentThumbnail
import org.openmesh.android.ui.components.DeliveryIcon
import org.openmesh.android.ui.components.PeerDetailDialog
import org.openmesh.android.ui.components.FileAttachmentRow
import org.openmesh.android.ui.components.formatDuration
import org.openmesh.android.ui.components.relativeTime
import org.openmesh.android.ui.people.DeliveryPresentation
import org.openmesh.android.ui.people.NamePolicy
import org.openmesh.android.ui.theme.MeshError
import org.openmesh.android.ui.theme.MeshOnSurfaceVariant
import org.openmesh.android.ui.theme.MeshOutline
import org.openmesh.android.ui.theme.MeshPrimary
import org.openmesh.android.ui.components.radioToneColor
import org.openmesh.android.ui.theme.MeshSurfaceHigh
import org.openmesh.android.ui.theme.MeshTertiary

@Composable
fun ChatThreadScreen(
    repository: MeshRepository,
    peerId: String,
    isChannel: Boolean,
    onBack: () -> Unit,
    onOpenHelp: (String) -> Unit = {},
    onOpenRadio: () -> Unit = {},
) {
    val context = LocalContext.current
    val directMessages by repository.messages.collectAsState()
    val radio by repository.radio.collectAsState()
    val channelMessages by repository.channelMessages.collectAsState()
    val thread = if (isChannel) channelMessages[peerId].orEmpty() else directMessages[peerId].orEmpty()
    val settings by repository.settings.collectAsState()
    val outgoingMedia by repository.outgoingMediaUi.collectAsState()
    val channels by repository.channels.collectAsState()
    val publicChannel = isChannel && channels.firstOrNull { it.id == peerId }?.isPublic == true
    val listState = rememberLazyListState()

    var draft by remember { mutableStateOf("") }
    var pickedImage by remember { mutableStateOf<Uri?>(null) }
    var showVoiceDialog by remember { mutableStateOf(false) }

    // One player per thread so voice notes never overlap; playback state is shown on the bubble.
    val attachmentPlayer = remember { AttachmentPlayer(context) }
    var playingMessageId by remember { mutableStateOf<Long?>(null) }
    var voiceState by remember { mutableStateOf(VoicePlaybackUiState.IDLE) }
    var voiceError by remember { mutableStateOf<String?>(null) }
    var imageViewer by remember { mutableStateOf<Pair<Bitmap, String>?>(null) }
    var showPeerDetail by remember { mutableStateOf(false) }
    var statusMessage by remember { mutableStateOf<Message?>(null) }

    DisposableEffect(Unit) {
        onDispose { attachmentPlayer.stop() }
    }

    fun toggleVoice(message: Message) {
        val attachment = message.attachment ?: return
        if (playingMessageId == message.id) {
            attachmentPlayer.stop()
            playingMessageId = null
            voiceState = VoicePlaybackUiState.IDLE
            voiceError = null
            return
        }
        val status = repository.attachmentStatus(attachment)
        playingMessageId = message.id
        voiceError = null
        if (status !is org.openmesh.android.media.AttachmentStore.ReadResult.Ok) {
            voiceState = VoicePlaybackUiState.ERROR
            voiceError = if (status is org.openmesh.android.media.AttachmentStore.ReadResult.Corrupt) {
                "This voice note is damaged on this phone; ask the sender to send it again."
            } else {
                AttachmentUiPolicy.voiceFallbackText(fileExists = false)
            }
            return
        }
        val file = status.file
        voiceState = VoicePlaybackUiState.LOADING
        attachmentPlayer.play(
            file = file,
            mime = attachment.mime,
            onStarted = {
                if (playingMessageId == message.id) voiceState = VoicePlaybackUiState.PLAYING
            },
            onDone = {
                if (playingMessageId == message.id) {
                    playingMessageId = null
                    voiceState = VoicePlaybackUiState.IDLE
                }
            },
            onError = { detail ->
                if (playingMessageId == message.id) {
                    voiceState = VoicePlaybackUiState.ERROR
                    voiceError = detail
                }
            },
        )
    }

    LaunchedEffect(thread.size) {
        if (thread.isNotEmpty()) listState.animateScrollToItem(thread.lastIndex)
    }
    LaunchedEffect(peerId, isChannel) {
        repository.markThreadRead(peerId, isChannel)
    }

    var cameraUri by remember { mutableStateOf<Uri?>(null) }
    val imagePicker = rememberLauncherForActivityResult(ActivityResultContracts.GetContent()) { uri ->
        if (uri != null) pickedImage = uri
    }
    val cameraLauncher = rememberLauncherForActivityResult(ActivityResultContracts.TakePicture()) { success ->
        if (success) pickedImage = cameraUri
    }

    Column(Modifier.fillMaxSize().imePadding()) {
        Row(
            Modifier
                .fillMaxWidth()
                .background(MeshSurfaceHigh.copy(alpha = 0.35f))
                .padding(horizontal = 4.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(onClick = onBack) {
                Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
            }
            Column(
                Modifier
                    .weight(1f)
                    .clickable { showPeerDetail = true },
            ) {
                Text(
                    if (isChannel) "#${repository.displayNameFor(peerId)}" else repository.displayNameFor(peerId),
                    style = MaterialTheme.typography.titleLarge,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    if (isChannel && publicChannel) {
                        PublicMesh.headerSubtitle()
                    } else if (isChannel) {
                        "Channel · ${settings.profile.replace('_', ' ').lowercase()} · ${settings.region}"
                    } else {
                        "${NamePolicy.shortId(peerId)} · ${settings.profile.replace('_', ' ').lowercase()} · " +
                            settings.region
                    },
                    style = MaterialTheme.typography.labelMedium,
                    color = MeshOnSurfaceVariant,
                )
            }
            IconButton(onClick = { showPeerDetail = true }) {
                Icon(Icons.Filled.Info, contentDescription = "Peer details and link quality")
            }
        }

        if (publicChannel) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .background(MeshTertiary.copy(alpha = 0.10f))
                    .padding(horizontal = 16.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    Icons.Filled.Public,
                    contentDescription = null,
                    tint = MeshTertiary,
                    modifier = Modifier.size(16.dp),
                )
                Spacer(Modifier.width(8.dp))
                Column {
                    Text("PUBLIC channel", style = MaterialTheme.typography.labelMedium, color = MeshTertiary)
                    Text(
                        PublicMesh.shortWarning(),
                        style = MaterialTheme.typography.labelSmall,
                        color = MeshOnSurfaceVariant,
                    )
                }
            }
        }

        LazyColumn(
            state = listState,
            modifier = Modifier.weight(1f).fillMaxWidth(),
            contentPadding = androidx.compose.foundation.layout.PaddingValues(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            // Compose saves lazy-item state through SaveableStateHolder, which on Android only
            // accepts Bundle-supported key types. A MessageKey is not one, so rendering the first
            // message in a thread crashed with IllegalArgumentException ("Type of the key
            // MessageKey(...) is not supported"). Use a stable String key instead.
            items(thread, key = { "${it.key.senderId}:${it.key.messageId}" }) { message ->
                MessageBubble(
                    message = message,
                    isChannel = isChannel,
                    repository = repository,
                    playingMessageId = playingMessageId,
                    voiceState = voiceState,
                    voiceError = voiceError,
                    onToggleVoice = { toggleVoice(it) },
                    onOpenImage = { bitmap, name -> imageViewer = bitmap to name },
                    onShowStatus = { statusMessage = it },
                    uploadUi = outgoingMedia[message.id],
                )
            }
            if (thread.isEmpty()) {
                item {
                    Text(
                        "No messages yet. Say hello — it will be sealed once and relayed by any node in range.",
                        style = MaterialTheme.typography.bodyMedium,
                        color = MeshOnSurfaceVariant,
                        modifier = Modifier.padding(16.dp),
                    )
                }
            }
        }

        if (!settings.demoMode && radio.queuedMessages > 0) {
            QueuedMessagesCard(count = radio.queuedMessages, onOpenRadio = onOpenRadio)
        }

        // Thread-level hint while a media upload is running long (never shown once it stalls —
        // the bubble itself then offers the Retry action).
        val slowUpload = outgoingMedia.values.firstOrNull { OutgoingMediaPolicy.slowHintVisible(it) }
        if (slowUpload != null) {
            Row(
                Modifier
                    .fillMaxWidth()
                    .background(MeshTertiary.copy(alpha = 0.10f))
                    .padding(horizontal = 16.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(
                    Icons.Filled.Info,
                    contentDescription = null,
                    tint = MeshTertiary,
                    modifier = Modifier.size(16.dp),
                )
                Spacer(Modifier.width(8.dp))
                Text(
                    OutgoingMediaPolicy.slowHintText(isChannel),
                    style = MaterialTheme.typography.labelMedium,
                    color = MeshOnSurfaceVariant,
                )
            }
        }

        Row(
            Modifier
                .fillMaxWidth()
                .background(MeshSurfaceHigh.copy(alpha = 0.5f))
                .navigationBarsPadding()
                .padding(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(onClick = { imagePicker.launch("image/*") }) {
                Icon(Icons.Filled.Image, contentDescription = "Attach image", tint = MeshPrimary)
            }
            IconButton(onClick = {
                val dir = java.io.File(context.cacheDir, "captures").apply { mkdirs() }
                val file = java.io.File(dir, "capture-${System.currentTimeMillis()}.jpg")
                cameraUri = androidx.core.content.FileProvider.getUriForFile(
                    context,
                    "${context.packageName}.fileprovider",
                    file,
                )
                cameraLauncher.launch(cameraUri!!)
            }) {
                Icon(Icons.Filled.PhotoCamera, contentDescription = "Take photo", tint = MeshPrimary)
            }
            IconButton(onClick = { showVoiceDialog = true }) {
                Icon(Icons.Filled.Mic, contentDescription = "Record voice note", tint = MeshPrimary)
            }
            OutlinedTextField(
                value = draft,
                onValueChange = { draft = it },
                modifier = Modifier.weight(1f),
                placeholder = { Text("Message") },
                maxLines = 4,
                shape = RoundedCornerShape(20.dp),
            )
            Spacer(Modifier.width(6.dp))
            IconButton(
                onClick = {
                    if (draft.isNotBlank()) {
                        repository.sendText(peerId, draft, isChannel)
                        draft = ""
                    }
                },
                enabled = draft.isNotBlank(),
            ) {
                Icon(Icons.Filled.Send, contentDescription = "Send", tint = MeshPrimary)
            }
        }
    }

    pickedImage?.let { uri ->
        org.openmesh.android.ui.components.ImageTierSendDialog(
            repository = repository,
            peerId = peerId,
            isChannel = isChannel,
            uri = uri,
            onDismiss = { pickedImage = null },
        )
    }

    if (showVoiceDialog) {
        org.openmesh.android.ui.components.VoiceTierRecordDialog(
            repository = repository,
            peerId = peerId,
            isChannel = isChannel,
            onDismiss = { showVoiceDialog = false },
        )
    }

    imageViewer?.let { (bitmap, name) ->
        AttachmentImageViewerDialog(
            bitmap = bitmap,
            contentDescription = "Attachment image: $name",
            onDismiss = { imageViewer = null },
        )
    }

    if (showPeerDetail) {
        PeerDetailDialog(
            repository = repository,
            peerId = peerId,
            isChannel = isChannel,
            onDismiss = { showPeerDetail = false },
        )
    }

    statusMessage?.let { message ->
        val upload = outgoingMedia[message.id]
        val stalledUpload = upload?.takeIf {
            (it.state == OutgoingMediaUiState.STALLED ||
                it.state == OutgoingMediaUiState.AUTO_RETRY_WAIT) &&
                message.delivery == DeliveryState.SENT
        }
        MessageStatusDialog(
            message = message,
            isChannel = isChannel,
            peerName = repository.displayNameFor(peerId),
            uploadUi = upload,
            onCancel = { repository.cancelUpload(message) },
            onRetry = {
                if (stalledUpload != null) {
                    repository.retryUpload(message)
                } else {
                    repository.retryMessage(message)
                }
                statusMessage = null
            },
            onDismiss = { statusMessage = null },
        )
    }
}

/**
 * Plain-language message status: never icon-only. Explains channel vs direct-message semantics
 * and offers Retry for failed sends.
 */
@Composable
private fun MessageStatusDialog(
    message: Message,
    isChannel: Boolean,
    peerName: String,
    uploadUi: OutgoingMediaUi?,
    onCancel: () -> Unit,
    onRetry: () -> Unit,
    onDismiss: () -> Unit,
) {
    val cancellable = message.outgoing &&
        (message.delivery == DeliveryState.QUEUED || message.delivery == DeliveryState.SENT)
    val uploadStalled = uploadUi?.state == OutgoingMediaUiState.STALLED &&
        message.delivery == DeliveryState.SENT
    val uploadWaitingRetry = uploadUi?.state == OutgoingMediaUiState.AUTO_RETRY_WAIT &&
        message.delivery == DeliveryState.SENT
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Message status · ${DeliveryPresentation.label(message.delivery)}") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(DeliveryPresentation.explanation(message.delivery, isChannel, peerName))
                if (uploadStalled) {
                    Text(
                        OutgoingMediaPolicy.stalledExplanation(isChannel),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MeshError,
                    )
                } else if (uploadWaitingRetry && uploadUi != null) {
                    Text(
                        OutgoingMediaPolicy.autoRetryExplanation(uploadUi),
                        style = MaterialTheme.typography.bodyMedium,
                        color = MeshTertiary,
                    )
                }
                Text(
                    "Sent ${relativeTime(message.sentAtMs)}" +
                        if (isChannel) " · channel message" else " · direct message",
                    style = MaterialTheme.typography.bodySmall,
                    color = MeshOnSurfaceVariant,
                )
            }
        },
        confirmButton = {
            Row {
                if (message.delivery == DeliveryState.FAILED || uploadStalled || uploadWaitingRetry) {
                    TextButton(onClick = onRetry) { Text("Retry") }
                }
                if (cancellable) {
                    TextButton(onClick = onCancel) { Text("Cancel send", color = MeshError) }
                }
                TextButton(onClick = onDismiss) { Text("Close") }
            }
        },
    )
}


@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun MessageBubble(
    message: Message,
    isChannel: Boolean,
    repository: MeshRepository,
    playingMessageId: Long?,
    voiceState: VoicePlaybackUiState,
    voiceError: String?,
    onToggleVoice: (Message) -> Unit,
    onOpenImage: (Bitmap, String) -> Unit,
    onShowStatus: (Message) -> Unit,
    uploadUi: OutgoingMediaUi? = null,
) {
    val outgoing = message.outgoing
    val bubbleColor = if (outgoing) MeshPrimary.copy(alpha = 0.16f) else MeshSurfaceHigh
    Row(
        Modifier.fillMaxWidth(),
        horizontalArrangement = if (outgoing) Arrangement.End else Arrangement.Start,
    ) {
        Column(
            Modifier
                .fillMaxWidth(0.82f)
                .clip(RoundedCornerShape(14.dp))
                .background(bubbleColor)
                // Tap or long-press an outgoing bubble for the plain-language delivery status.
                .then(
                    if (outgoing) {
                        Modifier.combinedClickable(
                            onClick = { onShowStatus(message) },
                            onLongClick = { onShowStatus(message) },
                        )
                    } else {
                        Modifier
                    },
                )
                .padding(horizontal = 12.dp, vertical = 8.dp),
        ) {
            if (!outgoing && isChannel) {
                Text(
                    repository.displayNameFor(message.fromId),
                    style = MaterialTheme.typography.labelSmall,
                    color = MeshTertiary,
                )
            }
            when (message.kind) {
                MessageKind.ATTACHMENT -> AttachmentBubble(
                    message = message,
                    repository = repository,
                    playingMessageId = playingMessageId,
                    voiceState = voiceState,
                    voiceError = voiceError,
                    onToggleVoice = onToggleVoice,
                    onOpenImage = onOpenImage,
                    uploadUi = uploadUi,
                )
                MessageKind.POSITION -> Column {
                    Text("Position", style = MaterialTheme.typography.titleMedium)
                    message.position?.let {
                        Text(
                            "%.5f, %.5f".format(it.lat, it.lon) +
                                (it.altM?.let { alt -> " · ${alt} m" } ?: ""),
                            style = MaterialTheme.typography.labelMedium,
                            color = MeshOnSurfaceVariant,
                        )
                    }
                }
                MessageKind.TELEMETRY -> Column {
                    Text("Telemetry", style = MaterialTheme.typography.titleMedium)
                    Text(
                        message.text ?: "Battery and airtime statistics",
                        style = MaterialTheme.typography.bodyMedium,
                        color = MeshOnSurfaceVariant,
                    )
                }
                MessageKind.TEXT -> Text(message.text ?: "")
            }
            Spacer(Modifier.height(4.dp))
            Row(
                Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.End,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (message.viaStore) {
                    Text(
                        "via store",
                        style = MaterialTheme.typography.labelSmall,
                        color = MeshTertiary,
                    )
                    Spacer(Modifier.width(6.dp))
                }
                if (message.bridged) {
                    Text("bridge", style = MaterialTheme.typography.labelSmall, color = MeshTertiary)
                    Spacer(Modifier.width(6.dp))
                }
                Text(
                    relativeTime(message.sentAtMs),
                    style = MaterialTheme.typography.labelSmall,
                    color = MeshOnSurfaceVariant,
                )
                if (outgoing) {
                    Spacer(Modifier.width(4.dp))
                    val uploadStatus = if (
                        uploadUi != null &&
                        (message.delivery == DeliveryState.SENT || message.delivery == DeliveryState.QUEUED)
                    ) {
                        OutgoingMediaPolicy.statusText(uploadUi)
                    } else {
                        null
                    }
                    Text(
                        uploadStatus ?: DeliveryPresentation.bubbleStatus(message.delivery),
                        style = MaterialTheme.typography.labelSmall,
                        color = when {
                            uploadStatus == null ->
                                radioToneColor(DeliveryPresentation.tone(message.delivery))
                            uploadUi?.state == OutgoingMediaUiState.STALLED -> MeshError
                            else -> MeshTertiary
                        },
                    )
                    Spacer(Modifier.width(4.dp))
                    DeliveryIcon(message.delivery)
                }
            }
        }
    }
}

@Composable
private fun AttachmentBubble(
    message: Message,
    repository: MeshRepository,
    playingMessageId: Long?,
    voiceState: VoicePlaybackUiState,
    voiceError: String?,
    onToggleVoice: (Message) -> Unit,
    onOpenImage: (Bitmap, String) -> Unit,
    uploadUi: OutgoingMediaUi? = null,
) {
    val attachment = message.attachment ?: return
    val outgoing = message.outgoing
    val kind = AttachmentUiPolicy.kindFor(attachment.mime)
    val name = AttachmentUiPolicy.displayName(attachment.name, attachment.mime, kind)
    // Verified on read: a truncated/corrupt file is never decoded as if it were valid. Legacy rows
    // without a stored checksum still get the length check.
    val attachStatus = repository.attachmentStatus(attachment)
    val file = (attachStatus as? org.openmesh.android.media.AttachmentStore.ReadResult.Ok)?.file
    val sizeBytes = file?.length()?.toInt() ?: attachment.sizeBytes
    val detail = AttachmentUiPolicy.attachmentLabel(attachment.mime, attachment.durationMs, sizeBytes)
    when (kind) {
        AttachmentViewKind.IMAGE -> Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            // Inline thumbnail decoded from the stored bytes; tap opens the full-screen viewer.
            AttachmentThumbnail(
                file = file,
                contentDescription = "Attachment image: $name",
                fallbackText = if (attachStatus is org.openmesh.android.media.AttachmentStore.ReadResult.Corrupt) {
                    "This image is damaged on this phone; ask the sender to send it again."
                } else {
                    null
                },
                onOpen = { bitmap -> onOpenImage(bitmap, name) },
            )
            Text(
                name,
                style = MaterialTheme.typography.titleSmall,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                detail,
                style = MaterialTheme.typography.labelMedium,
                color = MeshOnSurfaceVariant,
            )
        }

        AttachmentViewKind.VOICE -> {
            val state = if (playingMessageId == message.id) voiceState else VoicePlaybackUiState.IDLE
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clickable { onToggleVoice(message) },
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(
                    Modifier
                        .size(44.dp)
                        .clip(CircleShape)
                        .background(MeshPrimary.copy(alpha = 0.16f)),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        if (state == VoicePlaybackUiState.PLAYING) Icons.Filled.Stop else Icons.Filled.PlayArrow,
                        contentDescription = if (state == VoicePlaybackUiState.PLAYING) {
                            "Stop voice note"
                        } else {
                            "Play voice note"
                        },
                        tint = MeshPrimary,
                    )
                }
                Spacer(Modifier.width(10.dp))
                Column(Modifier.weight(1f)) {
                    Text(
                        name,
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        detail,
                        style = MaterialTheme.typography.labelMedium,
                        color = MeshOnSurfaceVariant,
                    )
                    Text(
                        AttachmentUiPolicy.voiceStateText(state, voiceError),
                        style = MaterialTheme.typography.labelSmall,
                        color = when (state) {
                            VoicePlaybackUiState.ERROR -> MeshError
                            VoicePlaybackUiState.PLAYING -> MeshTertiary
                            else -> MeshPrimary
                        },
                    )
                }
            }
        }

        AttachmentViewKind.FILE -> Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
            FileAttachmentRow(name = name, detail = detail)
            if (file == null) {
                Text(
                    if (attachStatus is org.openmesh.android.media.AttachmentStore.ReadResult.Corrupt) {
                        "This file is damaged on this phone; ask the sender to send it again."
                    } else {
                        "The file is not on this phone yet."
                    },
                    style = MaterialTheme.typography.labelMedium,
                    color = MeshOnSurfaceVariant,
                )
            }
        }
    }
    if (outgoing) {
        if (message.delivery == DeliveryState.QUEUED || message.delivery == DeliveryState.SENT) {
            TextButton(onClick = { repository.cancelUpload(message) }) {
                Text("Cancel send", color = MeshError)
            }
        }
        when {
            message.delivery == DeliveryState.QUEUED -> {
                Text(
                    "Queued — it will upload when the radio link is ready.",
                    style = MaterialTheme.typography.labelMedium,
                    color = MeshTertiary,
                )
            }
            uploadUi != null && uploadUi.state == OutgoingMediaUiState.STALLED -> {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(
                        if (uploadUi.autoRetries >= OutgoingMediaPolicy.MAX_AUTO_RETRIES) {
                            OutgoingMediaPolicy.autoRetryExhaustedExplanation()
                        } else {
                            "Upload stalled — no progress for " +
                                "${(uploadUi.stalledForMs / 1000).coerceAtLeast(1)} s."
                        },
                        style = MaterialTheme.typography.labelMedium,
                        color = MeshError,
                    )
                    TextButton(onClick = { repository.retryUpload(message) }) {
                        Text("Retry upload", color = MeshPrimary)
                    }
                }
            }
            uploadUi != null && uploadUi.state == OutgoingMediaUiState.AUTO_RETRY_WAIT -> {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(
                        "No progress yet — retrying in ${OutgoingMediaPolicy.retryInSeconds(uploadUi)} s " +
                            "(attempt ${uploadUi.autoRetries + 1} of ${OutgoingMediaPolicy.MAX_AUTO_RETRIES}).",
                        style = MaterialTheme.typography.labelMedium,
                        color = MeshTertiary,
                    )
                    TextButton(onClick = { repository.retryUpload(message) }) {
                        Text("Retry now", color = MeshPrimary)
                    }
                }
            }
            uploadUi != null && message.delivery == DeliveryState.SENT -> {
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    if (uploadUi.progress != null) {
                        LinearProgressIndicator(
                            progress = { uploadUi.progress.coerceIn(0f, 1f) },
                            modifier = Modifier.fillMaxWidth(),
                            color = MeshPrimary,
                        )
                    } else {
                        LinearProgressIndicator(modifier = Modifier.fillMaxWidth(), color = MeshPrimary)
                    }
                    Text(
                        OutgoingMediaPolicy.statusText(uploadUi),
                        style = MaterialTheme.typography.labelMedium,
                        color = MeshTertiary,
                    )
                }
            }
            message.delivery == DeliveryState.FAILED -> {
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(
                        "Transfer failed — the message was kept.",
                        style = MaterialTheme.typography.labelMedium,
                        color = MeshError,
                    )
                    TextButton(onClick = { repository.retryUpload(message) }) {
                        Text("Retry upload", color = MeshPrimary)
                    }
                }
            }
        }
    }
}

@Composable
private fun VoiceRecorderDialog(maxSeconds: Int, onRecord: (Int) -> Unit, onDismiss: () -> Unit) {
    var seconds by remember { mutableFloatStateOf(8f) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Voice note") },
        text = {
            Column {
                Text("Duration: ${seconds.toInt()} s")
                Slider(
                    value = seconds,
                    onValueChange = { seconds = it },
                    valueRange = 2f..maxSeconds.toFloat(),
                )
                Text(
                    "Recording uses Opus (~7 kbps). The next dialog shows the airtime cost before sending; " +
                        "on slow profiles a much shorter clip is recommended.",
                    style = MaterialTheme.typography.bodyMedium,
                    color = MeshOnSurfaceVariant,
                )
            }
        },
        confirmButton = {
            TextButton(onClick = { onRecord(seconds.toInt()) }) { Text("Review cost") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}
