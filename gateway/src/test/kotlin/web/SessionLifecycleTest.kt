package web

import tsproto.FileTransfer
import web.websocket.ConnectionLimiter
import java.net.InetAddress
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlin.test.*

class SessionLifecycleTest {
    private fun session() = WebSession(object:WebSession.Sink {
        override fun text(json:String)=Unit
        override fun binary(bytes:ByteArray)=Unit
    }, ChannelHistory(null))

    @Test fun leaveReleasesOnlyConnectionAndCloseIsIdempotent() {
        val s=session()
        val token=s.fileToken()
        val avatar=s.avatarId
        val f=FileTransfer({error("unexpected TS command")},{InetAddress.getLoopbackAddress()})
        try {
            s.installFixtureTransfer(f)
            s.channelPasswords[1]="fixture"
            val old=s.connectionLease()
            s.leave(); s.leave()
            assertNull(s.ft)
            assertTrue(s.channelPasswords.isEmpty())
            assertFalse(s.isCurrent(old))
            assertSame(s,WebSession.byFile(token))
            assertSame(s,WebSession.byAvatar(avatar))
            assertFails { f.list(1,"/") }
            val next=FileTransfer({error("unexpected TS command")},{InetAddress.getLoopbackAddress()})
            s.installFixtureTransfer(next)
            assertFalse(s.commitCurrent(old){error("old result applied")})
            assertSame(next,s.ft)
            s.close(); s.close()
            assertNull(WebSession.byFile(token));assertNull(WebSession.byAvatar(avatar))
            assertNull(s.ft)
            assertTrue(s.lifecycle.closed)
            assertTrue(s.listPool.isShutdown)
            assertTrue(s.bannerPool.isShutdown)
            assertFalse(s.isCurrent(s.connectionLease()))
            assertFails { s.installFixtureTransfer(next) }
        } finally { s.close() }
    }

    @Test fun limiterConcurrentAcquisitionAndDuplicateRelease() {
        val pool=Executors.newFixedThreadPool(8)
        val gate=CountDownLatch(1)
        val leases=ConcurrentLinkedQueue<ConnectionLimiter.Lease>()
        val before=ConnectionLimiter.active()
        try {
            val tasks=(1..20).map { pool.submit { gate.await(); ConnectionLimiter.acquire("fixture-ip")?.let(leases::add) } }
            gate.countDown()
            tasks.forEach {it.get(3,TimeUnit.SECONDS)}
            assertEquals(4,leases.size)
            assertEquals(before+4,ConnectionLimiter.active())
            leases.forEach {it.close();it.close()}
            assertEquals(before,ConnectionLimiter.active())
            val fresh=assertNotNull(ConnectionLimiter.acquire("fixture-ip"));fresh.close()
        } finally { leases.forEach{it.close()};pool.shutdownNow() }
    }
}

