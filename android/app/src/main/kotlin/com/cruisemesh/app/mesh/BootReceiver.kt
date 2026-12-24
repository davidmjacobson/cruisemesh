package com.cruisemesh.app.mesh

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.core.content.ContextCompat
import com.cruisemesh.app.identity.TermsAcceptanceStore

private const val TAG = "BootReceiver"

/**
 * Restores the connected-device foreground service after an opted-in device
 * reboot, and after an app update: Android stops the running service to install
 * one, and nothing else would bring the phone back into the mesh until somebody
 * opened the app.
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val updated = intent.action == Intent.ACTION_MY_PACKAGE_REPLACED
        if (!updated && intent.action != Intent.ACTION_BOOT_COMPLETED) return
        if (!TermsAcceptanceStore.isCurrentVersionAccepted(context)) {
            Log.i(TAG, "Skipping mesh startup until the current Terms of Use are accepted")
            return
        }

        val permissionsGranted = MeshService.requiredPermissions().all {
            ContextCompat.checkSelfPermission(context, it) == android.content.pm.PackageManager.PERMISSION_GRANTED
        }
        if (!shouldStartMeshAfterBoot(
                // "Start after a restart" is about the phone, not about updates.
                autoStartEnabled = updated || MeshStartupPreferences.isAutoStartEnabled(context),
                meshEnabled = MeshStartupPreferences.isMeshEnabled(context),
                permissionsGranted = permissionsGranted,
            )
        ) {
            Log.i(TAG, "Skipping mesh startup because startup policy did not allow it")
            return
        }

        try {
            ContextCompat.startForegroundService(context, Intent(context, MeshService::class.java))
        } catch (e: RuntimeException) {
            Log.w(TAG, "Android did not allow mesh startup", e)
        }
    }
}
