package dev.cloudwind.app

import android.app.KeyguardManager
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.CancellationSignal
import android.provider.Settings as AndroidSettings
import kotlin.coroutines.resume
import kotlinx.coroutines.suspendCancellableCoroutine

internal sealed interface UnlockResult {
    data object Unlocked : UnlockResult
    /** The user changed their mind. */
    data object Cancelled : UnlockResult
    /** This phone opens without a fingerprint, face, PIN, pattern or password. */
    data object NoScreenLock : UnlockResult
    data class Failed(val message: String) : UnlockResult
}

/** The unlock of the phone itself, before anything encrypted is shown. */
internal object Unlock {
    fun hasScreenLock(ctx: Context): Boolean = ctx.getSystemService(KeyguardManager::class.java)?.isDeviceSecure == true

    suspend fun ask(ctx: Context, reason: String): UnlockResult {
        if (!hasScreenLock(ctx)) return UnlockResult.NoScreenLock
        return suspendCancellableCoroutine { waiting ->
            val cancel = CancellationSignal()
            waiting.invokeOnCancellation { cancel.cancel() }
            fun finish(result: UnlockResult) { if (waiting.isActive) waiting.resume(result) }
            try {
                BiometricPrompt.Builder(ctx)
                    .setTitle(reason)
                    .setAllowedAuthenticators(Authenticators.BIOMETRIC_WEAK or Authenticators.DEVICE_CREDENTIAL)
                    // A face alone would open it without the user having meant to.
                    .setConfirmationRequired(true)
                    .build()
                    .authenticate(cancel, ctx.mainExecutor, object : BiometricPrompt.AuthenticationCallback() {
                        override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) = finish(UnlockResult.Unlocked)
                        override fun onAuthenticationError(code: Int, text: CharSequence?) = finish(result(code, text))
                    })
            } catch (_: RuntimeException) {
                finish(UnlockResult.Failed(TRY_AGAIN))
            }
        }
    }

    internal fun result(code: Int, text: CharSequence?): UnlockResult = when (code) {
        BiometricPrompt.BIOMETRIC_ERROR_USER_CANCELED, BiometricPrompt.BIOMETRIC_ERROR_CANCELED -> UnlockResult.Cancelled
        BiometricPrompt.BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL -> UnlockResult.NoScreenLock
        else -> UnlockResult.Failed(text?.toString()?.takeIf { it.isNotBlank() } ?: TRY_AGAIN)
    }

    /** Where a fingerprint, a PIN or another screen lock is set up. */
    fun openSettings(ctx: Context) {
        for (action in listOf(AndroidSettings.ACTION_BIOMETRIC_ENROLL, AndroidSettings.ACTION_SECURITY_SETTINGS, AndroidSettings.ACTION_SETTINGS)) {
            val intent = Intent(action)
            if (action == AndroidSettings.ACTION_BIOMETRIC_ENROLL) intent.putExtra(
                AndroidSettings.EXTRA_BIOMETRIC_AUTHENTICATORS_ALLOWED, Authenticators.BIOMETRIC_WEAK or Authenticators.DEVICE_CREDENTIAL,
            )
            try {
                return ctx.startActivity(intent)
            } catch (_: ActivityNotFoundException) {
                continue
            } catch (_: SecurityException) {
                continue
            }
        }
    }

    private const val TRY_AGAIN = "Couldn't unlock. Try again."
}
