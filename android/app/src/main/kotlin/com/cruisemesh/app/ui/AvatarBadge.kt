package com.cruisemesh.app.ui

import android.graphics.BitmapFactory
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Person
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.cruisemesh.app.mesh.ContactReachability
import com.cruisemesh.app.mesh.ReachabilityLevel
import java.io.File

@Composable
fun AvatarBadge(
    userId: ByteArray,
    name: String,
    displayId: String,
    modifier: Modifier = Modifier,
    size: Dp = 48.dp,
    photoPath: String? = null,
    photoBytes: ByteArray? = null,
    reachability: ReachabilityLevel? = null,
    isGroup: Boolean = false,
) {
    val (avatarColor, initials) = remember(userId, name, displayId) {
        ChatListLogic.avatarHueAndInitials(userId, name, displayId)
    }
    val contentColor = remember(avatarColor) { ChatListLogic.avatarTextColor(avatarColor) }
    val contentDescription = remember(name, displayId, reachability, isGroup) {
        val base = if (isGroup) {
            "Group avatar for ${ChatListLogic.displayNameOrId(name, displayId)}"
        } else {
            ChatListLogic.avatarContentDescription(name, displayId)
        }
        val suffix = reachability?.let { ContactReachability.contentDescriptionSuffix(it) }
        if (suffix != null) "$base. $suffix" else base
    }
    // The saved avatar always lives at the same path, so a replaced photo
    // needs the file's mtime in the key too or this keeps showing the stale
    // decoded bitmap from before the replacement.
    val avatarBitmap = remember(photoPath, photoPath?.let { File(it).lastModified() }) {
        photoPath?.let { path -> BitmapFactory.decodeFile(path)?.asImageBitmap() }
    } ?: remember(photoBytes?.contentHashCode()) {
        photoBytes?.let { bytes ->
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()
        }
    }
    val displayedBitmap = if (isGroup) null else avatarBitmap

    Box(modifier = modifier.size(size)) {
        Surface(
            modifier = Modifier
                .fillMaxSize()
                .semantics { this.contentDescription = contentDescription },
            shape = CircleShape,
            color = if (displayedBitmap == null) avatarColor else MaterialTheme.colorScheme.surface,
            contentColor = contentColor,
            border = BorderStroke(1.dp, MaterialTheme.colorScheme.onSurface.copy(alpha = 0.12f)),
        ) {
            Box(contentAlignment = Alignment.Center) {
                if (displayedBitmap != null) {
                    Image(
                        bitmap = displayedBitmap,
                        contentDescription = null,
                        contentScale = ContentScale.Crop,
                        modifier = Modifier.fillMaxSize(),
                    )
                } else if (isGroup) {
                    GroupAvatarGlyph(size = size, color = contentColor)
                } else if (initials.isEmpty()) {
                    Icon(
                        imageVector = Icons.Default.Person,
                        contentDescription = null,
                        tint = contentColor,
                        modifier = Modifier.size(size * 0.42f),
                    )
                } else {
                    // The circle does not grow with the text size setting, so
                    // neither may the letters past what fits inside it.
                    val style = MaterialTheme.typography.titleMedium
                    val fontSize = with(LocalDensity.current) { minOf(style.fontSize.toPx(), (size * 0.5f).toPx()).toSp() }
                    Text(
                        text = initials,
                        maxLines = 1,
                        style = style.copy(fontWeight = FontWeight.Bold, fontSize = fontSize),
                    )
                }
            }
        }

        if (reachability != null && reachability != ReachabilityLevel.OFFLINE) {
            val badgeSize = size * 0.28f
            val borderColor = MaterialTheme.colorScheme.surface
            val palette = LocalReachabilityPalette.current
            val dotColor = when (reachability) {
                ReachabilityLevel.NEARBY -> palette.nearby
                ReachabilityLevel.ONLINE_RELAY -> palette.onlineRelay
                ReachabilityLevel.RECENT, ReachabilityLevel.MESH_CARRY -> palette.recent
                ReachabilityLevel.OFFLINE -> palette.neutral
            }
            val isHollow = reachability == ReachabilityLevel.MESH_CARRY
            Box(
                modifier = Modifier
                    .align(Alignment.BottomEnd)
                    .size(badgeSize)
                    .clip(CircleShape)
                    .background(if (isHollow) borderColor else dotColor)
                    .border(width = 2.dp, color = if (isHollow) dotColor else borderColor, shape = CircleShape),
            )
        }
    }
}

@Composable
private fun GroupAvatarGlyph(size: Dp, color: Color) {
    Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        Surface(
            modifier = Modifier
                .offset(x = size * -0.10f, y = size * 0.06f)
                .size(size * 0.36f),
            shape = CircleShape,
            color = color.copy(alpha = 0.86f),
            border = BorderStroke(1.dp, color.copy(alpha = 0.36f)),
        ) {}
        Surface(
            modifier = Modifier
                .offset(x = size * 0.12f, y = size * -0.06f)
                .size(size * 0.44f),
            shape = CircleShape,
            color = color,
            border = BorderStroke(1.dp, color.copy(alpha = 0.36f)),
        ) {}
    }
}
