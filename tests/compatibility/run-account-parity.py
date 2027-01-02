# Fixed baseline, synthetic loopback only. Run kotlin first, then rust after a release build.
from pathlib import Path
from kotlin_baseline import baseline_dir
import os, sys, subprocess, time, json, socket, http.client, shutil
RUST=Path(__file__).resolve().parents[2]; ROOT=RUST.parent; OLD=baseline_dir(); HERE=RUST/'target'/'stage9-account-parity'; HERE.mkdir(parents=True,exist_ok=True)
assert subprocess.check_output(['git','-C',str(OLD),'rev-parse','HEAD'],text=True).strip()=='09e2024e83900512cef22ca5e81367865803335c'
assert sys.argv[1] in ('kotlin','rust'); label=sys.argv[1]; flag=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0
run=HERE/(label+'-'+time.strftime('%Y%m%d-%H%M%S'));run.mkdir()
# Manual redirects, no browser, no contact with any external account provider.
cases=[('POST','/account/avatar',None,{}),('DELETE','/account/avatar',None,{}),('POST','/account/resume','invalid',{}),('DELETE','/account/resume',None,{}),('DELETE','/account/resume',None,{'X-Forwarded-Proto':'https'}),('GET','/cloud-avatar/invalid',None,{}),('GET','/auth/github/start',None,{}),('GET','/auth/github/callback',None,{}),('GET','/auth/github/bind/start',None,{}),('GET','/auth/github/bind/callback',None,{}),('GET','/auth/github/status',None,{}),('POST','/auth/github/unbind',None,{}),('GET','/auth/mapay/start',None,{}),('GET','/auth/mapay/bind/start',None,{}),('GET','/auth/mapay/callback/invalid?state=',None,{}),('GET','/auth/mapay/status',None,{}),('POST','/auth/mapay/unbind?type=qq',None,{})]
for provider in ('qq','wx','alipay','invalid'):
 for mode in ('start','bind/start'):
  cases.append(('GET',f'/auth/mapay/{mode}?type={provider}',None,{}))
for m,p in [('POST','/account/avatar'),('DELETE','/account/resume'),('POST','/account/resume'),('POST','/auth/github/unbind'),('POST','/auth/mapay/unbind?type=qq')]:
 cases.append((m,p,None,{'Origin':'https://foreign.invalid'}))
for m,p in [('GET','/auth/github/status'),('GET','/auth/mapay/status'),('DELETE','/account/resume')]:
 cases.append((m,p,None,{'Cookie':'huixiang_account='+'a'*64}))
def get(port,method,path,body,headers):
 c=http.client.HTTPConnection('127.0.0.1',port,timeout=5)
 try:
  c.request(method,path,body=body,headers=headers);r=c.getresponse(); raw=r.read().decode('utf-8',errors='replace'); typ=r.getheader('content-type',''); data=json.loads(raw) if 'json' in typ and raw else raw
  cookie=r.getheader('set-cookie'); attrs=sorted(s.strip().lower() for s in cookie.split(';')) if cookie else None
  return {'status':r.status,'location':r.getheader('location'),'cookie':attrs,'body':data}
 finally:c.close()
results={}
for scenario in ('storage-disabled','storage-configured','remember-disabled'):
 d=run/scenario;d.mkdir();static=d/'static';static.mkdir();(static/'index.html').write_text('fixture');(d/'blocked').write_text('not a directory')
 with socket.socket() as s:s.bind(('127.0.0.1',0)); port=s.getsockname()[1]
 env={k:v for k,v in os.environ.items() if not k.upper().startswith(('GITHUB_','MAPAY_','LIVEKIT_','VOLC_RTC_','AUTH_','ACCOUNT_','MYTS_','MYTEAMSPEAK_','MATRIX_','LIVE_PROVIDER','WEB_','ALLOWED_','ACCESS_TOKEN','CHAT_HISTORY_DIR','BANNER_CACHE_DIR','HOST','PORT','LOG_LEVEL','JAVA_TOOL_OPTIONS','JDK_JAVA_OPTIONS','_JAVA_OPTIONS','NODE_USE_ENV_PROXY','HTTP_PROXY','HTTPS_PROXY','ALL_PROXY'))}
 env.update(HOST='127.0.0.1',PORT=str(port),LOG_LEVEL='WARN',WEB_DIST=str(static),ACCESS_TOKEN='not-a-real-token',ALLOWED_ORIGINS='https://fixture.invalid',ALLOWED_INTERNAL_HOSTS='127.0.0.1',AUTH_DB_PATH=str(d/'blocked'/'fixture.db' if scenario=='storage-disabled' else d/'fixture.db'),CHAT_HISTORY_DIR=str(d/'history'),BANNER_CACHE_DIR=str(d/'banner'),NO_PROXY='127.0.0.1,localhost',WEB_APP_ORIGIN='https://fixture.invalid',ACCOUNT_REMEMBER_DAYS='0' if scenario=='remember-disabled' else '30')
 java=shutil.which('java'); assert java
 cmd=[java,'-Xms16m','-Xmx256m','-cp',str(OLD/'gateway'/'build'/'install'/'webgateway'/'lib'/'*'),'web.GatewayKt'] if label=='kotlin' else [str(RUST/'target'/'release'/'gateway.exe')]
 with (d/'runtime.log').open('wb') as f:
  proc=subprocess.Popen(cmd,cwd=d,env=env,stdout=f,stderr=subprocess.STDOUT,creationflags=flag)
  try:
   for _ in range(100):
    if proc.poll() is not None:raise RuntimeError(f'fixture exited {proc.returncode}')
    try:
     if get(port,'GET','/healthz',None,{})['status']==200:break
    except OSError:time.sleep(.15)
   else:raise RuntimeError('not ready')
   results[scenario]=[{'request':[m,p,h],**get(port,m,p,b,h)} for m,p,b,h in cases]
  finally:
   if proc.poll() is None:
    proc.terminate()
    try:proc.wait(timeout=5)
    except subprocess.TimeoutExpired:proc.kill();proc.wait(timeout=5)
(run/'result.json').write_text(json.dumps(results,ensure_ascii=False,indent=2),encoding='utf-8')
print('EVIDENCE',run,'cases',sum(map(len,results.values())))
if label=='rust':
 old_runs=sorted(HERE.glob('kotlin-*/result.json')); assert old_runs
 prior=json.loads(old_runs[-1].read_text(encoding='utf-8')); mismatches=[]
 for scene,items in results.items():
  for k,r in zip(prior[scene],items):
   for field in ('status','location','cookie','body'):
    if k[field]!=r[field]:mismatches.append({'scenario':scene,'request':k['request'],'field':field,'kotlin':k[field],'rust':r[field]})
 (run/'differences.json').write_text(json.dumps(mismatches,ensure_ascii=False,indent=2),encoding='utf-8'); print('differences',len(mismatches));print(json.dumps(mismatches,ensure_ascii=False,indent=2)); assert not mismatches, 'Kotlin/Rust account HTTP mismatch'
