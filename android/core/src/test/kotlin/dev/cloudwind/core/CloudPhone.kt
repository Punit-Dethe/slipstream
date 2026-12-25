package dev.cloudwind.core

import java.io.File

object PlainSecrets : CloudSecrets {
    override fun seal(text: String) = text.reversed()
    override fun open(sealed: String) = sealed.reversed()
}

/** A phone with its collections, its files and its view of the cloud, which survives [restart]. */
class CloudPhone(number: Int, private val cloud: FakeDrive, root: File) : CloudFiles {
    val device = TestDevice(number)
    val library get() = device.library
    val dir = File(root, "phone-$number").apply { mkdirs() }
    val cache get() = device.files.cache
    var unmetered = true
    override var releases = true
    lateinit var drive: DriveStore
    lateinit var engine: CloudEngine
    init {
        device.files.root = dir
        restart()
    }

    fun restart(access: DriveAccess = DriveAccess { "good" }) {
        device.restart()
        drive = DriveStore(device.db, cloud.connect(), access, PlainSecrets, sleep = {})
        engine = CloudEngine(device.db, library, drive, this, File(dir, "cloud"), device.id, { device.time })
        engine.open("account")
    }

    fun sync() = engine.sync()
    fun files() = engine.sendFiles({ unmetered })
    val writer get() = device.db.query("SELECT writer FROM cloud_state") { it.string(0) }.single()

    /** A file the user adds on this phone, of which it then has the only copy. */
    fun add(collection: String, name: String, bytes: ByteArray, mime: String = "application/pdf"): StagedFile {
        val file = File(dir, name).apply { writeBytes(bytes) }
        return Digests.of(file).also { library.addFile(collection, mime.startsWith("image/"), name, mime, file.path, it, "Phone") }
    }

    override fun here() = cache + library.originals().associate { it.sha256 to File(it.path) }.filterValues { it.isFile }
    override fun thumbnail(file: File, mime: String?, limit: Int): ByteArray? = "small ${file.length()}".toByteArray()
    override fun confirmed(sha256: String) {
        library.original(sha256)?.let { cache[sha256] = File(it.path) }
        library.confirmed(sha256)
    }
}
