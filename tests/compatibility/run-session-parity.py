# Start baseline Kotlin in an isolated local workspace, then compare real WS snapshots via a synthetic UDP peer.
from pathlib import Path
from kotlin_baseline import baseline_dir
import os, subprocess, socket, time, json, urllib.request, shutil, sys
r=Path(__file__).resolve().parents[2]; old=baseline_dir()
assert subprocess.check_output(['git','-C',str(old),'rev-parse','HEAD'],text=True).strip()=='09e2024e83900512cef22ca5e81367865803335c'
base=r/'target'/('stage8-files-parity' if '--files' in sys.argv else 'stage7-chat-parity' if '--chat' in sys.argv else 'stage6-actions-parity' if '--actions' in sys.argv else 'stage4-parity');base.mkdir(exist_ok=True);run=base/time.strftime('%Y%m%d-%H%M%S');run.mkdir()
flags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0
env={k:v for k,v in os.environ.items() if not k.upper().startswith(('GITHUB_','MAPAY_','LIVEKIT_','VOLC_RTC_','AUTH_','ACCOUNT_REMEMBER','LIVE_PROVIDER','WEB_','ALLOWED_','ACCESS_TOKEN','CHAT_HISTORY_DIR','BANNER_CACHE_DIR','HOST','PORT','LOG_LEVEL','JAVA_TOOL_OPTIONS','JDK_JAVA_OPTIONS','_JAVA_OPTIONS','NODE_USE_ENV_PROXY','HTTP_PROXY','HTTPS_PROXY','ALL_PROXY'))}
with socket.socket() as s:
 s.bind(('127.0.0.1',0));port=s.getsockname()[1]
env.update(HOST='127.0.0.1',PORT=str(port),LOG_LEVEL='WARN',WEB_DIST=str(run/'static'),ACCESS_TOKEN='stage4-fixture-token',ALLOWED_ORIGINS='',ALLOWED_INTERNAL_HOSTS='127.0.0.1',AUTH_DB_PATH=str(run/'fixture.db'),CHAT_HISTORY_DIR=str(run/'history'),BANNER_CACHE_DIR=str(run/'banner'),NO_PROXY='127.0.0.1,localhost',KOTLIN_FIXTURE_PORT=str(port),KOTLIN_ACTION_FIXTURE_PORT=str(port),KOTLIN_CHAT_FIXTURE_PORT=str(port),KOTLIN_FILE_FIXTURE_PORT=str(port))
java=str(Path(os.environ['JAVA_HOME'])/'bin'/('java.exe' if os.name=='nt' else 'java')) if os.environ.get('JAVA_HOME') else shutil.which('java')
assert java
jarroot=old/'gateway'/'build'/'install'/'webgateway'/'lib'
opener=urllib.request.build_opener(urllib.request.ProxyHandler({}))
if '--frontend' in sys.argv:
 front=r.parent/'前端'; candidates=sorted((front/'node_modules'/'.pnpm').glob('esbuild@*/node_modules/esbuild/bin/esbuild'))
 assert candidates, 'frontend esbuild dependency unavailable'
 bundle=run/'gateway-fixture.mjs'
 compile=subprocess.run(['node',str(candidates[-1]),str(front/'src'/'gateway.ts'),'--bundle','--platform=node','--format=esm','--define:import.meta.env.DEV=true','--define:import.meta.env.VITE_GATEWAY_ORIGIN=""',f'--outfile={bundle}'],cwd=front,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,encoding='utf-8',errors='replace',timeout=30,creationflags=flags)
 (run/'frontend-build.log').write_text(compile.stdout,encoding='utf-8');assert compile.returncode==0,compile.stdout
 env['STAGE4_FRONTEND_BUNDLE']=str(bundle)
print('evidence',run,flush=True)
with (run/'kotlin.log').open('wb') as out:
 p=subprocess.Popen([java,'-Xms16m','-Xmx256m','-cp',str(jarroot/'*'),'web.GatewayKt'],cwd=run,env=env,stdout=out,stderr=subprocess.STDOUT,creationflags=flags)
 try:
  for _ in range(80):
   if p.poll() is not None:raise RuntimeError(f'Kotlin exited: {p.returncode}')
   try:
    with opener.open(f'http://127.0.0.1:{port}/healthz',timeout=.3) as resp:
     if resp.status==200 and resp.read()==b'ok':break
   except OSError:time.sleep(.15)
  else:raise RuntimeError('Kotlin listener unavailable')
  test=subprocess.run(['cargo','test','-p','gateway','--test','ts_session','--offline','--locked','-j','2','--','--exact',('file_management_http_and_optional_kotlin_parity' if '--files' in sys.argv else 'chat_websocket_and_optional_kotlin_parity' if '--chat' in sys.argv else 'channel_member_operations_and_optional_kotlin_parity' if '--actions' in sys.argv else 'local_rust_snapshot_and_optional_kotlin_wire_parity'),'--nocapture'],cwd=r,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,encoding='utf-8',errors='replace',timeout=120,creationflags=flags)
  (run/'comparison.log').write_text(test.stdout,encoding='utf-8');print(test.stdout,flush=True)
  assert test.returncode==0 and ('KOTLIN_RUST_FILES_PARITY=PASS' if '--files' in sys.argv else 'KOTLIN_RUST_CHAT_PARITY=PASS' if '--chat' in sys.argv else 'KOTLIN_RUST_CHANNEL_ACTIONS_PARITY=PASS' if '--actions' in sys.argv else 'KOTLIN_RUST_FULL_STATE_PARITY=PASS') in test.stdout
  if '--files' in sys.argv:
   if '--frontend' in sys.argv:assert 'ACTUAL_FRONTEND_FILES=PASS' in test.stdout
  elif '--chat' in sys.argv:
   if '--frontend' in sys.argv:assert 'ACTUAL_FRONTEND_CHAT=PASS' in test.stdout
  elif '--actions' in sys.argv:
   if '--frontend' in sys.argv:assert 'ACTUAL_FRONTEND_GATEWAY_ACTIONS=PASS' in test.stdout
   settings=subprocess.run(['cargo','test','-p','gateway','--test','ts_session','--offline','--locked','-j','2','--','--exact','server_password_http_and_optional_kotlin_parity','--nocapture'],cwd=r,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,encoding='utf-8',errors='replace',timeout=120,creationflags=flags)
   (run/'server-settings.log').write_text(settings.stdout,encoding='utf-8');print(settings.stdout,flush=True)
   assert settings.returncode==0 and 'KOTLIN_RUST_PASSWORD_SETTINGS_PARITY=PASS' in settings.stdout
  elif '--frontend' in sys.argv:assert 'ACTUAL_FRONTEND_GATEWAY_RECOVERY=PASS' in test.stdout and 'ACTUAL_FRONTEND_GATEWAY_VOICE=PASS' in test.stdout
  (run/'result.json').write_text(json.dumps({'status':'PASS','comparison':('HTTP file list, byte lengths, upload/rename conflicts, avatars/icons/banner' if '--files' in sys.argv else 'channel/private chat echo, UID, permission error and channel history pages' if '--chat' in sys.argv else 'channel/client operations, errors, events and state' if '--actions' in sys.argv else 'complete decoded state excluding 3 volatile fields (address/fileToken/avatarToken)'),'kotlin_baseline':'09e2024e83900512cef22ca5e81367865803335c','actual_frontend':'PASS' if '--frontend' in sys.argv else 'not_run','actual_frontend_voice':'PASS' if '--frontend' in sys.argv and '--actions' not in sys.argv and '--chat' not in sys.argv and '--files' not in sys.argv else 'not_run','password_settings':'PASS' if '--actions' in sys.argv else 'not_run'},indent=2))
 finally:
  if p.poll() is None:
   p.terminate()
   try:p.wait(timeout=5)
   except subprocess.TimeoutExpired:p.kill();p.wait(timeout=5)
print('owned Kotlin fixture stopped',flush=True)
