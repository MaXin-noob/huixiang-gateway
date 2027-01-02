package web

import web.security.*

import io.ktor.server.engine.embeddedServer
import io.ktor.server.netty.Netty
import kotlinx.coroutines.runBlocking
import tsproto.Json
import tsproto.TsClient
import java.net.URI
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.net.http.WebSocket
import java.nio.ByteBuffer
import java.nio.file.Files
import java.time.Duration
import java.util.concurrent.CompletableFuture
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.test.*
import web.websocket.parseVoiceFrame

/** Offline protocol contract: actual Netty, no external TS, auth-provider or microphone traffic. */
class GatewayCompatibilityTest {
    private class Peer : WebSocket.Listener {
        val messages = LinkedBlockingQueue<Map<*, *>>()
        val closed = CompletableFuture<Int>()
        private val text = StringBuilder()
        override fun onOpen(ws: WebSocket) { ws.request(1) }
        override fun onText(ws: WebSocket, data: CharSequence, last: Boolean): java.util.concurrent.CompletionStage<*>? {
            text.append(data)
            if (last) { (Json.parse(text.toString()) as? Map<*, *>)?.let(messages::offer); text.setLength(0) }
            ws.request(1)
            return null
        }
        override fun onClose(ws: WebSocket, statusCode: Int, reason: String): java.util.concurrent.CompletionStage<*>? {
            closed.complete(statusCode); return null
        }
        override fun onError(ws: WebSocket, error: Throwable) { closed.completeExceptionally(error) }
        fun next(type: String): Map<*, *> {
            val end = System.nanoTime() + TimeUnit.SECONDS.toNanos(5)
            while (true) {
                val remaining = end - System.nanoTime()
                check(remaining > 0) { "missing $type" }
                val msg = messages.poll(remaining, TimeUnit.NANOSECONDS) ?: error("missing $type")
                if (msg["t"] == type) return msg
            }
        }
    }

    @Test fun routesAndStaticContract() {
        val dir = Files.createTempDirectory("gateway-contract").toFile()
        dir.resolve("index.html").writeText("fixture index")
        dir.resolve("assets").mkdir()
        dir.resolve("assets/hash.js").writeText("fixture script")
        val engine = embeddedServer(Netty, port=0, host="127.0.0.1") {
            gateway(dir, Access(emptySet(), "test-token"), ChannelHistory(null))
        }.start(wait=false)
        try {
            val port = runBlocking { engine.engine.resolvedConnectors().single().port }
            val http = HttpClient.newBuilder().connectTimeout(Duration.ofSeconds(3)).followRedirects(HttpClient.Redirect.NEVER).build()
            fun request(method: String, path: String, status: Int, origin: String? = null): HttpResponse<String> {
                val req = HttpRequest.newBuilder(URI.create("http://127.0.0.1:$port$path"))
                    .timeout(Duration.ofSeconds(5)).method(method, HttpRequest.BodyPublishers.noBody())
                origin?.let { req.header("Origin", it) }
                val result = http.send(req.build(), HttpResponse.BodyHandlers.ofString())
                assertEquals(status, result.statusCode(), "$method $path")
                return result
            }
            assertEquals("ok", request("GET", "/healthz", 200).body())
            assertEquals(mapOf("required" to true), Json.parse(request("GET", "/auth", 200).body()))
            for (p in listOf("/rtc/token", "/rtc/state", "/server/banner", "/server/password", "/account/avatar", "/files/upload", "/files/mkdir", "/files/rename"))
                request("POST", p, 401)
            for (p in listOf("/files", "/account/avatar")) request("DELETE", p, 401)
            request("GET", "/files/download", 401)
            for (p in listOf("/server-banner/bad", "/avatar/none/1", "/icon/none/1", "/cloud-avatar/invalid")) request("GET", p, 404)
            request("POST", "/account/resume", 404)
            val cookie = request("DELETE", "/account/resume", 204).headers().firstValue("set-cookie").orElseThrow()
            assertTrue(cookie.contains("HttpOnly") && cookie.contains("SameSite=Lax") && cookie.contains("Max-Age=0"))
            request("GET", "/auth/github/start", 503)
            for (p in listOf("/auth/github/callback", "/auth/github/bind/start", "/auth/github/bind/callback",
                "/auth/mapay/start", "/auth/mapay/bind/start", "/auth/mapay/callback/invalid")) request("GET", p, 302)
            assertEquals(false, (Json.parse(request("GET", "/auth/github/status", 200).body()) as Map<*, *>)["bound"])
            assertTrue((Json.parse(request("GET", "/auth/mapay/status", 200).body()) as Map<*, *>).containsKey("bindings"))
            request("POST", "/auth/github/unbind", 503)
            request("POST", "/auth/mapay/unbind?type=qq", 503)
            request("POST", "/rtc/token", 403, "https://untrusted.invalid")
            assertEquals("fixture index", request("GET", "/", 200).body())
            assertEquals("fixture index", request("GET", "/client/route", 200).body())
            assertTrue(request("GET", "/assets/hash.js", 200).headers().firstValue("Cache-Control").orElseThrow().contains("immutable"))
            request("GET", "/missing.js", 404)
        } finally { engine.stop(100,1000); dir.deleteRecursively() }
    }

    @Test fun realWebSocketAuthUnknownMessagesSnapshotReleaseAndLimit() {
        val engine = embeddedServer(Netty, port=0, host="127.0.0.1") {
            gateway(java.io.File("gateway-test-no-dist"), Access(emptySet(), "test-token"), ChannelHistory(null))
        }.start(wait=false)
        val sockets = mutableListOf<WebSocket>()
        try {
            val port = runBlocking { engine.engine.resolvedConnectors().single().port }
            val http = HttpClient.newHttpClient()
            fun open(origin: String? = null): Pair<WebSocket, Peer> {
                val listener = Peer()
                val builder = http.newWebSocketBuilder().connectTimeout(Duration.ofSeconds(3))
                origin?.let { builder.header("Origin", it) }
                return builder.buildAsync(URI.create("ws://127.0.0.1:$port/ws"),listener).get(5,TimeUnit.SECONDS).also(sockets::add) to listener
            }
            val (bad, badPeer) = open()
            bad.sendText("{\"t\":\"auth\",\"token\":\"wrong\"}",true).join()
            assertEquals(1008,badPeer.closed.get(5,TimeUnit.SECONDS))
            val (blocked, blockedPeer)=open("https://untrusted.invalid")
            assertEquals(1008, blockedPeer.closed.get(5, TimeUnit.SECONDS))
            fun authorized(): Pair<WebSocket,Peer> {
                val (ws,p)=open()
                ws.sendText("{\"t\":\"auth\",\"token\":\"test-token\"}",true).join()
                p.next("ready")
                return ws to p
            }
            val (ws,p)=authorized()
            ws.sendText("bad json",true).join()
            ws.sendText("{\"t\":\"unknown\"}",true).join()
            ws.sendBinary(ByteBuffer.wrap(byteArrayOf(1,99,12)),true).join()
            ws.sendText("{\"t\":\"ping\",\"v\":\"probe\"}",true).join()
            val pong=p.next("pong"); assertEquals("probe",pong["v"]);assertEquals(true,pong["recovery"])
            ws.sendText("{\"t\":\"leave\"}",true).join()
            val snapshot=p.next("state")
            assertEquals(setOf("t","phase","recovery","voiceUid","disconnect","joinError","error","address","nickname","serverName","welcome","ownId","ownChannel","inputMuted","outputMuted","away","awayMessage","clientCount","fileToken","avatarToken","webLive","server","tree"),snapshot.keys)
            assertEquals("idle",snapshot["phase"])
            val token=snapshot["fileToken"] as String
            assertNotNull(WebSession.byFile(token))
            repeat(3){ authorized() }
            val (_, overflow)=open()
            assertEquals(1013, overflow.closed.get(5,TimeUnit.SECONDS))
            ws.sendClose(1000,"done").join()
            p.closed.get(5,TimeUnit.SECONDS)
            val until=System.nanoTime()+TimeUnit.SECONDS.toNanos(5)
            while(WebSession.byFile(token)!=null && System.nanoTime()<until) Thread.sleep(10)
            assertNull(WebSession.byFile(token))
            authorized()
        } finally {
            sockets.forEach { runCatching { it.abort() } }
            engine.stop(100,1000)
        }
    }

    @Test fun uplinkVoiceParserAcceptsCodec4and5IncludingStop() {
        val speech = assertNotNull(parseVoiceFrame(byteArrayOf(1,4,7,8)))
        assertEquals(4, speech.codec)
        assertContentEquals(byteArrayOf(7,8),speech.opus)
        val stop = assertNotNull(parseVoiceFrame(byteArrayOf(1,5)))
        assertEquals(5, stop.codec)
        assertTrue(stop.opus.isEmpty())
        for (bad in listOf(byteArrayOf(),byteArrayOf(1),byteArrayOf(1,3),byteArrayOf(2,4,0,1))) assertNull(parseVoiceFrame(bad))
    }

    @Test fun downlinkVoiceAndStopKeepWireFormat() {
        val binary = mutableListOf<ByteArray>()
        val s = WebSession(object:WebSession.Sink {
            override fun text(json:String)=Unit
            override fun binary(bytes:ByteArray){ binary.add(bytes) }
        },ChannelHistory(null))
        try {
            s.onVoice(TsClient.Voice(1,0x1234,4,byteArrayOf(7,8),false))
            s.onVoice(TsClient.Voice(2,0x1234,5,byteArrayOf(),false))
            assertContentEquals(byteArrayOf(2,4,0x12,0x34,7,8),binary[0])
            assertContentEquals(byteArrayOf(2,5,0x12,0x34),binary[1])
        } finally { s.close() }
    }
}

