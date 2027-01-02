# Fixed Kotlin and Rust RTC configuration/HTTP parity: loopback only, run kotlin before rust.
from pathlib import Path
from kotlin_baseline import baseline_dir
import os,sys,subprocess,time,json,socket,http.client,shutil
RUST=Path(__file__).resolve().parents[2]; ROOT=RUST.parent; OLD=baseline_dir(); HERE=RUST/'target'/'stage10-rtc-parity'; HERE.mkdir(parents=True,exist_ok=True)
assert subprocess.check_output(['git','-C',str(OLD),'rev-parse','HEAD'],text=True).strip()=='09e2024e83900512cef22ca5e81367865803335c'
assert sys.argv[1] in ('kotlin','rust'); label=sys.argv[1]; flags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0
run=HERE/(label+'-'+time.strftime('%Y%m%d-%H%M%S'));run.mkdir()
# Values are synthetic and .invalid, network media providers never contacted.
lk={'LIVEKIT_URL':'wss://rtc.fixture.invalid','LIVEKIT_API_URL':'http://127.0.0.1:9','LIVEKIT_API_KEY':'fixture-lk-key','LIVEKIT_API_SECRET':'fixture-lk-secret-not-real'}
volc={'VOLC_RTC_APP_ID':'0123456789abcdef01234567','VOLC_RTC_APP_KEY':'fixture-volc-key-not-real'}
scenarios=[('none',{},True),('partial-lk',{'LIVEKIT_URL':lk['LIVEKIT_URL']},True),('partial-volc',{'VOLC_RTC_APP_ID':volc['VOLC_RTC_APP_ID']},True),('lk-auto',lk,True),('volc-auto',volc,True),('lk-explicit',{**lk,'LIVE_PROVIDER':' LiveKit '},True),('volc-explicit',{**volc,'LIVE_PROVIDER':' VOLCENGINE '},True),('both-auto',{**lk,**volc},False),('both-explicit',{**lk,**volc,'LIVE_PROVIDER':'livekit'},False),('lk-mismatch',{**lk,'LIVE_PROVIDER':'volcengine'},False),('volc-mismatch',{**volc,'LIVE_PROVIDER':'livekit'},False),('explicit-missing-lk',{'LIVE_PROVIDER':'livekit'},False),('explicit-missing-volc',{'LIVE_PROVIDER':'volcengine'},False),('unknown',{'LIVE_PROVIDER':'bad-provider'},False),('explicit-partial',{**{'LIVEKIT_URL':lk['LIVEKIT_URL']},'LIVE_PROVIDER':'livekit'},False)]
cases=[('POST','/rtc/token','{}',{}),('POST','/rtc/token','{"publish":true}',{}),('POST','/rtc/token','{"publish":false}',{}),('POST','/rtc/state','{"active":true}',{}),('POST','/rtc/state','{"active":false}',{}),('POST','/rtc/token','{}',{'X-File-Token':'a'*48}),('POST','/rtc/state','{}',{'X-File-Token':'a'*48}),('POST','/rtc/token','{}',{'Origin':'https://foreign.invalid'}),('POST','/rtc/state','{}',{'Origin':'https://foreign.invalid'}),('GET','/healthz',None,{})]
def request(port,m,p,b,h):
 c=http.client.HTTPConnection('127.0.0.1',port,timeout=4)
 try:
  c.request(m,p,body=b,headers={**h,**({'Content-Type':'application/json'} if b is not None else {})});r=c.getresponse();raw=r.read().decode('utf-8');return {'status':r.status,'body':json.loads(raw) if raw and 'json' in r.getheader('content-type','') else raw}
 finally:c.close()
results={}
for name,cfg,expect_up in scenarios:
 d=run/name;d.mkdir();static=d/'static';static.mkdir();(static/'index.html').write_text('fixture')
 with socket.socket() as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
 env={k:v for k,v in os.environ.items() if not k.upper().startswith(('GITHUB_','MAPAY_','LIVEKIT_','VOLC_RTC_','AUTH_','ACCOUNT_','MYTS_','MYTEAMSPEAK_','MATRIX_','LIVE_PROVIDER','WEB_','ALLOWED_','ACCESS_TOKEN','CHAT_HISTORY_DIR','BANNER_CACHE_DIR','HOST','PORT','LOG_LEVEL','JAVA_TOOL_OPTIONS','JDK_JAVA_OPTIONS','_JAVA_OPTIONS','NODE_USE_ENV_PROXY','HTTP_PROXY','HTTPS_PROXY','ALL_PROXY'))}
 env.update(HOST='127.0.0.1',PORT=str(port),LOG_LEVEL='WARN',WEB_DIST=str(static),ACCESS_TOKEN='fixture-only',ALLOWED_ORIGINS='https://fixture.invalid',ALLOWED_INTERNAL_HOSTS='127.0.0.1',AUTH_DB_PATH=str(d/'fixture.db'),CHAT_HISTORY_DIR=str(d/'history'),BANNER_CACHE_DIR=str(d/'banner'),NO_PROXY='127.0.0.1,localhost',WEB_APP_ORIGIN='https://fixture.invalid',**cfg)
 java=shutil.which('java');assert java
 cmd=[java,'-Xms16m','-Xmx256m','-cp',str(OLD/'gateway'/'build'/'install'/'webgateway'/'lib'/'*'),'web.GatewayKt'] if label=='kotlin' else [str(RUST/'target'/'release'/'gateway.exe')]
 with (d/'runtime.log').open('wb') as f:
  proc=subprocess.Popen(cmd,cwd=d,env=env,stdout=f,stderr=subprocess.STDOUT,creationflags=flags)
  try:
   up=False
   for _ in range(80):
    if proc.poll() is not None:break
    try:
     if request(port,'GET','/healthz',None,{})['status']==200:up=True;break
    except OSError:time.sleep(.1)
   if not up and proc.poll() is None:raise RuntimeError('fixture neither bound nor failed: '+name)
   rec={'startup':up,'expected':expect_up,'exit_nonzero':proc.poll() not in (None,0) if not up else None,'responses':[{'request':[m,p,h],**request(port,m,p,b,h)} for m,p,b,h in cases] if up else []}
   results[name]=rec;print(label,name,'up',up,'expected',expect_up,flush=True)
  finally:
   if proc.poll() is None:
    proc.terminate()
    try:proc.wait(timeout=5)
    except subprocess.TimeoutExpired:proc.kill();proc.wait(timeout=5)
(run/'result.json').write_text(json.dumps(results,ensure_ascii=False,indent=2),encoding='utf-8');print('EVIDENCE',run,'startup cases',len(results),'HTTP cases',sum(len(x['responses']) for x in results.values()))
assert all(x['startup']==x['expected'] and (x['startup'] or x['exit_nonzero']) for x in results.values())
if label=='rust':
 prior=json.loads(sorted(HERE.glob('kotlin-*/result.json'))[-1].read_text(encoding='utf-8')); diffs=[]
 for name,r in results.items():
  if r!=prior[name]:
   if r['startup']!=prior[name]['startup'] or r['exit_nonzero']!=prior[name]['exit_nonzero']:diffs.append({'scenario':name,'kind':'startup','kotlin':prior[name]['startup'],'rust':r['startup']})
   for k,item in zip(prior[name]['responses'],r['responses']):
    if k!=item:diffs.append({'scenario':name,'kotlin':k,'rust':item})
 (run/'differences.json').write_text(json.dumps(diffs,ensure_ascii=False,indent=2),encoding='utf-8');print('differences',len(diffs),json.dumps(diffs,ensure_ascii=False,indent=2)); assert not diffs
