import java.nio.file.*;
import java.nio.charset.StandardCharsets;
import java.util.Base64;
import web.AuthCrypto;
public class Stage9CryptoFixture {
 public static void main(String[] args) throws Exception {
  byte[] key=new byte[32]; for(int i=0;i<32;i++)key[i]=(byte)i;
  byte[] plain="{\"username\":\"synthetic@example.invalid\",\"password\":\"fixture-only-测试\"}".getBytes(StandardCharsets.UTF_8);
  var crypto=new AuthCrypto(key); var dir=Path.of(args[1]);
  if(args[0].equals("create")) {Files.write(dir.resolve("kotlin-auth.blob"),crypto.encrypt(plain));Files.write(dir.resolve("expected-plain.bin"),plain);System.out.println("KOTLIN_CRYPTO_FIXTURE=PASS");}
  else {byte[] got=crypto.decrypt(Files.readAllBytes(dir.resolve("rust-auth.blob")));if(!java.util.Arrays.equals(got,plain))throw new AssertionError("plaintext mismatch");System.out.println("KOTLIN_DECRYPT_RUST=PASS");}
 }
}