import java.nio.file.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import web.LiveKit;
import web.VolcRtc;
import tsproto.Json;
public class Stage10RtcFixture {
 public static void main(String[] args) throws Exception {
  String provider=args[0], server=args[1], name=args[4]; int channel=Integer.parseInt(args[2]), client=Integer.parseInt(args[3]); boolean pub=Boolean.parseBoolean(args[5]);
  String room=LiveKit.INSTANCE.roomName(server,channel), uid=(pub?"p":"v")+client;
  Map<String,Object> result=new LinkedHashMap<>(); result.put("ok",true); result.put("provider",provider);
  if(provider.equals("livekit")){result.put("url","wss://rtc.fixture.invalid");result.put("token",LiveKit.INSTANCE.sign(uid,name,room,pub));}
  else if(provider.equals("volcengine")){result.put("appId","0123456789abcdef01234567");result.put("room",room);result.put("userId",uid);result.put("token",VolcRtc.INSTANCE.generate(room,uid,21600,pub,true));}
  else throw new IllegalArgumentException("unknown provider");
  Files.writeString(Path.of(args[6]),Json.INSTANCE.write(result),StandardCharsets.UTF_8);
 }
}