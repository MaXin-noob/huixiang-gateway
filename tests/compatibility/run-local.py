# Local isolated Kotlin/Rust stage 2 parity run; never use production data.
from pathlib import Path
from kotlin_baseline import baseline_dir
import os, subprocess, socket, time, json, urllib.request, shutil, sys
r=Path(__file__).resolve().parents[2]; old=baseline_dir()
flags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0
suffix='.exe' if os.name=='nt' else ''
assert subprocess.check_output(['git','-C',str(old),'rev-parse','HEAD'],text=True).strip()=='09e2024e83900512cef22ca5e81367865803335c'
base=r/'target'/'stage2-parity';base.mkdir(exist_ok=True); run=base/time.strftime('%Y%m%d-%H%M%S');run.mkdir()
print('evidence',run,flush=True)
static=run/'static';(static/'assets').mkdir(parents=True);(static/'index.html').write_text('fixture index',encoding='utf-8');(static/'assets/hash.js').write_text('fixture script',encoding='utf-8')
def port():
 with socket.socket() as s:
  s.bind(('127.0.0.1',0));return s.getsockname()[1]
ports=[port(),port()]
assert ports[0]!=ports[1]
def isolated_env(label,p):
 e={k:v for k,v in os.environ.items() if not (k.upper().startswith(('GITHUB_','MAPAY_','LIVEKIT_','VOLC_RTC_','AUTH_','ACCOUNT_REMEMBER','LIVE_PROVIDER','WEB_','ALLOWED_','ACCESS_TOKEN','CHAT_HISTORY_DIR','BANNER_CACHE_DIR','HOST','PORT','LOG_LEVEL','JAVA_TOOL_OPTIONS','JDK_JAVA_OPTIONS','_JAVA_OPTIONS','NODE_USE_ENV_PROXY','HTTP_PROXY','HTTPS_PROXY','ALL_PROXY')))}
 d=run/label;d.mkdir()
 banner=d/'banner';banner.mkdir()
 # The original 30-route contract has no usable binding DB (unbind=503).
 (d/'unavailable-db-parent').write_text('fixture',encoding='utf-8')
 (banner/('a'*32+'.banner')).write_bytes(b'HXB1\nimage/png\n'+bytes([137,80,78,71,13,10,26,10]))
 e.update(HOST='127.0.0.1',PORT=str(p),LOG_LEVEL='WARN',WEB_DIST=str(static),ACCESS_TOKEN='stage2-fixture-token',ALLOWED_ORIGINS='',ALLOWED_INTERNAL_HOSTS='',AUTH_DB_PATH=str(d/'unavailable-db-parent'/'fixture.db'),CHAT_HISTORY_DIR=str(d/'history'),BANNER_CACHE_DIR=str(d/'banner'),NO_PROXY='127.0.0.1,localhost')
 if '--paired-rtc' in sys.argv:
  e.update(ACCESS_TOKEN='rtc-test',ALLOWED_INTERNAL_HOSTS='127.0.0.1',VOLC_RTC_APP_ID='0123456789abcdef01234567',VOLC_RTC_APP_KEY='fixture-volc-key-not-real')
 return e,d
envs=[isolated_env('kotlin',ports[0]),isolated_env('rust',ports[1])]
java=str(Path(os.environ['JAVA_HOME'])/'bin'/('java'+suffix)) if os.environ.get('JAVA_HOME') else shutil.which('java')
assert java, 'JDK not found'
jarroot=old/'gateway'/'build'/'install'/'webgateway'/'lib'
exe=r/'target/release'/('gateway'+suffix)
health=r/'target/release'/('healthcheck'+suffix)
cmds=[[java,'-Xms16m','-Xmx256m','-cp',str(jarroot/'*'),'web.GatewayKt'],[str(exe)]]
procs=[]; files=[]
opener=urllib.request.build_opener(urllib.request.ProxyHandler({}))
try:
 for cmd,(env,d) in zip(cmds,envs):
  f=(d/'runtime.log').open('wb');files.append(f)
  p=subprocess.Popen(cmd,cwd=d,env=env,stdout=f,stderr=subprocess.STDOUT,creationflags=flags)
  procs.append(p)
 for p,n in zip(procs,ports):
  for _ in range(80):
   if p.poll() is not None: raise RuntimeError(f'fixture process exited: {p.returncode}')
   try:
    with opener.open(f'http://127.0.0.1:{n}/healthz',timeout=.3) as resp:
     if resp.status==200 and resp.read()==b'ok': break
   except OSError:time.sleep(.15)
  else: raise RuntimeError('fixture listener not ready')
 if '--paired-rtc' in sys.argv:
  e={**envs[1][0],'STAGE11_PAIR_PORTS':','.join(map(str,ports)),'CARGO_NET_OFFLINE':'true'}
  cmd=['cargo','test','--offline','--locked','-j','2','--test','rtc_stage10','stage11_real_kotlin_rust_stream_and_weblive','--','--ignored','--nocapture']
  with (run/'rtc-pair.log').open('wb') as f:
   result=subprocess.run(cmd,cwd=r,env=e,stdout=f,stderr=subprocess.STDOUT,timeout=210,creationflags=flags)
  assert result.returncode==0,(run/'rtc-pair.log')
  print('REAL KOTLIN/RUST native stream and weblive PASS',flush=True)
 else:
  cmp=subprocess.run(['node',str(r/'tests/compatibility/compare.mjs'),('--signed-out' if '--signed-out' in sys.argv else '--runtime'),*map(str,ports)],cwd=r,env=envs[1][0],capture_output=True,text=True,encoding='utf-8',timeout=25,creationflags=flags)
  (run/'comparison.log').write_text(cmp.stdout+cmp.stderr,encoding='utf-8')
  print(cmp.stdout,cmp.stderr,flush=True)
  if cmp.returncode!=0: raise RuntimeError('runtime difference test failed')
  e=envs[1][0]
  good=subprocess.run([str(health)],env=e,cwd=envs[1][1],capture_output=True,text=True,timeout=10,creationflags=flags)
  bad=subprocess.run([str(health)],env={**e,'ACCESS_TOKEN':'wrong'},cwd=envs[1][1],capture_output=True,text=True,timeout=10,creationflags=flags)
  conflict=subprocess.run([str(exe)],env=e,cwd=envs[1][1],capture_output=True,text=True,timeout=10,creationflags=flags)
  assert good.returncode==0 and bad.returncode!=0 and conflict.returncode!=0,(good.returncode,bad.returncode,conflict.returncode)
  result={'status':'PASS','ports':ports,'healthcheck_good':good.returncode,'healthcheck_bad':bad.returncode,'duplicate_port':conflict.returncode,'duplicate_port_logs':conflict.stdout+conflict.stderr}
  result['routeChecks']=len([line for line in cmp.stdout.splitlines() if line.startswith('ROUTE PASS ')])
  result['signedOutFrameTypes']=next((line.removeprefix('WS SIGNED_OUT PASS ').split() for line in cmp.stdout.splitlines() if line.startswith('WS SIGNED_OUT PASS ')),[])
  (run/'result.json').write_text(json.dumps(result,ensure_ascii=False,indent=2),encoding='utf-8')
  print(json.dumps(result,ensure_ascii=False),flush=True)
finally:
 for p in procs:
  if p.poll() is None:
   p.terminate()
   try:p.wait(timeout=5)
   except subprocess.TimeoutExpired:p.kill();p.wait(timeout=5)
 for f in files:f.close()
 for n in ports:
  try:
   with socket.create_connection(('127.0.0.1',n),timeout=.2): raise RuntimeError(f'fixture port still open {n}')
  except OSError:pass
 print('all owned fixture processes stopped, ports closed',flush=True)
