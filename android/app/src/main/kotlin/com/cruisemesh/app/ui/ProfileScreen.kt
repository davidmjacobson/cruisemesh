package com.cruisemesh.app.ui

import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import android.Manifest
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.clickable
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import com.cruisemesh.app.identity.ProfilePhotoStore
import com.cruisemesh.app.identity.ProfileStore
import com.cruisemesh.app.media.createCameraCaptureUri
import androidx.compose.ui.res.stringResource
import com.cruisemesh.app.R

/** Hosted privacy policy (Play Console + in-app link). */
const val PRIVACY_POLICY_URL = "https://cruisemesh.app/privacy/"

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ProfileScreen(
    profileUserId: ByteArray,
    displayId: String,
    fingerprint: List<String>,
    onShowMyQr: () -> Unit,
    onProfileChanged: (Long) -> Unit = {},
    onBack: () -> Unit,
) {
    val context = LocalContext.current
    var displayName by remember { mutableStateOf(ProfileStore.loadDisplayName(context)) }
    val initialDisplayName = remember { ProfileStore.loadDisplayName(context) }
    var savedDisplayName by remember { mutableStateOf(initialDisplayName) }
    var avatarPath by remember { mutableStateOf(ProfilePhotoStore.loadAvatarPath(context)) }

    fun bumpAndSync() = onProfileChanged(ProfileStore.bumpOwnAvatarEpoch(context))

    val photoScope = rememberCoroutineScope()
    fun savePhoto(uri: Uri) {
        // Finishes even if the person has already gone back: a photo saved but
        // never announced would show here and nowhere else.
        photoScope.launch(NonCancellable) {
            val saved = withContext(Dispatchers.IO) { ProfilePhotoStore.saveFromUri(context, uri) }
            if (saved != null) {
                avatarPath = saved
                bumpAndSync()
            }
        }
    }

    val pickPhotoLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.PickVisualMedia(),
    ) { uri ->
        if (uri != null) savePhoto(uri)
    }
    // Saved: Android often drops this app while the camera is in front of it.
    var pendingCameraUri by rememberSaveable { mutableStateOf<Uri?>(null) }
    val takePhotoLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.TakePicture(),
    ) { success ->
        val uri = pendingCameraUri
        pendingCameraUri = null
        if (success && uri != null) savePhoto(uri)
    }
    val cameraPermissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        if (granted) {
            createCameraCaptureUri(context).let { uri ->
                pendingCameraUri = uri
                takePhotoLauncher.launch(uri)
            }
        }
    }

    fun leaveScreen() {
        if (savedDisplayName != initialDisplayName.trim()) bumpAndSync()
        onBack()
    }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.ui_profile)) },
                navigationIcon = {
                    IconButton(onClick = ::leaveScreen) {
                        Icon(
                            Icons.AutoMirrored.Filled.ArrowBack,
                            contentDescription = stringResource(R.string.ui_back),
                        )
                    }
                },
            )
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .verticalScroll(rememberScrollState())
                .padding(24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            ProfileSection(title = stringResource(R.string.ui_you)) {
                LocalProfileEditor(
                    userId = profileUserId,
                    displayId = displayId,
                    displayName = displayName,
                    avatarPath = avatarPath,
                    onDisplayNameChange = {
                        displayName = it
                        ProfileStore.normalizedDisplayName(it)?.let { normalized ->
                            ProfileStore.saveDisplayName(context, normalized)
                            savedDisplayName = normalized
                        }
                    },
                    onTakePhoto = {
                        if (ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) ==
                            PackageManager.PERMISSION_GRANTED
                        ) {
                            createCameraCaptureUri(context).let { uri ->
                                pendingCameraUri = uri
                                takePhotoLauncher.launch(uri)
                            }
                        } else {
                            cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
                        }
                    },
                    onChoosePhoto = {
                        pickPhotoLauncher.launch(
                            PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly),
                        )
                    },
                    onRemovePhoto = {
                        ProfilePhotoStore.clear(context)
                        avatarPath = null
                        bumpAndSync()
                    },
                    helperText = stringResource(R.string.ui_profile_photo_shared_with_friends),
                    nameError = if (displayName.isBlank()) {
                        stringResource(R.string.ui_profile_name_required)
                    } else {
                        null
                    },
                )
                var showVerification by remember { mutableStateOf(false) }
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clickable { showVerification = !showVerification }
                        .padding(top = 24.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        stringResource(R.string.ui_verify_my_identity),
                        modifier = Modifier.weight(1f),
                    )
                    Icon(
                        imageVector = if (showVerification) Icons.Filled.KeyboardArrowUp else Icons.Filled.KeyboardArrowDown,
                        contentDescription = null,
                    )
                }
                if (showVerification) {
                    Text(fingerprint.joinToString(" "), modifier = Modifier.padding(top = 8.dp))
                    Text(stringResource(R.string.ui_verify_my_identity_explanation),
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier.padding(top = 4.dp),
                    )
                }
            }

            SettingsSpacer()
            ProfileSection(title = stringResource(R.string.ui_my_friend_card)) {
                Button(onClick = onShowMyQr, modifier = Modifier.fillMaxWidth()) {
                    Text(stringResource(R.string.ui_show_my_friend_card))
                }
            }

        }
    }
}

@Composable
private fun SettingsSpacer() = Spacer(modifier = Modifier.height(16.dp))

@Composable
private fun ProfileSection(
    title: String,
    content: @Composable ColumnScope.() -> Unit,
) {
    Card(
        modifier = Modifier.fillMaxWidth(),
        colors = CardDefaults.cardColors(
            containerColor = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.46f),
        ),
    ) {
        Column(
            modifier = Modifier.fillMaxWidth().padding(16.dp),
            horizontalAlignment = Alignment.Start,
        ) {
            Text(title, style = MaterialTheme.typography.titleMedium)
            content()
        }
    }
}

@Preview(showBackground = true)
@Preview(showBackground = true, name = "Profile Dark", uiMode = Configuration.UI_MODE_NIGHT_YES)
@Composable
fun ProfileScreenPreview() {
    CruiseMeshTheme {
        ProfileScreen(
            profileUserId = byteArrayOf(1, 2, 3, 4),
            displayId = "CM-K7QX-9M2P-3F8J-QRTZ-AB",
            fingerprint = listOf("task", "climb", "bamboo", "mix", "history", "salmon"),
            onShowMyQr = {},
            onBack = {},
        )
    }
}
