package dev.cloudwind.core

import java.io.IOException
import kotlin.test.Test
import kotlin.test.assertEquals

class ExplainedTest {
    @Test fun onlyTextsWrittenForThePersonAreShown() {
        assertEquals("Try again.", explain(IOException("PC refused pairing: HTTP 500"), "Try again."))
        assertEquals("Try again.", explain(IOException(), "Try again."))
        assertEquals("Pick another file.", explain(RuntimeException(Explained("Pick another file.")), "Try again."))
        assertEquals(PHONE_IS_FULL, explain(IOException("write failed", IOException("write failed: ENOSPC (No space left on device)")), "Try again."))
        assertEquals("These devices use different Google accounts. Sign in with the same one on both.", explain(LanPairConflict(), "Try again."))
    }
}
