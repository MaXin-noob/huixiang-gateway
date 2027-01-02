package web

import web.session.PendingOperations
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlin.test.*

class PendingOperationsTest {
    @Test fun multiCommandDuplicateAndFailureHaveExactlyOneTerminalResult() {
        val p=PendingOperations()
        val op=assertNotNull(p.begin(1,"edit",3))
        assertEquals(3,op.codes.distinct().size)
        assertNull(p.accept(1,op.codes[0],null,null))
        assertNull(p.accept(1,op.codes[0],null,null))
        assertNull(p.accept(1,op.codes[1],null,null))
        val done=assertIs<PendingOperations.Reply.Done>(p.accept(1,op.codes[2],null,null))
        assertTrue(done.result.ok);assertEquals(op.id,done.result.id)
        assertNull(p.accept(1,op.codes[2],null,null));assertEquals(0,p.count())
        val failed=assertNotNull(p.begin(1,"delete",2))
        assertFalse(assertIs<PendingOperations.Reply.Done>(p.accept(1,failed.codes[0],"denied",null)).result.ok)
        assertNull(p.accept(1,failed.codes[1],null,null))
        assertEquals(0,p.count())
    }

    @Test fun deadlineAndIconSecondStageUseMonotonicTime() {
        var now=0L
        val p=PendingOperations({now},15_000)
        val op=assertNotNull(p.begin(7,"create",1,1234))
        now=TimeUnit.SECONDS.toNanos(14)
        val icon=assertIs<PendingOperations.Reply.Icon>(p.accept(7,op.codes.single(),null,42))
        assertEquals(42,icon.cid);assertEquals(1234L,icon.iconId)
        assertNull(p.accept(7,op.codes.single(),null,42))
        now=TimeUnit.SECONDS.toNanos(16)
        assertTrue(p.expire(7).isEmpty())
        now=TimeUnit.SECONDS.toNanos(29)
        assertEquals(PendingOperations.TIMEOUT,p.expire(7).single().error)
        assertNull(p.accept(7,icon.code,null,null))
        assertEquals(0,p.count())
        val another=assertNotNull(p.begin(7,"create",1,1234))
        val stage=assertIs<PendingOperations.Reply.Icon>(p.accept(7,another.codes.single(),null,12))
        assertTrue(assertIs<PendingOperations.Reply.Done>(p.accept(7,stage.code,null,null)).result.ok)
        assertEquals(0,p.count())
    }

    @Test fun expiredReplyAndConcurrentCompletionHaveSingleResult() {
        var now=0L
        val p=PendingOperations({now},15_000,capacity=1)
        val first=assertNotNull(p.begin(9,"poke",1))
        assertNull(p.begin(9,"over capacity",1))
        assertNull(p.accept(10,first.codes.single(),null,null))
        now=TimeUnit.SECONDS.toNanos(15)
        val pool=Executors.newFixedThreadPool(2)
        try {
            val a=pool.submit<Any?>{p.accept(9,first.codes.single(),null,null)}
            val b=pool.submit<List<PendingOperations.Finished>>{p.expire(9)}
            val results=listOfNotNull((a.get(2,TimeUnit.SECONDS) as? PendingOperations.Reply.Done)?.result)+b.get(2,TimeUnit.SECONDS)
            assertEquals(1,results.size)
            assertEquals(PendingOperations.TIMEOUT,results.single().error)
            assertEquals(0,p.count())
        } finally {pool.shutdownNow()}
        val next=assertNotNull(p.begin(10,"ban",1))
        p.clear()
        assertNull(p.accept(10,next.codes.single(),null,null))
        assertEquals(0,p.count())
    }
}

