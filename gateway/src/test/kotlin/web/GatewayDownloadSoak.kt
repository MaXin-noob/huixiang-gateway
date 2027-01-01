package web

import java.lang.management.ManagementFactory
import java.util.concurrent.TimeUnit
import kotlin.test.assertEquals
import kotlin.test.assertTrue
import tsproto.Json

/** Explicit local-only soak. First half hour pressure, then regular mixed workload until one hour.
 * No production address, credentials, user files or test account external connection. */
object GatewayDownloadSoak {
    @JvmStatic fun main(args: Array<String>) {
        val seconds=args.single().toLong()
        require(seconds in 10..3600)
        val watchdog=java.util.concurrent.Executors.newSingleThreadScheduledExecutor { r -> Thread(r,"soak-hard-timeout").apply{isDaemon=true} }
        watchdog.schedule({
            System.err.println("Soak hard timeout")
            Thread.getAllStackTraces().forEach{(t,stack)->System.err.println("THREAD ${t.name} ${t.state}\n"+stack.joinToString("\n"))}
            Runtime.getRuntime().halt(2)
        }, seconds+120, TimeUnit.SECONDS)
        val start=System.nanoTime()
        val duration=TimeUnit.SECONDS.toNanos(seconds)
        val pressure=TimeUnit.SECONDS.toNanos(minOf(1800,seconds/2))
        val bean=ManagementFactory.getOperatingSystemMXBean() as com.sun.management.OperatingSystemMXBean
        val threads=ManagementFactory.getThreadMXBean()
        val heap=ManagementFactory.getMemoryMXBean()
        val baselineThreads=threads.threadCount
        var rounds=0L;var pressureRounds=0L;var good=0L;var cancellations=0L;var health=0L;var peakHeap=0L;var peakThreads=0
        val previous=mutableMapOf<Long, Pair<Long,String>>()
        val baselineCpu=bean.processCpuTime
        var lastSample=start
        fun sample(f: DownloadNettyFixture, label: String) {
            val now=System.nanoTime()
            val interval=(now-lastSample).coerceAtLeast(1)
            val infos=threads.dumpAllThreads(false,false); previous.keys.retainAll(infos.map{it.threadId}.toSet())
            for (info in infos) {
                val cpu=threads.getThreadCpuTime(info.threadId)
                val stack=info.stackTrace.take(8).joinToString("\n")
                val old=previous.put(info.threadId,cpu to stack)
                if(old!=null && interval>=TimeUnit.SECONDS.toNanos(30) && cpu>=0 && (cpu-old.first).toDouble()/interval>0.9 &&
                    stack==old.second && (stack.contains("readFully")||stack.contains("awaitContent"))) error("sustained hot Ktor read loop")
            }
            peakHeap=maxOf(peakHeap,heap.heapMemoryUsage.used);peakThreads=maxOf(peakThreads,threads.threadCount)
            val metrics=mapOf("type" to "sample","phase" to label,"time" to java.time.Instant.now().toString(),
                "elapsedSeconds" to (now-start)/1e9,"rounds" to rounds,"normalDownloads" to good,"cancelledOrBroken" to cancellations,
                "healthChecks" to health,"activeSockets" to f.activeSockets.get(),"activeSessions" to f.activeSessions(),"pendingListeners" to f.pendingListeners(),"openedSockets" to f.openedSockets.get(),
                "threads" to threads.threadCount,"heapBytes" to heap.heapMemoryUsage.used,"processCpuSeconds" to (bean.processCpuTime-baselineCpu)/1e9)
            println(Json.write(metrics));System.out.flush();lastSample=now
        }
        DownloadNettyFixture().use { f ->
            f.health();health++
            sample(f,"start")
            while (System.nanoTime()-start<duration) {
                f.exerciseRound();rounds++;good++;cancellations+=3
                if(System.nanoTime()-start<pressure)pressureRounds++
                if (rounds%3L==0L) {
                    val specs=mapOf("normal" to DownloadNettyFixture.Spec("65537"),
                        "partial" to DownloadNettyFixture.Spec("1024",mode=DownloadNettyFixture.Mode.PARTIAL_EOF),
                        "cancel" to DownloadNettyFixture.Spec("1024",mode=DownloadNettyFixture.Mode.BLOCK))
                    f.session(specs).use { s ->
                        f.check(s.request("normal"),65537);good++
                        assertEquals(502,f.bytes(s.request("partial")).statusCode());cancellations++
                        val previousSockets=f.openedSockets.get()
                        val request=f.async(s.request("cancel"))
                        try { f.await(3000){f.openedSockets.get()>previousSockets};request.cancel(true);f.await(3000){f.activeSockets.get()==0};cancellations++ }
                        finally {request.cancel(true)}
                        s.ping()
                    }
                }
                if (System.nanoTime()-lastSample>=TimeUnit.SECONDS.toNanos(30)) {
                    f.health();health++;f.await(3000){f.activeSockets.get()==0}
                    sample(f,if(System.nanoTime()-start<pressure)"pressure" else "stability")
                }
                Thread.sleep(if(System.nanoTime()-start<pressure)100L else 1000L)
            }
            f.health();health++;f.await(3000){f.activeSockets.get()==0}
            sample(f,"complete")
            check(f.activeSessions()==0 && f.activeSockets.get()==0)
            val cpuBefore=bean.processCpuTime; val idleBefore=System.nanoTime()
            Thread.sleep(10000)
            val idleCores=(bean.processCpuTime-cpuBefore).toDouble()/(System.nanoTime()-idleBefore)
            check(idleCores<0.9) {"CPU failed to return to idle: $idleCores cores"}
            println(Json.write(mapOf("type" to "result","status" to "PASS","durationSeconds" to (System.nanoTime()-start)/1e9,
                "pressureTargetSeconds" to pressure/1e9,"pressureRounds" to pressureRounds,"rounds" to rounds,"normalDownloads" to good,"cancelledOrBroken" to cancellations,
                "healthChecks" to health,"activeSockets" to f.activeSockets.get(),"idleCpuCores" to idleCores,"peakHeapBytes" to peakHeap,"peakThreads" to peakThreads,
                "baselineThreads" to baselineThreads)))
            Thread.getAllStackTraces().forEach{(thread,stack)->println("THREAD ${thread.name} ${thread.state}\n"+stack.joinToString("\n"){"    at $it"})}
            System.out.flush()
        }
        watchdog.shutdownNow()
    }
}
