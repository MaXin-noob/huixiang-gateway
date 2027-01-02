# Normal-load comparison: exact Kotlin candidate and Rust source, localhost only, synthetic Opus.
from pathlib import Path
from kotlin_baseline import baseline_dir
import os, subprocess, socket, time, json, urllib.request, shutil
r=Path(__file__).resolve().parents[2];old=baseline_dir()
assert subprocess.check_output(['git','-C',str(old),'rev-parse','HEAD'],text=True).strip()=='09e2024e83900512cef22ca5e81367865803335c'
base=r/'target'/'stage5-voice-parity';base.mkdir(exist_ok=True);run=base/time.strftime('%Y%m%d-%H%M%S');run.mkdir()
flags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0
env={k:v for k,v in os.environ.items() if not k.upper().startswith(('GITHUB_','MAPAY_','LIVEKIT_','VOLC_RTC_','AUTH_','ACCOUNT_REMEMBER','LIVE_PROVIDER','WEB_','ALLOWED_','ACCESS_TOKEN','CHAT_HISTORY_DIR','BANNER_CACHE_DIR','HOST','PORT','LOG_LEVEL','JAVA_TOOL_OPTIONS','JDK_JAVA_OPTIONS','_JAVA_OPTIONS','NODE_USE_ENV_PROXY','HTTP_PROXY','HTTPS_PROXY','ALL_PROXY','KOTLIN_FIXTURE','KOTLIN_VOICE_FIXTURE'))}
with socket.socket() as s:s.bind(('127.0.0.1',0));port=s.getsockname()[1]
env.update(HOST='127.0.0.1',PORT=str(port),LOG_LEVEL='WARN',WEB_DIST=str(run/'static'),ACCESS_TOKEN='stage4-fixture-token',ALLOWED_ORIGINS='',ALLOWED_INTERNAL_HOSTS='127.0.0.1',AUTH_DB_PATH=str(run/'fixture.db'),CHAT_HISTORY_DIR=str(run/'history'),BANNER_CACHE_DIR=str(run/'banner'),NO_PROXY='127.0.0.1,localhost',KOTLIN_VOICE_FIXTURE_PORT=str(port))
def jdk(name):
 return str(Path(os.environ['JAVA_HOME'])/'bin'/(name+('.exe' if os.name=='nt' else ''))) if os.environ.get('JAVA_HOME') else shutil.which(name)
java,javac=jdk('java'),jdk('javac');assert java and javac
jarroot=old/'gateway'/'build'/'install'/'webgateway'/'lib'
classes=run/'classes';classes.mkdir()
subprocess.run([javac,'-encoding','UTF-8','-cp',str(jarroot/'*'),'-d',str(classes),str(r/'tests/compatibility/KotlinVoiceFixture.java')],env=env,cwd=run,check=True,creationflags=flags)
opener=urllib.request.build_opener(urllib.request.ProxyHandler({}))
print('evidence',run,flush=True)
with (run/'kotlin.log').open('wb') as out:
 p=subprocess.Popen([java,'-Xms16m','-Xmx256m','-cp',str(classes)+os.pathsep+str(jarroot/'*'),'KotlinVoiceFixture'],cwd=run,env=env,stdin=subprocess.PIPE,stdout=out,stderr=subprocess.STDOUT,creationflags=flags)
 try:
  for _ in range(80):
   if p.poll() is not None:raise RuntimeError(f'Kotlin exited: {p.returncode}')
   try:
    with opener.open(f'http://127.0.0.1:{port}/healthz',timeout=.3) as resp:
     if resp.status==200 and resp.read()==b'ok':break
   except OSError:time.sleep(.15)
  else:raise RuntimeError('Kotlin listener unavailable')
  test=subprocess.run(['cargo','test','--release','-p','gateway','--test','ts_session','--offline','--locked','-j','2','--','--exact','local_normal_voice_latency_optional_kotlin_parity','--nocapture'],cwd=r,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,encoding='utf-8',errors='replace',timeout=120,creationflags=flags)
  (run/'comparison.log').write_text(test.stdout,encoding='utf-8');print(test.stdout,flush=True)
  if test.returncode!=0:raise RuntimeError('local voice test failed')
  report=json.loads(next(x.split('VOICE_LATENCY_REPORT=',1)[1] for x in test.stdout.splitlines() if 'VOICE_LATENCY_REPORT=' in x))
  p.stdin.write(b'\n');p.stdin.flush();p.wait(timeout=10);out.flush()
  oldlog=(run/'kotlin.log').read_text(encoding='utf-8',errors='replace')
  totals=json.loads(next(x.split('KOTLIN_VOICE_TOTALS=',1)[1] for x in oldlog.splitlines() if 'KOTLIN_VOICE_TOTALS=' in x))
  report['kotlin_queue']=totals
  report['kotlin_baseline']='09e2024e83900512cef22ca5e81367865803335c'
  report['rust_profile']='release-optimized embedded gateway'
  report['status']='PASS' if report['gate_pass'] and totals['frames_dequeued']==74 and totals['expired_drops']==0 and totals['capacity_drops']==0 and totals['active_ws']==totals['active_sessions']==totals['active_ts']==0 else 'FAIL'
  (run/'result.json').write_text(json.dumps(report,ensure_ascii=False,indent=2),encoding='utf-8')
  print(json.dumps(report,ensure_ascii=False,indent=2),flush=True)
 finally:
  if p.poll() is None:
   p.terminate()
   try:p.wait(timeout=5)
   except subprocess.TimeoutExpired:p.kill();p.wait(timeout=5)
print('owned Kotlin fixture stopped',flush=True)
assert report['status']=='PASS',report
