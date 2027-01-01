package dev.cloudwind.app

import android.app.Application
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.hardware.biometrics.BiometricPrompt
import android.os.Looper
import androidx.work.Configuration
import androidx.work.WorkManager
import dev.cloudwind.core.CloudSchedule
import dev.cloudwind.core.FakeDrive
import dev.cloudwind.core.OpenedBoxes
import dev.cloudwind.core.SharedLibrary
import dev.cloudwind.core.ShelfItem
import dev.cloudwind.core.StagedFile
import java.io.ByteArrayOutputStream
import java.io.File
import java.security.MessageDigest
import java.util.UUID
import kotlin.random.Random
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.annotation.SQLiteMode
import org.robolectric.shadows.ShadowStatFs

/** Locked collections and protected items with the real database, files and view model (docs/LOCKED_COLLECTIONS.md). */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30], application = Application::class, manifest = Config.NONE)
@SQLiteMode(SQLiteMode.Mode.NATIVE)
class LockedAppTest {
    private val ctx: Context get() = RuntimeEnvironment.getApplication()
    private val db get() = ShelfDb(ctx)
    private val library get() = db.library
    private lateinit var drive: FakeDrive
    private lateinit var cloud: CloudBackup
    private val google = object : GoogleAccess {
        override var missing: String? = null
        override fun authorize(email: String?) = Grant("good")
        override fun answer(data: Intent?) = Grant("good")
        override fun forget(token: String) = Unit
    }

    @Before fun fresh() {
        drive = FakeDrive(File(ctx.cacheDir, "drive").apply { mkdirs() })
        ShadowStatFs.registerStats(ShelfCache.fileDir(ctx), 1_000_000, 900_000, 900_000)
        runCatching { WorkManager.initialize(ctx, Configuration.Builder().build()) }
        newPhone()
        signIn()
    }

    @After fun clear() = uninstall()

    private fun signIn() = runBlocking {
        assertEquals(GooglePrompt.Account, cloud.requestSignIn(false))
        assertNull(cloud.accountChosen(drive.accountEmail))
    }

    private fun instance(owner: Class<*>, value: Any?) = owner.getDeclaredField("instance").apply { isAccessible = true }.let {
        (if (value == null) it.get(null) else null).also { _ -> it.set(null, value) }
    }

    private fun uninstall() {
        instance(CloudBackup::class.java, null)
        YourDevices.clear(ctx)
        (instance(ShelfDb::class.java, null) as ShelfDb?)?.close()
        ctx.deleteDatabase("shelf.db")
        ShelfCache.clearAll(ctx)
        OpenedFiles.wipe(ctx)
        File(ctx.filesDir, "cloud").deleteRecursively()
    }

    private fun newPhone() {
        uninstall()
        PretendedKeyStore.install()
        cloud = CloudBackup(ctx, google, CloudSchedule { System.nanoTime() / 1_000_000 }, connect = drive::connect)
        instance(CloudBackup::class.java, cloud)
    }

    private fun sync() = assertNull(cloud.finish { false })

    private fun until(what: String, check: () -> Boolean) {
        val end = System.nanoTime() + 15_000_000_000
        while (!check()) {
            assertTrue("Still waiting: $what", System.nanoTime() < end)
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(10)
        }
    }

    private fun file(bytes: ByteArray, collection: String, name: String = "plan.pdf", mime: String = "application/pdf"): String {
        val staged = File(ShelfCache.stageDir(ctx), "original-${UUID.randomUUID()}").apply { writeBytes(bytes) }
        val sha256 = MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }
        return library.addFile(collection, mime.startsWith("image/"), name, mime, staged.path, StagedFile(sha256, bytes.size.toLong()), "Phone")
    }

    private fun lock(collection: String) {
        db.lockCategory(collection)
        until("everything is encrypted") { library.locked.members(collection).all { library.locked.holds(it) } }
    }

    private fun inside() = library.locked.open(OpenedBoxes()).items

    /** Every file of the app in which [text] can be read. */
    private fun readable(text: String): List<String> {
        library.locked.tidy()
        return listOf(ctx.filesDir, ctx.cacheDir, ctx.getDatabasePath("shelf.db").parentFile!!)
            .flatMap { it.walk() }.filter { it.isFile && text in String(it.readBytes(), Charsets.ISO_8859_1) }.map { it.path }
    }

    private fun viewModel() = MainViewModel(ctx as Application).also { it.refreshShelf(force = true) }

    @Test fun lockingLeavesNothingReadableOnThePhoneOrInDrive() {
        val work = library.createCollection("Work")
        val note = library.addText(work, "text", "wordsthatarehidden", "Phone")
        library.setTitle(note, "titlethatishidden")
        val plan = file(("bytesthatarehidden".repeat(4_000)).toByteArray(), work, "namethatishidden.pdf")
        assertTrue(readable("wordsthatarehidden").isNotEmpty())
        lock(work)
        assertTrue(library.viewSince(0).items.isEmpty())
        assertTrue(library.viewSince(0).collections.single { it.id == work }.locked)
        assertTrue(db.readMirror().categories.getValue(work).locked)
        assertEquals(emptySet<String>(), db.searchItemIds("wordsthatarehidden").orEmpty())
        assertEquals(setOf(note, plan), inside().map { it.id }.toSet())
        sync()
        // Drive is a folder in the cache here.
        for (hidden in listOf("wordsthatarehidden", "titlethatishidden", "bytesthatarehidden", "namethatishidden")) {
            assertEquals(emptyList<String>(), readable(hidden))
        }
    }

    @Test fun anotherPhoneOfTheSameAccountOpensIt() {
        val work = library.createCollection("Work")
        library.addText(work, "text", "from the first phone", "Phone")
        val bytes = Random(3).nextBytes(700_000)
        val plan = file(bytes, work)
        val secret = library.addText(library.createCollection("Ideas"), "text", "protected words", "Phone")
        library.locked.protect(secret)
        lock(work)
        sync()

        newPhone()
        assertFalse(library.locked.hasKey)
        signIn()
        sync()
        assertTrue(library.locked.hasKey)
        val seen = library.viewSince(0)
        assertTrue(seen.collections.single { it.id == work }.locked)
        assertEquals("protected_note", seen.items.single().secret)
        assertNull(seen.items.single().text)
        assertEquals("protected words", LockedContent.read(ctx, secret)!!.text)
        assertEquals(setOf("from the first phone", "plan.pdf"), inside().map { it.text ?: it.name }.toSet())
        // The encrypted file is loaded when it is opened.
        val opened = LockedContent.decrypt(ctx, plan, "plan.pdf")
        assertArrayEquals(bytes, opened.readBytes())
    }

    @Test fun theLockComesOffAgainWithFilesAndTitles() {
        val work = library.createCollection("Work")
        val note = library.addText(work, "text", "back again", "Phone")
        library.setTitle(note, "A title")
        val bytes = Random(4).nextBytes(300_000)
        val plan = file(bytes, work)
        lock(work)
        db.removeCategoryLock(work)
        until("everything is open") { library.viewSince(0).items.size == 2 }
        val item = library.item(note)!!
        assertEquals("back again" to "A title", item.text to item.custom_title)
        val back = library.item(plan)!!
        assertArrayEquals(bytes, ShelfCache.fetchFullFile(ctx, plan, back.name, back.size, back.sha256)!!.readBytes())
        assertFalse(library.locked.isLocked(work))
    }

    @Test fun whatIsAddedToALockedCollectionNeedsNoUnlock() {
        val work = library.createCollection("Work")
        lock(work)
        db.enqueueAddTextItem(work, "text", "sharedwhilelocked")
        val elsewhere = library.addText(SharedLibrary.ALL_UID, "text", "movedwhilelocked", "Phone")
        db.enqueueUpdateItem(elsewhere, addCategoryId = work)
        assertTrue(library.viewSince(0).items.isEmpty())
        assertEquals(setOf("sharedwhilelocked", "movedwhilelocked"), inside().map { it.text }.toSet())
        for (hidden in listOf("sharedwhilelocked", "movedwhilelocked")) assertEquals(emptyList<String>(), readable(hidden))
    }

    @Test fun theViewModelForgetsWhatWasOpenWhenItLocks() {
        val work = library.createCollection("Work")
        val note = library.addText(work, "text", "inside", "Phone")
        lock(work)
        val vm = viewModel()
        assertTrue(vm.state.value.hasLockKey && vm.state.value.isLocked(work))
        assertFalse(vm.state.value.lockedOpen)
        assertTrue(vm.state.value.lockedItems.isEmpty())
        assertNull(vm.state.value.clip(note))

        vm.openLocked()
        until("it is open") { vm.state.value.lockedOpen }
        assertEquals("inside", vm.state.value.clip(note)!!.text)
        assertTrue(vm.state.value.shelfItems.isEmpty())
        // What arrives while it is open shows up as well.
        db.enqueueAddTextItem(work, "text", "added now")
        vm.refreshShelf(force = true)
        until("the new one is there") { vm.state.value.lockedItems.size == 2 }

        assertTrue(vm.scheduleDeleteItems(listOf(vm.state.value.clip(note)!!), null))
        assertEquals(listOf("added now"), vm.state.value.lockedItems.map { it.text })
        vm.undoPendingDelete()
        assertEquals(2, vm.state.value.lockedItems.size)
        vm.scheduleClearCategory(vm.state.value.shelfCategories.single { it.id == work }, everywhere = true)
        assertTrue(vm.state.value.lockedItems.isEmpty())
        vm.undoPendingDelete()
        assertEquals(2, vm.state.value.lockedItems.size)

        val opened = OpenedFiles.create(ctx, "open.txt").apply { writeText("inside") }
        vm.closeLocked()
        assertFalse(vm.state.value.lockedOpen)
        assertTrue(vm.state.value.lockedItems.isEmpty())
        vm.refreshShelf(force = true)
        assertNull(vm.state.value.clip(note))
        until("the opened file is gone") { !opened.exists() }
    }

    @Test fun aFileThatAnotherAppIsReadingStaysUntilTheUserIsBack() {
        val opened = OpenedFiles.create(ctx, "open.txt").apply { writeText("inside") }
        OpenedFiles.handedOver()
        OpenedFiles.left(ctx)
        Thread.sleep(300)
        assertTrue(opened.exists())
        OpenedFiles.returned(ctx)
        until("it is gone") { !opened.exists() }
    }

    @Test fun protectShowHideAndUnprotect() {
        val note = library.addText(SharedLibrary.ALL_UID, "text", "4111protected", "Phone")
        library.setTitle(note, "Card")
        val vm = viewModel()
        var done = false
        vm.protect(vm.state.value.clip(note)!!) { done = true }
        until("it is protected") { done && vm.state.value.clip(note)?.secret != null }
        val item = vm.state.value.clip(note)!!
        assertEquals(CLIP_PROTECTED, item.clipType)
        assertEquals("Card" to null, item.custom_title to item.text)
        assertEquals(emptyList<String>(), readable("4111protected"))

        val job = kotlinx.coroutines.CoroutineScope(kotlinx.coroutines.Dispatchers.Main).launch { vm.reveal(item) }
        until("it is shown") { job.isCompleted && vm.state.value.revealed != null }
        assertEquals("4111protected", vm.state.value.clip(note)!!.text)
        assertNull(vm.state.value.shelfItems.single().text)
        vm.hideRevealed()
        assertNull(vm.state.value.clip(note)!!.text)

        done = false
        vm.unprotect(item) { done = true }
        until("it is readable") { done && vm.state.value.clip(note)?.text == "4111protected" }
        assertNull(vm.state.value.clip(note)!!.secret)
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Test fun protectedPicturesAndFilesAreOnlyReadableAfterTheUnlock() {
        val picture = ByteArrayOutputStream().also {
            Bitmap.createBitmap(1200, 800, Bitmap.Config.ARGB_8888).compress(Bitmap.CompressFormat.PNG, 100, it)
        }.toByteArray()
        val id = file(picture, SharedLibrary.ALL_UID, "face.png", "image/png")
        val plain = library.item(id)!!
        assertNotNull(ShelfCache.fetchThumbIfNeeded(ctx, id))
        LockedContent.bringPlain(ctx, plain)
        library.locked.protect(id)
        assertNull(ShelfCache.existingThumbPath(ctx, id, plain.sha256))
        val item = library.item(id)!!
        assertEquals("protected_file" to null, item.secret to item.name)
        assertNull(ShelfCache.fetchThumbIfNeeded(ctx, id))
        val shown = LockedContent.shown(item, LockedContent.read(ctx, id)!!)
        assertEquals("face.png" to "image/png", shown.name to shown.mime)
        assertArrayEquals(picture, LockedContent.picture(ctx, shown, null, large = true))
        assertNotNull(LockedContent.picture(ctx, shown, null, large = false))
        assertArrayEquals(picture, LockedContent.decrypt(ctx, id, "face.png").readBytes())
    }

    @Test fun theKeyOfThePhoneIsNeverStoredReadable() {
        val keys = PhoneKeys(ctx)
        val secret = ByteArray(32) { 7 }
        val wrapped = keys.wrap(secret)
        assertArrayEquals(secret, keys.unwrap(wrapped))
        assertFalse(wrapped == keys.wrap(secret))
        // Another phone, or this one after its system lost the key.
        PretendedKeyStore.install()
        assertNull(PhoneKeys(ctx).unwrap(wrapped))
    }

    @Test fun answersOfTheUnlock() {
        assertEquals(UnlockResult.Cancelled, Unlock.result(BiometricPrompt.BIOMETRIC_ERROR_USER_CANCELED, "x"))
        assertEquals(UnlockResult.Cancelled, Unlock.result(BiometricPrompt.BIOMETRIC_ERROR_CANCELED, null))
        assertEquals(UnlockResult.NoScreenLock, Unlock.result(BiometricPrompt.BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL, null))
        assertEquals(UnlockResult.Failed("Too many attempts."), Unlock.result(BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT, "Too many attempts."))
        assertEquals(UnlockResult.Failed("Couldn't unlock. Try again."), Unlock.result(BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT, " "))
        assertEquals(UnlockResult.NoScreenLock, runBlocking { Unlock.ask(ctx, "Unlock") })
    }

    @Test fun copiedSecretsAreMarked() {
        val clip = FromPcIntents.secretClip("a password")
        assertTrue(clip.description.extras.getBoolean("android.content.extra.IS_SENSITIVE"))
        assertEquals("a password", clip.getItemAt(0).text)
    }

    @Test fun kindsOfProtectedItemsInWords() {
        fun item(secret: String, file: Boolean = false) = ShelfItem(id = "1", category = "", kind = "text", secret = secret, has_file = file)
        assertEquals("API key", secretLabel(item("api_key")))
        assertEquals("Protected note", secretLabel(item("something_new")))
        assertEquals("Protected file", secretLabel(item("something_new", file = true)))
    }
}
