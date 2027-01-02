import tsproto.*;
import java.math.BigInteger;
import java.util.*;
import java.nio.charset.StandardCharsets;

/** Synthetic, public test vectors against the unchanged Kotlin 09e2024 artifact.
 *  Scalars 1/2/5/8 are deliberately insecure test values, never real identities. */
public class KotlinVectors {
    static final HexFormat HEX=HexFormat.of();
    static void value(String key,String value) { System.out.println(key+"="+value); }
    static void bytes(String key,byte[] value) { value(key,HEX.formatHex(value)); }
    static byte[] ramp(int n,int offset) { byte[] v=new byte[n];for(int i=0;i<n;i++)v[i]=(byte)(i+offset);return v; }
    static byte[] latin(String s){return s.getBytes(StandardCharsets.UTF_8);}
    public static void main(String[] args) {
        if (args.length==2 && args[0].equals("--verify-rust-signature")) {
            try {
                var identity=new Identity(BigInteger.ONE,42L);
                var params=java.security.AlgorithmParameters.getInstance("EC");
                params.init(new java.security.spec.ECGenParameterSpec("secp256r1"));
                var ec=params.getParameterSpec(java.security.spec.ECParameterSpec.class);
                var publicKey=java.security.KeyFactory.getInstance("EC").generatePublic(new java.security.spec.ECPublicKeySpec(identity.getPublicPoint(),ec));
                var verify=java.security.Signature.getInstance("SHA256withECDSA");
                verify.initVerify(publicKey);verify.update(latin("fixture proof"));
                if (!verify.verify(HEX.parseHex(args[1]))) throw new AssertionError("Rust proof rejected");
                System.out.println("KOTLIN_VALIDATES_RUST_PROOF=PASS");return;
            } catch(Exception e){throw new RuntimeException(e);}
        }

        var crypto=Crypto.INSTANCE;
        byte[] key=ramp(16,0),nonce=ramp(16,16),header=HEX.parseHex("1234000122"),plain=HEX.parseHex("636d6420613d7cff00");
        bytes("eax.key",key);bytes("eax.nonce",nonce);bytes("eax.header",header);bytes("eax.plain",plain);
        var sealed=crypto.eaxEncrypt(key,nonce,header,plain,8);bytes("eax.ct",sealed.getCiphertext());bytes("eax.mac",sealed.getMac());
        if(!Arrays.equals(plain,crypto.eaxDecrypt(key,nonce,header,sealed.getCiphertext(),sealed.getMac(),8)))throw new AssertionError("EAX roundtrip");
        for(int n:new int[]{20,64}){
            var iv=ramp(n,3);var kn=crypto.deriveKeyNonce(true,0xcafe,9L,2,iv);
            bytes("derive."+n+".iv",iv);bytes("derive."+n+".key",kn.getKey());bytes("derive."+n+".nonce",kn.getNonce());
        }
        value("password",crypto.hashPassword("fixture-password"));
        var a=new Identity(BigInteger.ONE,42L);var b=new Identity(BigInteger.TWO,7L);
        value("id1.public",a.getPublicKeyString());value("id1.export",a.export());value("id1.uid",a.getUid());value("id1.hwid",a.getHwid());value("id1.level",String.valueOf(a.getSecurityLevel()));
        value("id2.public",b.getPublicKeyString());value("id2.export",b.export());bytes("id.shared",a.sharedSecret(Base64.getDecoder().decode(b.getPublicKeyString())));
        byte[] challenge=latin("fixture proof");bytes("id.challenge",challenge);bytes("id.signature",a.sign(challenge));
        byte[] scalar5=new byte[32];scalar5[0]=5;byte[] ed=Ed25519.INSTANCE.scalarMulBase(scalar5);
        bytes("ed.scalar",scalar5);bytes("ed.public",ed);
        byte[] license=new byte[43];license[0]=1;license[1]=0;System.arraycopy(ed,0,license,2,32);license[34]=32;
        var blocks=License.INSTANCE.parse(license);bytes("license.bytes",license);bytes("license.hash",blocks.get(0).getHash());
        byte[] derived=License.INSTANCE.deriveKey(blocks);bytes("license.key",derived);
        byte[] temp=new byte[32];temp[0]=8;temp[31]=64;bytes("license.temp",temp);bytes("license.shared",License.INSTANCE.sharedSecret(derived,temp));
        int v=0x636261;int hash=((v>>>12)^v)&0xfff;
        byte[] compressed=new byte[]{0x45,17,24,8,0,0,(byte)0x80,'a','b','c',(byte)(((hash&15)<<4)|14),(byte)(hash>>4),'X','Y','Z','!','?'};
        bytes("qlz.compressed",compressed);bytes("qlz.plain",QuickLz.INSTANCE.decompress(compressed));
        for(String input:new String[]{"example.com","example.com:9999","[2001:db8::1]:9988","ts3server://example.com?port=9988","foo","example.com:0"}){
            var t=ServerAddress.INSTANCE.parse(input);value("address."+input,t==null?"null":t.getHost()+"|"+t.getPort());
        }
        var link=JoinLink.Companion.parse("teamspeak://connect?address=%5B2001%3Adb8%3A%3A1%5D&port=9988&nickname=A%2BB&password=fixture&cid=7&token=fixture-key");
        value("join.address",link.getAddress());value("join.nickname",link.getNickname());value("join.channel",link.getChannel());
    }
}
