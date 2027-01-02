package web

import io.ktor.websocket.Frame
import io.ktor.websocket.readText
import io.ktor.websocket.readBytes
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import web.websocket.OutboundQueue
import web.websocket.startOutbound
import kotlin.test.*

class SlowConsumerTest {
    private fun speech(id:Int)=byteArrayOf(2,4,(id ushr 8).toByte(),id.toByte(),1)
    private fun stop(id:Int)=byteArrayOf(2,4,(id ushr 8).toByte(),id.toByte())

    @Test fun controlAndStopEvictOnlyOrdinaryVoice() = runBlocking {
        val q=OutboundQueue(capacity=4)
        q.text("c1");q.binary(speech(1));q.binary(stop(1));q.text("c2")
        assertEquals(OutboundQueue.Offer.ACCEPTED,q.text("c3"))
        assertEquals("c1",(q.take() as Frame.Text).readText())
        assertContentEquals(stop(1),(q.take() as Frame.Binary).readBytes())
        assertEquals("c2",(q.take() as Frame.Text).readText())
        assertEquals("c3",(q.take() as Frame.Text).readText())
        assertEquals(1L,q.stats().capacityDrops)
        q.close();assertNull(q.take())
    }

    @Test fun blockedWriterIsCancelledAndOnlySlowQueueCloses() = runBlocking {
        val slow=OutboundQueue(capacity=3)
        val normal=OutboundQueue(capacity=3)
        val sending=CompletableDeferred<Unit>()
        val cancelled=CompletableDeferred<Unit>()
        val closing=CompletableDeferred<Boolean>()
        val pump=startOutbound(slow,{
            sending.complete(Unit)
            try { awaitCancellation() } finally { cancelled.complete(Unit) }
        },{closing.complete(it)})
        try {
            slow.text("in flight")
            withTimeout(2000){sending.await()}
            repeat(3){assertEquals(OutboundQueue.Offer.ACCEPTED,slow.text("control-$it"))}
            assertEquals(OutboundQueue.Offer.SLOW,slow.text("must not silently drop"))
            assertEquals(OutboundQueue.Offer.CLOSED,slow.text("later"))
            withTimeout(2000){cancelled.await()}
            assertTrue(withTimeout(2000){closing.await()})
            assertEquals(1L,slow.stats().protectedFailures)
            assertEquals(1L,slow.stats().slowDisconnects)
            assertEquals(0,slow.stats().size)
            assertEquals(OutboundQueue.Offer.ACCEPTED,normal.text("healthy"))
            assertEquals("healthy",(normal.take() as Frame.Text).readText())
            assertEquals(0L,normal.stats().slowDisconnects)
        } finally {pump.cancel();slow.close();normal.close()}
    }

    @Test fun oldVoiceClearsWithoutDiscardingControl() = runBlocking {
        val q=OutboundQueue(capacity=4)
        q.binary(speech(10));q.text("state");q.binary(stop(10))
        q.resetVoice()
        assertEquals(2L,q.stats().clearedVoice)
        assertEquals("state",(q.take() as Frame.Text).readText())
        q.close();assertNull(q.take())
    }
}

