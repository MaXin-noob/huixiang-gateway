# Independent cross-language validation of four real synthetic Rust HTTP token responses.
from pathlib import Path
from kotlin_baseline import baseline_dir
import os,sys,subprocess,json,hashlib,hmac,base64,struct,shutil
RUST=Path(__file__).resolve().parents[2];HERE=Path(sys.argv[1]).resolve().parent;OLD=baseline_dir();assert subprocess.check_output(['git','-C',str(OLD),'rev-parse','HEAD'],text=True).strip()=='09e2024e83900512cef22ca5e81367865803335c'
flags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0
# Synthetic test values; not real auth credentials.
lk={'LIVEKIT_URL':'wss://rtc.fixture.invalid','LIVEKIT_API_KEY':'fixture-lk-key','LIVEKIT_API_SECRET':'fixture-lk-secret-not-real'};vo={'VOLC_RTC_APP_ID':'0123456789abcdef01234567','VOLC_RTC_APP_KEY':'fixture-volc-key-not-real'}
env={k:v for k,v in os.environ.items() if not k.upper().startswith(('LIVEKIT_','VOLC_RTC_','LIVE_PROVIDER','JAVA_TOOL_OPTIONS','JDK_JAVA_OPTIONS','_JAVA_OPTIONS'))};env.update(**lk,**vo)
java=shutil.which('java');javac=shutil.which('javac');assert java and javac;jars=str(OLD/'gateway'/'build'/'install'/'webgateway'/'lib'/'*');cp=os.pathsep.join((str(HERE),jars));subprocess.run([javac,'-encoding','UTF-8','-cp',jars,'-d',str(HERE),str(RUST/'tests/fixtures/tsproto/Stage10RtcFixture.java')],env=env,check=True,creationflags=flags,timeout=15)
def unurl(s):return base64.urlsafe_b64decode(s+'='*((-len(s))%4))
def normalized(provider,res):
 assert res['ok'] is True and res['provider']==provider
 if provider=='livekit':
  assert set(res)=={'ok','provider','url','token'} and res['url']==lk['LIVEKIT_URL']; header,payload,signature=res['token'].split('.');assert hmac.compare_digest(unurl(signature),hmac.new(lk['LIVEKIT_API_SECRET'].encode(),(header+'.'+payload).encode(),hashlib.sha256).digest());a=json.loads(unurl(header));b=json.loads(unurl(payload));assert a=={'alg':'HS256','typ':'JWT'};assert b['iss']==lk['LIVEKIT_API_KEY'];assert b['exp']-b['nbf']==21610;del b['exp'];del b['nbf'];return {'url':res['url'],'header':a,'claims':b}
 assert set(res)=={'ok','provider','appId','room','userId','token'} and res['appId']==vo['VOLC_RTC_APP_ID'];prefix='001'+res['appId'];assert res['token'].startswith(prefix);raw=base64.b64decode(res['token'][len(prefix):],validate=True);ml,=struct.unpack_from('<H',raw);message=raw[2:2+ml];sl,=struct.unpack_from('<H',raw,2+ml);sig=raw[4+ml:];assert sl==32 and len(sig)==sl and hmac.compare_digest(sig,hmac.new(vo['VOLC_RTC_APP_KEY'].encode(),message,hashlib.sha256).digest());nonce,issued,exp=struct.unpack_from('<iii',message);assert exp-issued==21600;o=12
 def string():
  nonlocal o
  n,=struct.unpack_from('<H',message,o);o+=2;s=message[o:o+n].decode();o+=n;return s
 room=string();uid=string();count,=struct.unpack_from('<H',message,o);o+=2;priv=[]
 for _ in range(count):
  key,t=struct.unpack_from('<hi',message,o);o+=6;priv.append([key,t])
 assert o==len(message) and room==res['room'] and uid==res['userId'];return {'appId':res['appId'],'room':room,'uid':uid,'privileges':priv}
rows=json.loads(Path(sys.argv[1]).read_text(encoding='utf-8'));assert len(rows)==4;seen=set();report=[]
for idx,row in enumerate(rows):
 provider=row['provider'];pub=row['publish'];assert isinstance(pub,bool);seen.add((provider,pub));ref=HERE/f'kotlin-rtc-token-{idx}.json';subprocess.run([java,'-cp',cp,'Stage10RtcFixture',provider,row['serverKey'],str(row['channelId']),str(row['clientId']),row['name'],str(pub).lower(),str(ref)],env=env,check=True,creationflags=flags,timeout=15);baseline=json.loads(ref.read_text(encoding='utf-8'));rust=normalized(provider,row['response']);kotlin=normalized(provider,baseline);assert rust==kotlin,(provider,pub,rust,kotlin);report.append({'provider':provider,'publish':pub,'normalized':rust,'HMAC':'PASS','Kotlin_Rust':'PASS'})
assert seen=={('livekit',False),('livekit',True),('volcengine',False),('volcengine',True)}
(HERE/'token-comparison.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8');print('RTC_TOKENS_KOTLIN_RUST=PASS',len(report),'roles, signatures, claims, room, expiry, privileges')
