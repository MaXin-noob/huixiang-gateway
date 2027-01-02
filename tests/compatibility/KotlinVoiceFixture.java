import web.GatewayKt;
import web.GatewayDiagnostics;
/** Start the exact baseline process, then sample its existing aggregate diagnostics after the local test. */
public final class KotlinVoiceFixture {
    public static void main(String[] args) throws Exception {
        Thread service = new Thread(GatewayKt::main, "isolated-kotlin-voice-fixture");
        service.start();
        System.in.read();
        long deadline = System.nanoTime() + 5_000_000_000L;
        while (System.nanoTime() < deadline) {
            var r = GatewayDiagnostics.INSTANCE.resources();
            if (r.getWebSockets() == 0 && r.getSessions() == 0 && r.getTsConnections() == 0) break;
            Thread.sleep(20);
        }
        var t = GatewayDiagnostics.INSTANCE.totals();
        var r = GatewayDiagnostics.INSTANCE.resources();
        System.out.printf(java.util.Locale.ROOT,
            "KOTLIN_VOICE_TOTALS={\"frames_enqueued\":%d,\"frames_dequeued\":%d,\"expired_drops\":%d,\"capacity_drops\":%d,\"protected_failures\":%d,\"slow_disconnects\":%d,\"queue_peak\":%d,\"max_queue_wait_ms\":%.6f,\"max_ordinary_sent_wait_ms\":%.6f,\"active_ws\":%d,\"active_sessions\":%d,\"active_ts\":%d}%n",
            t.getVoiceEnqueued(),t.getVoiceDequeued(),t.getExpiredVoice(),t.getCapacityVoice(),t.getProtectedFailures(),t.getSlowDisconnects(),t.getQueuePeak(),
            t.getMaxVoiceWaitNanos()/1e6,t.getMaxOrdinarySentWaitNanos()/1e6,r.getWebSockets(),r.getSessions(),r.getTsConnections());
        System.out.flush();
        System.exit(0);
    }
}
