package web

import kotlin.test.Test
import kotlin.test.assertEquals
import tsproto.TsClient.End
import tsproto.TsClient
import tsproto.Commands
import tsproto.Identity
import tsproto.Json
import java.net.DatagramSocket
import java.net.InetAddress
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

class RecoveryTest {
    @Test fun retryOnlyTransient() {
        for (end in listOf(End.LOST, End.SHUT_DOWN, End.NETWORK_ERROR, End.NO_ANSWER))
            assertEquals(true, disconnectInfo(end, null, false)["retryable"])
        for (end in listOf(null, End.BANNED, End.KICKED, End.BY_SERVER, End.REFUSED))
            assertEquals(false, disconnectInfo(end, "1028", true)["retryable"])
        for (recovering in listOf(true, false))
            assertEquals(recovering, disconnectInfo(End.REFUSED, "521", recovering)["retryable"])
    }

    @Test fun sessionKeepsOnlyCurrentCallbacks() {
        val states = LinkedBlockingQueue<Map<*, *>>()
        val session = WebSession(object : WebSession.Sink {
            override fun binary(bytes: ByteArray) {}
            override fun text(json: String) {
                val message = Json.parse(json) as Map<*, *>
                if (message["t"] == "state") states.offer(message)
            }
        }, ChannelHistory(null))
        fun next(predicate: (Map<*, *>) -> Boolean): Map<*, *> {
            while (true) {
                val s = states.poll(3, TimeUnit.SECONDS) ?: error("missing snapshot")
                if (predicate(s)) return s
            }
        }
        // Drive the real listener directly, without waiting for a remote server.
        fun current() = WebSession::class.java.getDeclaredField("client").apply { isAccessible = true }.get(session) as TsClient
        val id = Identity.generate()
        try {
            DatagramSocket(0, InetAddress.getByName("127.0.0.1")).use { socket ->
                fun connect(attempt: Long?, uid: String = id.uid) =
                    session.connect("127.0.0.1", socket.localPort, "test", "", id.export(),
                        guest = true, recovery = attempt, expectedUid = uid)
                connect(null)
                val first = current()
                val stale = TsClient::class.java.getDeclaredField("listener").apply { isAccessible = true }.get(first) as TsClient.Listener
                first.networkGone("test loss")
                val lost = next { it["disconnect"] != null }
                assertEquals(true, (lost["disconnect"] as Map<*, *>)["retryable"])
                connect(7)
                val second = current()
                stale.onDisconnected("late")
                assertEquals(second, current())
                session.onCommand(Commands.parse("error id=777 return_code=recover-6"))
                val active = next { it["recovery"].toString() == "7" }
                assertEquals(true, active["inputMuted"])
                assertEquals(null, active["joinError"])
                session.onCommand(Commands.parse("error id=777 return_code=recover-7"))
                assertEquals("原频道人数已满", next { it["joinError"] != null }["joinError"])
                session.leave()
                val idle = next { it["phase"] == "idle" }
                assertEquals(null, idle["disconnect"])
                assertEquals(null, idle["recovery"])
                connect(8, "different")
                assertEquals("idle", next { it["recovery"].toString() == "8" }["phase"])
            }
        } finally {
            session.close()
        }
    }

    @Test fun channelRefusal() {
        assertEquals("原频道人数已满", channelFailure("777"))
        assertEquals("频道密码不正确", channelFailure("781"))
        assertEquals("未能返回原频道", channelFailure("9999"))
    }
}
