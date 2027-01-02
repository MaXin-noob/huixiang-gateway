package tsproto

import java.io.ByteArrayOutputStream
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.ExecutionException
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicInteger

/**
 * TeamSpeak's file browser: folders, uploads and downloads (pictures in the chat, icons, avatars), as WebTS does it.
 * The request goes over the connection (ftinitupload / ftinitdownload); the server answers with a key and a port, and
 * the bytes go over a TCP connection to that port: first the key, then the file.
 *
 * The calls block, so they belong on a background thread (never the connection's). Feed every command to [onCommand].
 */
class FileTransfer internal constructor(
    private val sendCommand: (String) -> Unit,
    private val serverAddress: () -> java.net.InetAddress?,
    private val portOverride: Int? = null,
    private val downloadReadTimeoutMs: Int = TRANSFER_MS,
) {
    constructor(client: TsClient, portOverride: Int? = null) : this(client::sendCommand, { client.serverAddress }, portOverride)

    class Error(message: String, val code: Int = 0) : Exception(message)
    class DownloadFailure(val kind: String, val actual: Long? = null) : java.io.IOException(kind)

    class Cancelled(val disconnected: Boolean = false) : Exception(if (disconnected) "The connection closed" else "Cancelled")

    /** Each request owns its cancellation callbacks, never another download's socket. */
    class DownloadControl {
        private val lock = Any()
        private val callbacks = mutableSetOf<() -> Unit>()
        private var failure: Cancelled? = null

        fun cancel(disconnected: Boolean = false) {
            val pending = synchronized(lock) {
                if (failure != null) return
                failure = Cancelled(disconnected)
                callbacks.toList().also { callbacks.clear() }
            }
            pending.forEach { runCatching { it() } }
        }

        fun check() { synchronized(lock) { failure }?.let { throw it } }
        fun reason(): Cancelled? = synchronized(lock) { failure }

        fun onCancel(action: () -> Unit): AutoCloseable {
            val already = synchronized(lock) {
                if (failure != null) true else { callbacks.add(action); false }
            }
            if (already) runCatching { action() }
            return AutoCloseable { synchronized(lock) { callbacks.remove(action) } }
        }
    }

    companion object {
        private val globalTransfers = AtomicInteger()
        private val globalWaiters = AtomicInteger()
        internal fun globalActiveTransfers(): Int = globalTransfers.get()
        internal fun globalPendingWaiters(): Int = globalWaiters.get()

        const val FILE_EXISTS = 2050
        const val FILE_NOT_FOUND = 2051
        const val WRONG_PASSWORD = 781
        const val NO_PERMISSION = 2568
        const val INVALID_PATH = 2054 // e.g. deleting a name that isn't there
        private const val EMPTY = 1281 // "database empty result set": an empty folder
        private const val ANSWER_MS = 15_000L
        private const val TRANSFER_MS = 120_000
    }

    private class Waiter(val pick: (Command) -> Any?, val result: CompletableFuture<Any?>)

    private val waiters = CopyOnWriteArrayList<Waiter>()
    private val counter = AtomicInteger(0)
    private val slots = Semaphore(4) // a few at once, like WebTS

    internal fun availableSlots(): Int = slots.availablePermits()
    internal fun pendingWaiters(): Int = waiters.size
    // File-list notifications are correlated by folder, not a unique request ID. One list at a time per TS connection.
    private val listPermit = Semaphore(1, true)
    private val lifecycle = Any()
    private val activeTransfers = mutableSetOf<DownloadControl>()
    internal fun activeTransferCount(): Int = synchronized(lifecycle) { activeTransfers.size }
    @Volatile private var disconnected = false

    private fun nextId() = counter.updateAndGet { (it % 65535) + 1 }

    /** Every command from the server (any thread). */
    fun onCommand(cmd: Command) {
        for (w in waiters) {
            if (w.result.isDone) continue
            try {
                val v = w.pick(cmd) ?: continue
                w.result.complete(v)
            } catch (e: Exception) {
                w.result.completeExceptionally(e)
            }
        }
    }

    fun onDisconnected() {
        val (pending, downloads) = synchronized(lifecycle) {
            if (disconnected) return
            disconnected = true
            waiters.toList() to activeTransfers.toList()
        }
        downloads.forEach { it.cancel(disconnected = true) }
        pending.forEach { it.result.completeExceptionally(Error("The connection closed")) }
    }

    @Suppress("UNCHECKED_CAST")
    private fun <T> await(command: String, control: DownloadControl? = null, pick: (Command) -> T?): T {
        val w = Waiter(pick, CompletableFuture())
        synchronized(lifecycle) {
            if (disconnected) throw Cancelled(disconnected = true)
            waiters.add(w)
            globalWaiters.incrementAndGet()
        }
        val registration = control?.onCancel { w.result.completeExceptionally(control.reason()!!) }
        try {
            control?.check()
            if (disconnected) throw Cancelled(disconnected = true)
            sendCommand(command)
            return w.result.get(ANSWER_MS, TimeUnit.MILLISECONDS) as T
        } catch (e: TimeoutException) {
            if (control != null) throw java.net.SocketTimeoutException("TeamSpeak didn't answer")
            throw Error("TeamSpeak didn't answer")
        } catch (e: ExecutionException) {
            val cause = e.cause
            if (cause is Cancelled) throw cause
            control?.check()
            if (disconnected && control != null) throw Cancelled(disconnected = true)
            throw (cause as? Error) ?: Error(cause?.message ?: "failed")
        } finally {
            registration?.close()
            if (waiters.remove(w)) globalWaiters.decrementAndGet()
        }
    }

    private fun answer(cmd: Command, returnCode: String): Pair<Int, String>? {
        if (cmd.name != "error" || cmd["return_code"] != returnCode) return null
        return (cmd["id"]?.toIntOrNull() ?: 0) to cmd["msg"].orEmpty()
    }

    /** A file or folder in a channel's files; [time] in milliseconds (0 when the server gave none). */
    data class Entry(val name: String, val folder: Boolean, val size: Long, val time: Long, val sizeValid: Boolean = true)

    /**
     * What's in a folder of channel [cid]'s files ([path] "/" for the top). An empty folder is an empty list (the server
     * says "empty result set"); a missing one, a wrong password or no permission is an [Error] with the server's code.
     * [cpw] is the channel's password hashed, as when joining.
     */
    fun list(cid: Int, path: String, cpw: String = "", control: DownloadControl? = null): List<Entry> {
        // Concurrent lookups of the same directory must never consume each other's untagged reply.
        while (true) {
            control?.check()
            if (disconnected) throw Cancelled(disconnected = true)
            if (listPermit.tryAcquire(50, TimeUnit.MILLISECONDS)) break
        }
        try {
            control?.check()
            if (disconnected) throw Cancelled(disconnected = true)
            val rc = "ft-${nextId()}"
            val found = ArrayList<Entry>()
            var ours = false // the list's lines come in batches; the first says which folder it is
            await(Commands.build("ftgetfilelist", "cid" to cid, "cpw" to cpw, "path" to path, "return_code" to rc), control) { c ->
                when (c.name) {
                    "notifyfilelist" -> {
                        val first = c.groups.firstOrNull()
                        if (first?.get("cid") != null) ours = first["cid"] == "$cid" && first["path"] == path
                        if (ours) for (g in c.groups) entry(g)?.let { found.add(it) }
                        null
                    }
                    "notifyfilelistfinished" -> if (c["cid"] == "$cid" && c["path"] == path) true else null
                    else -> answer(c, rc)?.let { (id, msg) ->
                        when (id) {
                            0 -> null // the list itself ends with notifyfilelistfinished
                            EMPTY -> true
                            else -> throw Error(msg.ifEmpty { "refused" }, id)
                        }
                    }
                }
            }
            return found
        } finally {
            listPermit.release()
        }
    }

    private fun entry(g: Map<String, String>): Entry? {
        val name = g["name"]?.takeIf { it.isNotEmpty() } ?: return null
        // TeamSpeak 6 gives milliseconds, TeamSpeak 3 seconds
        val time = g["datetime"]?.toLongOrNull()?.let { if (it > 100_000_000_000L) it else it * 1000 } ?: 0
        val size = g["size"]?.toLongOrNull()
        return Entry(name, folder = g["type"] == "0", size = size ?: 0, time = time, sizeValid = size != null && size >= 0)
    }

    /** A folder in a channel's files ("/PocketTS"); one that already exists is fine. */
    fun createDirectory(cid: Int, dirname: String, cpw: String = "") {
        val rc = "ft-${nextId()}"
        val (id, msg) = await(Commands.build("ftcreatedir", "cid" to cid, "cpw" to cpw, "dirname" to dirname, "return_code" to rc)) { answer(it, rc) }
        if (id != 0 && id != FILE_EXISTS) throw Error(msg.ifEmpty { "refused" }, id)
    }

    private class Start(val serverftfid: String, val key: String, val port: Int, val size: Long, val sizeValid: Boolean)

    private fun start(command: String, params: List<Pair<String, Any?>>, started: String, control: DownloadControl? = null): Start {
        val ftid = nextId()
        val rc = "ft-${nextId()}"
        val cmd = Commands.build(command, *(listOf("clientftfid" to ftid) + params + ("return_code" to rc)).toTypedArray())
        return await(cmd, control) { c ->
            val p = c.params
            when {
                c.name == started && p["clientftfid"]?.toIntOrNull() == ftid -> {
                    val port = p["port"]?.toIntOrNull() ?: 0
                    val key = p["ftkey"].orEmpty()
                    if (key.isEmpty() || port !in 1..65535) throw Error("TeamSpeak gave no transfer address")
                    val size = p["size"]?.toLongOrNull()
                    Start(p["serverftfid"].orEmpty(), key, port, size ?: 0, size != null && size >= 0)
                }
                c.name == "notifystatusfiletransfer" && p["clientftfid"]?.toIntOrNull() == ftid ->
                    throw Error(p["msg"].orEmpty().ifEmpty { "refused" }, p["status"]?.toIntOrNull() ?: 0)
                else -> answer(c, rc)?.let { (id, msg) -> if (id != 0) throw Error(msg.ifEmpty { "refused" }, id) else null }
            }
        }
    }

    /** Downloads [name] (a full path) from channel [cid]'s files; refused before reading when over [maxBytes]. */
    fun download(cid: Int, name: String, maxBytes: Long, cpw: String = ""): ByteArray {
        val out = ByteArrayOutputStream()
        download(cid, name, out, cpw, maxBytes)
        return out.toByteArray()
    }

    fun download(cid: Int, name: String, maxBytes: Long, cpw: String, expectedSize: Long, control: DownloadControl, progress: (Long, Long) -> Unit = { _, _ -> }): ByteArray {
        val out = ByteArrayOutputStream(expectedSize.coerceIn(0, 65536).toInt())
        download(cid, name, out, cpw, maxBytes, expectedSize = expectedSize, control = control, progress = progress)
        return out.toByteArray()
    }

    /**
     * Downloads [name] (a full path) from channel [cid]'s files into [out] as it comes, telling [progress] the bytes so
     * far and the size. Refused before reading when over [maxBytes]; [cancelled] stops it ([Cancelled]) between pieces.
     * Returns the size.
     */
    fun download(
        cid: Int, name: String, out: java.io.OutputStream, cpw: String = "", maxBytes: Long = Long.MAX_VALUE,
        progress: (done: Long, size: Long) -> Unit = { _, _ -> }, cancelled: () -> Boolean = { false },
    ): Long = download(cid, name, out, cpw, maxBytes, expectedSize = null, control = DownloadControl(), progress = progress, cancelled = cancelled)

    fun download(
        cid: Int, name: String, out: java.io.OutputStream, cpw: String = "", maxBytes: Long = Long.MAX_VALUE,
        expectedSize: Long? = null, control: DownloadControl,
        progress: (done: Long, size: Long) -> Unit = { _, _ -> }, cancelled: () -> Boolean = { false },
    ): Long {
        synchronized(lifecycle) {
            if (disconnected) throw Cancelled(disconnected = true)
            if (activeTransfers.add(control)) globalTransfers.incrementAndGet()
        }
        var acquired = false
        var started: Start? = null
        var completed = false
        try {
            fun checkCancelled() {
                control.check()
                if (cancelled()) throw Cancelled()
            }
            while (!acquired) {
                checkCancelled()
                acquired = slots.tryAcquire(100, TimeUnit.MILLISECONDS)
            }
            checkCancelled()
            val s = start("ftinitdownload", listOf("name" to name, "cid" to cid, "cpw" to cpw, "seekpos" to 0), "notifystartdownload", control)
            started = s
            checkCancelled()
            if (expectedSize != null && (!s.sizeValid || s.size != expectedSize)) throw DownloadFailure("size_changed", s.size.takeIf { s.sizeValid })
            if (s.size > maxBytes) throw DownloadFailure("size_limit", s.size)
            if (s.size == 0L) { completed = true; return 0 }
            val host = serverAddress() ?: throw Cancelled(disconnected = true)
            Socket().use { sock ->
                // Register before connect; closing from another thread also wakes a blocked read.
                control.onCancel { sock.close() }.use {
                    checkCancelled()
                    try {
                        sock.connect(InetSocketAddress(host, portOverride ?: s.port), 10_000)
                    } catch (e: java.io.IOException) {
                        control.check()
                        throw DownloadFailure("connect_failed").also { it.initCause(e) }
                    }
                    sock.soTimeout = downloadReadTimeoutMs
                    sock.getOutputStream().apply { write(s.key.toByteArray(Charsets.US_ASCII)); flush() }
                    val input = sock.getInputStream()
                    val buf = ByteArray(65536)
                    var done = 0L
                    progress(0, s.size)
                    while (done < s.size) {
                        checkCancelled()
                        val n = input.read(buf, 0, minOf(buf.size.toLong(), s.size - done).toInt())
                        if (n <= 0) throw DownloadFailure("early_eof", done)
                        checkCancelled()
                        try { out.write(buf, 0, n) } catch (e: java.io.IOException) { throw DownloadFailure("http_write", done).also { it.initCause(e) } }
                        done += n
                        progress(done, s.size)
                    }
                    checkCancelled()
                    completed = true
                    return done
                }
            }
        } catch (e: Exception) {
            control.check()
            throw e
        } finally {
            if (!completed && !disconnected) {
                started?.serverftfid?.takeIf { it.isNotEmpty() }?.let { id ->
                    runCatching { sendCommand(Commands.build("ftstop", "serverftfid" to id, "delete" to 0)) }
                }
            }
            if (acquired) slots.release()
            synchronized(lifecycle) { if (activeTransfers.remove(control)) globalTransfers.decrementAndGet() }
        }
    }

    /** Uploads [data] as [name] (a full path) into channel [cid]'s files (channel 0: the server's own, e.g. "/avatar"). */
    fun upload(cid: Int, name: String, data: ByteArray, cpw: String = "", overwrite: Boolean = false) =
        upload(cid, name, data.inputStream(), data.size.toLong(), cpw, overwrite)

    /**
     * Uploads [size] bytes from [input] as [name] (a full path) into channel [cid]'s files, telling [progress] the bytes
     * sent so far. A name already there is refused ([FILE_EXISTS]) unless [overwrite]; [cancelled] stops it
     * ([Cancelled]) between pieces, and the server drops the part it got.
     */
    fun upload(
        cid: Int, name: String, input: java.io.InputStream, size: Long, cpw: String = "", overwrite: Boolean = false,
        progress: (done: Long, size: Long) -> Unit = { _, _ -> }, cancelled: () -> Boolean = { false },
    ) {
        val control = DownloadControl()
        synchronized(lifecycle) {
            if (disconnected) throw Cancelled(disconnected = true)
            if (activeTransfers.add(control)) globalTransfers.incrementAndGet()
        }
        var acquired = false
        var started: Start? = null
        var completed = false
        // Closing a cancelled request body wakes the HTTP read; closing its own TCP socket wakes the TS write.
        val inputCancel = control.onCancel { input.close() }
        try {
            fun checkCancelled() {
                control.check()
                if (cancelled()) throw Cancelled()
            }
            while (!acquired) {
                checkCancelled()
                acquired = slots.tryAcquire(100, TimeUnit.MILLISECONDS)
            }
            checkCancelled()
            val s = start(
                "ftinitupload",
                listOf("name" to name, "cid" to cid, "cpw" to cpw, "size" to size, "overwrite" to if (overwrite) 1 else 0, "resume" to 0),
                "notifystartupload", control,
            )
            started = s
            val host = serverAddress() ?: throw Cancelled(disconnected = true)
            Socket().use { sock ->
                control.onCancel { sock.close() }.use {
                    checkCancelled()
                    sock.connect(InetSocketAddress(host, portOverride ?: s.port), 10_000)
                    sock.soTimeout = TRANSFER_MS
                    val out = sock.getOutputStream()
                    out.write(s.key.toByteArray(Charsets.US_ASCII))
                    val buf = ByteArray(65536)
                    var done = 0L
                    progress(0, size)
                    while (done < size) {
                        checkCancelled()
                        val n = input.read(buf, 0, minOf(buf.size.toLong(), size - done).toInt())
                        checkCancelled()
                        if (n <= 0) throw Error("The file ended early")
                        out.write(buf, 0, n)
                        done += n
                        progress(done, size)
                    }
                    checkCancelled()
                    out.flush()
                    sock.shutdownOutput()
                    // Preserve the existing server-close wait, but do not report success after cancellation.
                    try { while (sock.getInputStream().read() >= 0) checkCancelled() }
                    catch (_: java.io.IOException) { checkCancelled() }
                    checkCancelled()
                }
            }
            completed = true
        } catch (e: Exception) {
            control.check()
            throw e
        } finally {
            inputCancel.close()
            if (!completed && !disconnected) started?.serverftfid?.takeIf { it.isNotEmpty() }?.let { id ->
                runCatching { sendCommand(Commands.build("ftstop", "serverftfid" to id, "delete" to 1)) }
            }
            if (acquired) slots.release()
            synchronized(lifecycle) { if (activeTransfers.remove(control)) globalTransfers.decrementAndGet() }
        }
    }

    /** Deletes [name] (a full path) from channel [cid]'s files; a folder goes with everything in it. */
    fun delete(cid: Int, name: String, cpw: String = "") {
        val rc = "ft-${nextId()}"
        val (id, msg) = await(Commands.build("ftdeletefile", "cid" to cid, "cpw" to cpw, "name" to name, "return_code" to rc)) { answer(it, rc) }
        if (id != 0) throw Error(msg.ifEmpty { "refused" }, id)
    }

    /**
     * Renames (or moves, with another folder in [to]) [from] to [to], both full paths in channel [cid]'s files. The
     * server replaces a file already called [to] without a word: check first.
     */
    fun rename(cid: Int, from: String, to: String, cpw: String = "") {
        val rc = "ft-${nextId()}"
        val cmd = Commands.build("ftrenamefile", "cid" to cid, "cpw" to cpw, "tcid" to cid, "tcpw" to cpw, "oldname" to from, "newname" to to, "return_code" to rc)
        val (id, msg) = await(cmd) { answer(it, rc) }
        if (id != 0) throw Error(msg.ifEmpty { "refused" }, id)
    }
}
