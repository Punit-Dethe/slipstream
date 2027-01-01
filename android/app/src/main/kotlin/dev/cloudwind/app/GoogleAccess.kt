package dev.cloudwind.app

import android.accounts.Account
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.util.Log
import com.google.android.gms.auth.api.identity.AuthorizationRequest
import com.google.android.gms.auth.api.identity.AuthorizationResult
import com.google.android.gms.auth.api.identity.ClearTokenRequest
import com.google.android.gms.auth.api.identity.Identity
import com.google.android.gms.common.AccountPicker
import com.google.android.gms.common.ConnectionResult
import com.google.android.gms.common.GoogleApiAvailability
import com.google.android.gms.common.api.ApiException
import com.google.android.gms.common.api.CommonStatusCodes
import com.google.android.gms.common.api.Scope
import com.google.android.gms.tasks.Tasks
import dev.cloudwind.core.CloudException
import dev.cloudwind.core.CloudException.Reason
import dev.cloudwind.core.DriveStore
import java.io.IOException
import java.util.concurrent.ExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

/** Either a token, or a screen of Google to show first. Neither when the user closed that screen. */
internal class Grant(val token: String? = null, val ask: PendingIntent? = null)
internal class GoogleNetworkException(cause: Throwable) : IOException(cause)

internal fun googleAccountPicker(): Intent = AccountPicker.newChooseAccountIntent(
    AccountPicker.AccountChooserOptions.Builder()
        .setAllowableAccountsTypes(listOf("com.google"))
        .setAlwaysShowAccountPicker(true)
        .build(),
)

/** Access to the user's Google Drive. Tests have their own. All calls can take a while. */
internal interface GoogleAccess {
    /** Why this phone cannot sign in, or null when it can. */
    val missing: String?
    /** [email] is the account of an earlier sign-in. Shows nothing by itself. */
    fun authorize(email: String?): Grant
    /** The outcome of the screen in [Grant.ask]. */
    fun answer(data: Intent?): Grant
    /** Google no longer accepts [token], or it is not needed any more. */
    fun forget(token: String)
}

/**
 * Google Play services does the signing in and keeps the tokens; the app is recognized by its package
 * and signing certificate. Access is never revoked from here, because that would sign out the
 * computers as well: Google knows one grant per user for all of Slipstream.
 */
internal class PlayAccess(private val ctx: Context) : GoogleAccess {
    private val client get() = Identity.getAuthorizationClient(ctx)

    override val missing: String?
        get() = when (GoogleApiAvailability.getInstance().isGooglePlayServicesAvailable(ctx)) {
            ConnectionResult.SUCCESS -> null
            ConnectionResult.SERVICE_VERSION_UPDATE_REQUIRED, ConnectionResult.SERVICE_UPDATING -> "Update Google Play services to turn on cloud backup."
            else -> "Cloud backup needs Google Play services, which this phone doesn't have."
        }

    override fun authorize(email: String?): Grant = readable {
        val request = AuthorizationRequest.builder().setRequestedScopes(listOf(Scope(DriveStore.SCOPE)))
        email?.let { request.setAccount(Account(it, "com.google")) }
        grant(Tasks.await(client.authorize(request.build()), WAIT_SECS, TimeUnit.SECONDS))
    }

    override fun answer(data: Intent?): Grant = if (data == null) Grant() else readable { grant(client.getAuthorizationResultFromIntent(data)) }

    override fun forget(token: String) {
        runCatching { Tasks.await(client.clearToken(ClearTokenRequest.builder().setToken(token).build()), WAIT_SECS, TimeUnit.SECONDS) }
    }

    private fun grant(result: AuthorizationResult): Grant = when {
        result.hasResolution() -> Grant(ask = result.pendingIntent)
        DriveStore.SCOPE !in result.grantedScopes -> throw CloudException(Reason.PERMISSION)
        else -> Grant(result.accessToken ?: throw CloudException(Reason.SIGN_IN))
    }

    private fun readable(block: () -> Grant): Grant = try {
        block()
    } catch (e: ExecutionException) {
        failed(e.cause)
    } catch (e: ApiException) {
        failed(e)
    } catch (e: TimeoutException) {
        failed(e)
    }

    private fun failed(cause: Throwable?): Grant {
        if ((cause as? ApiException)?.statusCode == CommonStatusCodes.NETWORK_ERROR) throw GoogleNetworkException(cause)
        val status = (cause as? ApiException)?.statusCode
        val reason = signInFailure(status, cause?.message) ?: return Grant()
        // Only the status and the kind of failure: never a token or the account.
        Log.w(TAG, "Google sign-in failed: status $status, ${cause?.javaClass?.simpleName}")
        throw CloudException(reason, status ?: 0, cause = cause)
    }

    private companion object {
        const val WAIT_SECS = 30L
        const val TAG = "GoogleAccess"
    }
}

/** What a status of Play services means for the user; null when they changed their mind. */
internal fun signInFailure(status: Int?, message: String?): Reason? = when {
    status == CommonStatusCodes.CANCELED -> null
    // Google reports a package or certificate it does not know in either way.
    status == CommonStatusCodes.DEVELOPER_ERROR || message?.contains("developer console", ignoreCase = true) == true -> Reason.NOT_REGISTERED
    status == CommonStatusCodes.SIGN_IN_REQUIRED || status == CommonStatusCodes.INVALID_ACCOUNT || status == CommonStatusCodes.RESOLUTION_REQUIRED -> Reason.SIGN_IN
    status != null -> Reason.SIGN_IN_FAILED
    else -> Reason.UNAVAILABLE
}
