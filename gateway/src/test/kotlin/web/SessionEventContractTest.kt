package web

import tsproto.Commands
import tsproto.Json
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.test.*

class SessionEventContractTest {
    @Test fun moveEventUsesOldChannelAndSnapshotUsesNewChannel() {
        val messages=LinkedBlockingQueue<Map<*, *>>()
        val session=WebSession(object:WebSession.Sink {
            override fun text(json:String) { messages.offer(Json.parse(json) as Map<*, *>) }
            override fun binary(bytes:ByteArray)=Unit
        },ChannelHistory(null))
        try {
            synchronized(session) {
                session.onCommand(Commands.parse("channellist cid=1 cpid=0 channel_name=Alpha"))
                session.onCommand(Commands.parse("channellist cid=2 cpid=0 channel_name=Beta channel_order=1"))
                session.onCommand(Commands.parse("notifycliententerview clid=10 ctid=1 client_nickname=Guest client_type=0"))
                session.onCommand(Commands.parse("notifyclientmoved clid=10 ctid=2 reasonid=0"))
                session.requestServerEvents()
            }
            fun next(t:String):Map<*,*> {
                val end=System.nanoTime()+TimeUnit.SECONDS.toNanos(5)
                while(true) {
                    val remain=end-System.nanoTime()
                    check(remain>0) {"missing $t"}
                    val m=messages.poll(remain,TimeUnit.NANOSECONDS)?:error("missing $t")
                    if(m["t"]==t)return m
                }
            }
            val enter=next("serverEvent");assertEquals("enter",enter["ev"]);assertEquals("Alpha",enter["channel"])
            val move=next("serverEvent");assertEquals("move",move["ev"]);assertEquals("Alpha",move["from"]);assertEquals("Beta",move["to"])
            val events=next("serverEvents")["items"] as List<*>
            assertEquals(listOf("enter","move"),events.map{(it as Map<*,*>)["ev"]})
            val state=next("state")
            val tree=state["tree"] as List<*>
            val alpha=tree.map{it as Map<*,*>}.single{it["name"]=="Alpha"}
            val beta=tree.map{it as Map<*,*>}.single{it["name"]=="Beta"}
            assertEquals(emptyList<Any>(),alpha["clients"])
            assertEquals("Guest",((beta["clients"] as List<*>).single() as Map<*,*>)["nickname"])
        } finally {session.close()}
    }
}

