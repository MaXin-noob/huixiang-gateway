package web

import tsproto.Identity
import web.websocket.OutboundQueue
import java.net.DatagramSocket
import java.net.InetAddress
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.test.*

class SessionResourceTest {
    @Test fun shortLoopbackConnectCloseResourceSample() {
        val before=GatewayDiagnostics.resources()
        val sessions=mutableListOf<WebSession>()
        val id=Identity.generate()
        var peak:GatewayDiagnostics.Resources?=null
        try {
            DatagramSocket(0,InetAddress.getByName("127.0.0.1")).use { socket ->
                repeat(3) {
                    val s=WebSession(object:WebSession.Sink{
                        override fun text(json:String)=Unit
                        override fun binary(bytes:ByteArray)=Unit
                    },ChannelHistory(null))
                    sessions.add(s)
                    s.connect("127.0.0.1",socket.localPort,"resource-fixture","",id.export(),guest=true)
                    val latch=CountDownLatch(2)
                    s.listPool.execute{latch.countDown()}
                    s.bannerPool.execute{latch.countDown()}
                    assertTrue(latch.await(2,TimeUnit.SECONDS))
                }
                val active=GatewayDiagnostics.resources();peak=active
                assertEquals(before.sessions+3,active.sessions)
                assertEquals(before.tsConnections+3,active.tsConnections)
                assertEquals(before.configuredListThreads+6,active.configuredListThreads)
                for(s in sessions){s.close();s.close()}
            }
            for(s in sessions) {
                assertTrue(s.listPool.awaitTermination(3,TimeUnit.SECONDS))
                assertTrue(s.bannerPool.awaitTermination(3,TimeUnit.SECONDS))
                val deadline=System.nanoTime()+TimeUnit.SECONDS.toNanos(3)
                while(!s.timerTerminated()&&System.nanoTime()<deadline)Thread.sleep(10)
                assertTrue(s.timerTerminated())
            }
            val deadline=System.nanoTime()+TimeUnit.SECONDS.toNanos(6)
            var after=GatewayDiagnostics.resources()
            while(after.businessThreads.any{ (k,v)->v>(before.businessThreads[k]?:0) } && System.nanoTime()<deadline) {
                Thread.sleep(20);after=GatewayDiagnostics.resources()
            }
            assertEquals(before.sessions,after.sessions)
            assertEquals(before.tsConnections,after.tsConnections)
            assertEquals(before.activeTransfers,after.activeTransfers)
            assertEquals(before.transferWaiters,after.transferWaiters)
            assertEquals(before.pendingOperations,after.pendingOperations)
            assertEquals(before.webSockets,after.webSockets)
            assertTrue(after.businessThreads.all{(k,v)->v<=(before.businessThreads[k]?:0)}, "resource threads: before=${before.businessThreads}, after=${after.businessThreads}")
            println("GATEWAY_SHORT_RESOURCE before=$before sampledPeak=$peak after=$after")
        } finally {sessions.forEach{it.close()}}
    }

    @Test fun aggregateMetricsRecordWithoutPublicEndpoint() {
        val before=GatewayDiagnostics.totals()
        val q=OutboundQueue(capacity=1)
        q.text("control");q.text("overflow")
        GatewayDiagnostics.recordClosed(q.stats(),2,3,1)
        val after=GatewayDiagnostics.totals()
        assertEquals(before.protectedFailures+1,after.protectedFailures)
        assertEquals(before.slowDisconnects+1,after.slowDisconnects)
        assertEquals(before.timeouts+2,after.timeouts)
        assertEquals(before.staleResults+3,after.staleResults)
        assertEquals(before.releaseFailures+1,after.releaseFailures)
    }
}

