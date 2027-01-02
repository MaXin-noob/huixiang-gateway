import web.AuthStore;
import web.ChannelHistory;
import web.BannerDiskCache;
import kotlin.Unit;
import java.nio.file.*;
import java.security.MessageDigest;
import java.util.*;
import java.nio.charset.StandardCharsets;

public class KotlinStorageFixture {
    static void check(boolean b) { if(!b) throw new AssertionError("fixture mismatch"); }
    static String sha(String s,int n) throws Exception {
        return HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(s.getBytes(StandardCharsets.UTF_8))).substring(0,n);
    }
    public static void main(String[] args) throws Exception {
        if(args.length!=2 || !Set.of("create","verify").contains(args[0])) throw new IllegalArgumentException("create/verify fixture dir");
        Path dir=Path.of(args[1]);check(Files.isDirectory(dir));check(dir.toAbsolutePath().toString().contains("stage7-storage-parity"));
        boolean deployLayout = "1".equals(System.getenv("STAGE12_STORAGE_LAYOUT"));
        Path db=dir.resolve("auth.db"), hist=dir.resolve(deployLayout ? "chat-history" : "history"), banners=dir.resolve(deployLayout ? "banner-cache" : "banner");
        if(args[0].equals("create")){
            check(!Files.exists(db));
            try(AuthStore a=new AuthStore(db.toString())){
                a.upsertBinding(42,"kotlin-fixture","alice","fixture@example.invalid",new byte[]{0,(byte)255,3},1000);
                a.upsertMapayBinding("qq","fixture","旧昵称","alice","fixture@example.invalid",new byte[]{4,5,6},1000);
                a.putState("kotlin-state","bind","fixture-cookie",null,9000,1000);
            }
            ChannelHistory h=new ChannelHistory(hist.toFile(),m->Unit.INSTANCE);
            h.append("ts.example",7,new ChannelHistory.Line(System.currentTimeMillis()-1000,1,"旧消息","fixture-uid","Kotlin 中文 fixture"));
            Path file=hist.resolve(sha("ts.example",24)+".jsonl");
            long deadline=System.nanoTime()+5_000_000_000L;
            while(System.nanoTime()<deadline&&(!Files.isRegularFile(file)||!Files.readString(file).contains("Kotlin 中文 fixture")))Thread.sleep(25);
            check(Files.isRegularFile(file));check(Files.readString(file).contains("Kotlin 中文 fixture"));
            BannerDiskCache.INSTANCE.write(banners,sha("kotlin-banner-fixture",32),new byte[]{0,(byte)255,42,(byte)128},"image/png");
            check(Files.isRegularFile(banners.resolve(sha("kotlin-banner-fixture",32)+".banner")));
            System.out.println("KOTLIN_CREATE=PASS");
        }else {
            try(AuthStore a=new AuthStore(db.toString())){
                var b=a.getBinding(42);check(b!=null);check(b.getGithubLogin().equals("rust-fixture"));check(b.getMytsEmail()==null);check(Arrays.equals(b.getMytsSession(),new byte[]{9,8,7}));check(b.getCreatedAt()==1000&&b.getUpdatedAt()==3000);
                check(a.getBinding(7).getGithubLogin().equals("new-rust"));check(a.findBindingByMytsUsername("alice").getGithubUserId()==7);
                var m=a.getMapayBinding("qq","fixture");check(m.getProviderNickname()==null&&m.getCreatedAt()==1000&&m.getUpdatedAt()==3000&&Arrays.equals(m.getMytsSession(),new byte[]{7,6}));
                check(a.takeState("kotlin-state",4000)==null);check(a.takeState("rust-state",4000).getMode().equals("login"));check(a.takeState("rust-state",4000)==null);
            }
            try(AuthStore a=new AuthStore(dir.resolve("rust-created.db").toString())){
                check(a.getBinding(99).getGithubLogin().equals("rust-created"));
                check(Arrays.equals(a.getBinding(99).getMytsSession(),new byte[]{99,10}));
            }
            var h=new ChannelHistory(hist.toFile(),m->Unit.INSTANCE);
            var lines=h.page("ts.example",7,0,10).getLines();check(lines.size()==2);check(lines.get(0).getText().equals("Kotlin 中文 fixture"));check(lines.get(1).getText().equals("Rust 中文 fixture"));
            check(h.page("ts.example",8,0,10).getLines().isEmpty());
            var b=BannerDiskCache.INSTANCE.read(banners,sha("rust-banner-fixture",32));check(b!=null&&b.getType().equals("image/jpeg")&&Arrays.equals(b.getBytes(),new byte[]{8,9,(byte)254}));
            System.out.println("KOTLIN_READ_RUST=PASS");
        }
    }
}
