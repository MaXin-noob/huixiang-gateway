package web

import web.security.*

import io.ktor.server.engine.embeddedServer
import io.ktor.server.netty.Netty
import io.ktor.server.engine.ApplicationEngine
import io.ktor.server.engine.EmbeddedServer
import kotlinx.coroutines.runBlocking
import tsproto.Commands
import tsproto.Command
import tsproto.FileTransfer
import tsproto.Json
import java.io.File
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.URI
import java.net.URLEncoder
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.net.http.WebSocket
import java.security.MessageDigest
import java.time.Duration
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CompletionStage
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

/** Real HTTP and WS on loopback, real gateway routes and WebSession lifecycle,
 * fake TS command responses and real TCP transfer sockets. Never connects to a TS server. */
internal class DownloadNettyFixture(private val accessToken: String? = null, private val readTimeoutMs: Int = 120000) : AutoCloseable {
    enum class Mode { FULL, EMPTY_EOF, PARTIAL_EOF, BLOCK, WAIT_INIT, RESET }
    data class Spec(val directorySize: String?, val initSize: String? = directorySize, val mode: Mode = Mode.FULL)
    val block = ByteArray(65536) { (it % 251).toByte() }
    private val pool = Executors.newCachedThreadPool()
    private val sockets = ConcurrentHashMap.newKeySet<Socket>()
    private val listeners = ConcurrentHashMap.newKeySet<ServerSocket>()
    val activeSockets = AtomicInteger()
    fun activeSessions() = sessions.size
    fun pendingListeners() = listeners.size
    val openedSockets = AtomicInteger()
    val initRequests = AtomicInteger()
    val stops = AtomicInteger()
    private val client = HttpClient.newBuilder().connectTimeout(Duration.ofSeconds(3)).build()
    private val engine = embeddedServer(Netty, port = 0, host = "127.0.0.1") {
        gateway(File("gateway-test-no-dist"), Access(emptySet(), accessToken), ChannelHistory(null))
    }.start(wait = false)
    val port = runBlocking { engine.engine.resolvedConnectors().single().port }
    val wsUri = URI.create("ws://127.0.0.1:$port/ws")
    private val sessions = ConcurrentHashMap.newKeySet<Session>()
    fun session(specs: Map<String, Spec>): Session {
        val listener = Listener()
        val ws = client.newWebSocketBuilder().buildAsync(wsUri, listener).get(5, TimeUnit.SECONDS)
        if (accessToken != null) ws.sendText(Json.write(mapOf("t" to "auth", "token" to accessToken)), true).get(3, TimeUnit.SECONDS)
        ws.sendText(Json.write(mapOf("t" to "leave")), true).get(3, TimeUnit.SECONDS)
        val token = listener.token.get(5, TimeUnit.SECONDS)
        val session = WebSession.byFile(token) ?: error("no real session")
        lateinit var transfer: FileTransfer
        val sendLock = Any()
        transfer = FileTransfer({ raw ->
            synchronized(sendLock) {
                val c = Commands.parse(raw)
                when (c.name) {
                    "ftgetfilelist" -> {
                        val groups = specs.map { (name, spec) ->
                            buildMap {
                                put("cid", c["cid"]!!); put("path", c["path"]!!); put("name", name); put("type", if (name == "folder") "0" else "1")
                                if (spec.directorySize != null) put("size", spec.directorySize)
                            }
                        }
                        transfer.onCommand(Command("notifyfilelist", groups))
                        transfer.onCommand(Command("notifyfilelistfinished", listOf(mapOf("cid" to c["cid"]!!,"path" to c["path"]!!))))
                    }
                    "ftinitdownload" -> {
                        val spec = specs[c["name"]!!.substringAfterLast('/')] ?: error("unknown fake file")
                        initRequests.incrementAndGet()
                        if (spec.mode != Mode.WAIT_INIT) {
                            val n = spec.initSize?.toLongOrNull() ?: 0
                            val server = if (n > 0 && n <= WebSession.MAX_FILE_BYTES && spec.initSize == spec.directorySize) {
                                ServerSocket(0, 1, InetAddress.getLoopbackAddress()).also { srv ->
                                    listeners.add(srv)
                                    srv.soTimeout = 5000
                                    pool.submit {
                                        try {
                                            srv.use {
                                                val sock = srv.accept()
                                                sockets.add(sock); activeSockets.incrementAndGet(); openedSockets.incrementAndGet()
                                                try {
                                                    sock.use {
                                                        sock.getInputStream().readNBytes(3)
                                                        if (spec.mode == Mode.BLOCK) {
                                                            sock.soTimeout = 12000
                                                            while (sock.getInputStream().read() != -1) Unit
                                                        } else if(spec.mode == Mode.RESET) {
                                                            sock.setSoLinger(true,0)
                                                        } else {
                                                            var remaining = when (spec.mode) { Mode.EMPTY_EOF -> 0; Mode.PARTIAL_EOF -> n / 2; else -> n }
                                                            val out = sock.getOutputStream()
                                                            while (remaining > 0) {
                                                                val chunk = minOf(remaining, block.size.toLong()).toInt()
                                                                out.write(block, 0, chunk)
                                                                remaining -= chunk
                                                            }
                                                            out.flush()
                                                        }
                                                    }
                                                } finally { sockets.remove(sock); activeSockets.decrementAndGet() }
                                            }
                                        } catch (_: Exception) {} finally { listeners.remove(srv) }
                                    }
                                }
                            } else null
                            val params = buildMap {
                                put("clientftfid",c["clientftfid"]!!); put("serverftfid",c["clientftfid"]!!); put("ftkey","key")
                                put("port",(server?.localPort ?: 1).toString())
                                if (spec.initSize != null) put("size",spec.initSize)
                            }
                            transfer.onCommand(Command("notifystartdownload",listOf(params)))
                        }
                    }
                    "ftstop" -> {stops.incrementAndGet()}
                    else -> error("unexpected simulated command ${c.name}")
                }
            }
        }, { InetAddress.getLoopbackAddress() }, downloadReadTimeoutMs=readTimeoutMs)
        val field = WebSession::class.java.getDeclaredField("ft").apply { isAccessible = true }
        field.set(session, transfer)
        return Session(ws, listener, token, transfer).also { sessions.add(it) }
    }
    class Listener : WebSocket.Listener {
        val token = CompletableFuture<String>()
        val pongs = LinkedBlockingQueue<String>()
        val ended = CompletableFuture<Unit>()
        private val partial = StringBuilder()
        override fun onOpen(ws: WebSocket) { ws.request(1) }
        override fun onText(ws: WebSocket, data: CharSequence, last: Boolean): CompletionStage<*>? {
            partial.append(data)
            if (last) {
                val m = Json.parse(partial.toString()) as? Map<*, *>
                partial.setLength(0)
                (m?.get("fileToken") as? String)?.let {token.complete(it)}
                if (m?.get("t") == "pong") (m["v"] as? String)?.let { pongs.offer(it) }
            }
            ws.request(1)
            return null
        }
        override fun onClose(ws: WebSocket, statusCode: Int, reason: String): CompletionStage<*>? { ended.complete(Unit); return null }
        override fun onError(ws: WebSocket, error: Throwable) { ended.complete(Unit); token.completeExceptionally(error) }
    }
    inner class Session(private val ws: WebSocket, private val listener: Listener, val token: String, val transfer: FileTransfer) : AutoCloseable {
        fun ping() {
            val id = java.util.UUID.randomUUID().toString()
            ws.sendText(Json.write(mapOf("t" to "ping", "v" to id)), true).get(3, TimeUnit.SECONDS)
            assertEquals(id, listener.pongs.poll(3, TimeUnit.SECONDS))
        }
        fun request(name: String) = requestWithToken(name, token)
        override fun close() {
            if (!sessions.remove(this)) return
            runCatching { ws.sendClose(WebSocket.NORMAL_CLOSURE, "test close").get(3, TimeUnit.SECONDS); listener.ended.get(3, TimeUnit.SECONDS) }
            ws.abort()
            await(3000) { WebSession.byFile(token) == null }
            val slotsField = FileTransfer::class.java.getDeclaredField("slots").apply { isAccessible = true }
            val slots = slotsField.get(transfer) as java.util.concurrent.Semaphore
            val waiterField = FileTransfer::class.java.getDeclaredField("waiters").apply { isAccessible = true }
            val waiters = waiterField.get(transfer) as Collection<*>
            await(3000) { slots.availablePermits() == 4 && waiters.isEmpty() }
        }
    }
    fun requestWithToken(name: String, token: String) = HttpRequest.newBuilder(
        URI.create("http://127.0.0.1:$port/files/download?cid=1&path=" + URLEncoder.encode("/$name", Charsets.UTF_8)))
        .timeout(Duration.ofSeconds(15)).header("X-File-Token", token).GET().build()
    fun bytes(request: HttpRequest): HttpResponse<ByteArray> {
        val future = async(request)
        try { return future.get(10, TimeUnit.SECONDS) } finally { if (!future.isDone) future.cancel(true) }
    }
    fun async(request: HttpRequest) = client.sendAsync(request, HttpResponse.BodyHandlers.ofByteArray())
    fun check(request: HttpRequest, n: Long) {
        val response = client.send(request, HttpResponse.BodyHandlers.ofInputStream())
        assertEquals(200, response.statusCode())
        assertEquals(n.toString(), response.headers().firstValue("Content-Length").orElse(""))
        assertEquals("application/octet-stream", response.headers().firstValue("Content-Type").orElse("").substringBefore(';'))
        var size = 0L
        val digest = MessageDigest.getInstance("SHA-256")
        response.body().use { input ->
            val buffer = ByteArray(65536)
            while (true) { val got = input.read(buffer); if (got < 0) break; size += got; digest.update(buffer,0,got) }
        }
        assertEquals(n,size)
        val expected = MessageDigest.getInstance("SHA-256")
        var remaining = n
        while(remaining > 0) {val k = minOf(remaining,block.size.toLong()).toInt();expected.update(block,0,k);remaining-=k}
        assertTrue(expected.digest().contentEquals(digest.digest()))
    }
    fun await(ms: Long, cond: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(ms)
        while (!cond() && System.nanoTime() < deadline) Thread.sleep(10)
        assertTrue(cond(), "condition not satisfied within $ms ms")
    }
    fun health() { assertTrue(checkGatewayHealth(wsUri, accessToken)) }
    fun exerciseRound() {
        val good = mapOf("good" to Spec("1024"))
        session(good).use { other ->
            session(mapOf("blocked" to Spec("1024", mode=Mode.BLOCK))).use { victim ->
                val previous = openedSockets.get()
                val requests = (1..3).map { async(victim.request("blocked")) }
                try {
                    await(3000) { openedSockets.get() >= previous+3 }
                    victim.close()
                    requests.forEach {
                        try { assertTrue(it.get(3,TimeUnit.SECONDS).statusCode()!=200) }
                        catch (_: java.util.concurrent.ExecutionException) { /* connection aborted */ }
                    }
                    await(3000) { activeSockets.get() == 0 }
                    other.ping()
                    check(other.request("good"),1024)
                } finally { requests.forEach { it.cancel(true) } }
            }
        }
        await(3000) { activeSockets.get()==0 }
    }
    override fun close() {
        sessions.toList().forEach { runCatching { it.close() } }
        sockets.forEach { runCatching { it.close() } }
        listeners.forEach { runCatching { it.close() } }
        pool.shutdownNow()
        engine.stop(500,3000)
    }
}

class DownloadNettyIntegrationTest {
    @Test fun boundariesAndMetadata() = DownloadNettyFixture().use { f ->
        val sizes = listOf(0L,1,1024,65535,65536,65537,10L*1024*1024,WebSession.MAX_FILE_BYTES)
        val specs = sizes.associate { "size$it" to DownloadNettyFixture.Spec(it.toString()) } + mapOf(
            "oversize" to DownloadNettyFixture.Spec((WebSession.MAX_FILE_BYTES+1).toString()),
            "missing" to DownloadNettyFixture.Spec(null),"negative" to DownloadNettyFixture.Spec("-1"),"bad" to DownloadNettyFixture.Spec("x"),
            "folder" to DownloadNettyFixture.Spec("0"),"zeroBad" to DownloadNettyFixture.Spec("0",null),
            "bigger" to DownloadNettyFixture.Spec("1024","1025"),"smaller" to DownloadNettyFixture.Spec("1024","1023"))
        f.session(specs).use { s ->
            sizes.forEach { f.check(s.request("size$it"), it) }
            for(n in listOf("missing","negative","bad","zeroBad","bigger","smaller")) assertEquals(502,f.bytes(s.request(n)).statusCode(),n)
            assertEquals(413,f.bytes(s.request("oversize")).statusCode())
            assertEquals(400,f.bytes(s.request("folder")).statusCode())
            assertEquals(404,f.bytes(s.request("not-found")).statusCode())
            assertEquals(401,f.bytes(f.requestWithToken("size1","invalid")).statusCode())
            f.health()
        }
    }
    @Test fun eofAndHttpCancel() = DownloadNettyFixture().use { f ->
        f.session(mapOf("empty" to DownloadNettyFixture.Spec("1024",mode=DownloadNettyFixture.Mode.EMPTY_EOF),
            "partial" to DownloadNettyFixture.Spec("1024",mode=DownloadNettyFixture.Mode.PARTIAL_EOF),
            "stream-partial" to DownloadNettyFixture.Spec("65537",mode=DownloadNettyFixture.Mode.PARTIAL_EOF),
            "block" to DownloadNettyFixture.Spec("1024",mode=DownloadNettyFixture.Mode.BLOCK),"good" to DownloadNettyFixture.Spec("1"))).use { s ->
            for(n in listOf("empty","partial")) assertEquals(502,f.bytes(s.request(n)).statusCode())
            val truncated=runCatching{f.bytes(s.request("stream-partial"))}
            assertTrue(truncated.exceptionOrNull() !is java.util.concurrent.TimeoutException, "Client waited for missing body bytes")
            assertTrue(truncated.isFailure || truncated.getOrThrow().statusCode()!=200)
            val previous=f.openedSockets.get()
            val req=f.async(s.request("block"))
            f.await(3000){f.openedSockets.get()>previous}
            req.cancel(true)
            f.await(3000){f.activeSockets.get()==0}
            f.check(s.request("good"),1)
            s.ping()
        }
    }
    @Test fun fourSlotsAndWaitingThenReconnect() = DownloadNettyFixture().use { f ->
        val specs=mapOf("block" to DownloadNettyFixture.Spec("1",mode=DownloadNettyFixture.Mode.BLOCK),
            "good" to DownloadNettyFixture.Spec("1024"),"init" to DownloadNettyFixture.Spec("1",mode=DownloadNettyFixture.Mode.WAIT_INIT))
        f.session(specs).use { a ->
            val previous=f.openedSockets.get()
            val requests=(1..4).map{f.async(a.request("block"))}
            f.await(3000){f.openedSockets.get()>=previous+4}
            val fifth=f.async(a.request("good"))
            Thread.sleep(100)
            assertTrue(!fifth.isDone)
            requests.forEach{it.cancel(true)}
            assertEquals(200,fifth.get(3,TimeUnit.SECONDS).statusCode())
            val initial=f.initRequests.get()
            val pending=f.async(a.request("init"))
            f.await(3000){f.initRequests.get()>initial}
            a.close()
            assertTrue(runCatching{pending.get(3,TimeUnit.SECONDS)}.getOrNull()?.statusCode()!=200)
            f.session(specs).use{b->f.check(b.request("good"),1024);b.ping()}
        }
    }
    @Test fun blockedReadTimeoutAndUpstreamReset() = DownloadNettyFixture(readTimeoutMs=250).use { f ->
        f.session(mapOf("timeout" to DownloadNettyFixture.Spec("1024",mode=DownloadNettyFixture.Mode.BLOCK),
            "reset" to DownloadNettyFixture.Spec("1024",mode=DownloadNettyFixture.Mode.RESET),
            "good" to DownloadNettyFixture.Spec("1"))).use { s ->
            assertEquals(504,f.bytes(s.request("timeout")).statusCode())
            assertEquals(502,f.bytes(s.request("reset")).statusCode())
            f.check(s.request("good"),1);s.ping()
            f.await(3000){f.activeSockets.get()==0}
        }
    }
    @Test fun actualBusinessProbeWithAndWithoutToken() {
        DownloadNettyFixture().use{it.health()}
        DownloadNettyFixture("isolated-test-token").use{it.health();assertTrue(!checkGatewayHealth(it.wsUri,"wrong",3000))}
    }
    @Test fun oneHundredDisconnectRounds() = DownloadNettyFixture().use { f ->
        repeat(100) { round ->
            try {
                f.exerciseRound()
                if (round % 10 == 0) f.health()
            } catch (error: Throwable) {
                throw AssertionError("disconnect round ${round + 1}: sockets=${f.activeSockets.get()}, sessions=${f.activeSessions()}, listeners=${f.pendingListeners()}, opened=${f.openedSockets.get()}", error)
            }
        }
        f.health()
    }
}
