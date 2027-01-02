import java.nio.file.*;
import java.util.Arrays;
import web.AuthCrypto;
import web.GitHubAuth;
import web.RememberedAccount;
public class Stage9SnapshotFixture {
 static RememberedAccount synthetic() {byte[] sync=new byte[32];for(int i=0;i<32;i++)sync[i]=(byte)(31-i);return new RememberedAccount("fixture-token-not-real","synthetic-user","synthetic@example.invalid",sync,"fixture-bookmark-error","Zml4dHVyZS12b2ljZQ==","fixture-voice-error");}
 public static void main(String[] args) throws Exception {
  byte[] key=new byte[32];for(int i=0;i<32;i++)key[i]=(byte)i;var crypto=new AuthCrypto(key);var expected=synthetic();var d=Path.of(args[1]);
  if(args[0].equals("create")){var plain=GitHubAuth.Companion.encodeSnapshot(expected);Files.write(d.resolve("kotlin-snapshot.blob"),crypto.encrypt(plain));Files.write(d.resolve("expected-snapshot.json"),plain);System.out.println("KOTLIN_TYPED_SNAPSHOT=PASS");}
  else{var plain=crypto.decrypt(Files.readAllBytes(d.resolve("rust-snapshot.blob")));var a=GitHubAuth.Companion.decodeSnapshot(plain);if(a==null||!expected.getToken().equals(a.getToken())||!expected.getUsername().equals(a.getUsername())||!expected.getEmail().equals(a.getEmail())||!Arrays.equals(expected.getSyncKey(),a.getSyncKey())||!expected.getBookmarkKeyError().equals(a.getBookmarkKeyError())||!expected.getVoiceMaterial().equals(a.getVoiceMaterial())||!expected.getVoiceMaterialError().equals(a.getVoiceMaterialError()))throw new AssertionError("seven-field snapshot mismatch");System.out.println("KOTLIN_DECODE_RUST_TYPED_SNAPSHOT=PASS");}
 }
}