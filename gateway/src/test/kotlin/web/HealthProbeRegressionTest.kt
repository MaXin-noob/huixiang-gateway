package web

import io.ktor.server.engine.embeddedServer
import io.ktor.server.netty.Netty
import io.ktor.server.routing.routing
import io.ktor.server.routing.get
import io.ktor.server.response.respondText
import io.ktor.server.websocket.WebSockets
import io.ktor.server.websocket.webSocket
import io.ktor.server.application.install
import io.ktor.websocket.Frame
import io.ktor.websocket.readText
import kotlinx.coroutines.runBlocking
import tsproto.Json
import java.net.URI
import java.util.concurrent.atomic.AtomicInteger
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class HealthProbeRegressionTest {
    private fun runProbe(mode: String): Pair<Boolean, Int> {
        val count = AtomicInteger()
        val engine = embeddedServer(Netty, port=0, host="127.0.0.1") {
            install(WebSockets)
            routing {
                get("/healthz") { call.respondText("ok") }
                webSocket("/ws") {
                    val index = count.incrementAndGet()
                    for (frame in incoming) {
                        if (frame !is Frame.Text) continue
                        val message = Json.parse(frame.readText()) as Map<*, *>
                        if (message["t"] != "ping") continue
                        val reply = Json.write(mapOf("t" to "pong","v" to message["v"]))
                        when(mode) {
                            "wrong" -> send(Frame.Text(Json.write(mapOf("t" to "pong","v" to "wrong"))))
                            "none" -> Unit
                            "close" -> return@webSocket
                            "secondFails" -> if (index!=2) send(Frame.Text(reply))
                            "fragment" -> { val mid=reply.length/2; send(Frame.Text(false,reply.substring(0,mid).toByteArray())); send(Frame.Text(true,reply.substring(mid).toByteArray())) }
                            else -> send(Frame.Text(reply))
                        }
                    }
                }
            }
        }.start(wait=false)
        try {
            val p=runBlocking{engine.engine.resolvedConnectors().single().port}
            return checkGatewayHealth(URI.create("ws://127.0.0.1:$p/ws"),null,2000) to count.get()
        } finally { engine.stop(100,1000) }
    }
    @Test fun correctAndFragmented() {
        assertEquals(true to 3,runProbe("normal"))
        assertEquals(true to 3,runProbe("fragment"))
    }
    @Test fun httpHealthyButWsNotHealthy() {
        for (mode in listOf("wrong","none","close")) {
            val result=runProbe(mode)
            assertFalse(result.first,mode)
            assertTrue(result.second>=1,mode)
        }
        assertEquals(false to 2,runProbe("secondFails"))
    }
}
