package dev.cloudwind.core

import java.io.IOException

/** A failure whose message was written for the person using the app. Any other exception text is for developers. */
open class Explained(message: String, cause: Throwable? = null) : IOException(message, cause)

const val PHONE_IS_FULL = "This phone is low on space. Free some up, then try again."

/** What to tell the person about [error]; [otherwise] when its own text would mean nothing to them. */
fun explain(error: Throwable, otherwise: String): String {
    val causes = generateSequence(error) { it.cause }.take(6).toList()
    causes.firstOrNull { it is Explained }?.message?.let { return it }
    return if (causes.any { it.message?.contains("ENOSPC") == true }) PHONE_IS_FULL else otherwise
}
