"""Original Windows shell + real frontend Gateway class; test page is NOT the full UI.
No TS target, account, mic, public endpoint, screen control or updater. Refuse to
launch when another copy is running. Preserve only the small sanitized outcome.
"""
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import hashlib, http.client, json, os, secrets, shutil, socket, subprocess, sys, tempfile, threading, time

if os.name != 'nt':
    raise SystemExit("Windows with the existing original client is required")
root=Path(__file__).resolve().parents[2]
client=root.parent/'客户端'
front=root.parent/'前端'
exe=client/'src-tauri/target/release/huixiang.exe'
if not exe.is_file(): raise SystemExit('client Release is unavailable')
flag=subprocess.CREATE_NO_WINDOW
already=subprocess.check_output(['tasklist','/FI','IMAGENAME eq huixiang.exe','/FO','CSV','/NH'],creationflags=flag)
if b'"huixiang.exe"' in already.lower():
    raise SystemExit('existing huixiang.exe: skipped; no process was touched')
run=root/'target/stage11-windows'/time.strftime('%Y%m%d-%H%M%S')
run.mkdir(parents=True)
result={}; finished=threading.Event(); ticket=secrets.token_hex(16)
src=sorted((front/'node_modules/.pnpm').glob('esbuild@*/node_modules/esbuild/bin/esbuild'))
if not src:raise SystemExit('preinstalled local esbuild required')
with socket.socket() as probe:
    probe.bind(('127.0.0.1',0)); gp=probe.getsockname()[1]
with tempfile.TemporaryDirectory(prefix='offline-client-',dir=run,ignore_cleanup_errors=True) as t:
    d=Path(t); config=d/'config'; config.mkdir(); wv=d/'profile';wv.mkdir()
    (config/'client-settings.json').write_text(json.dumps({'startupBehavior':'minimized','autoCheckUpdate':False,
        'closeBehavior':'quit','rememberWindowState':False,'shortcuts':{'mute':'','pushToTalk':'','toggleWindow':''}}),encoding='utf-8')
    bundle=d/'gateway.mjs'
    esbuild=src[-1];cmd=['node',str(esbuild)] if esbuild.read_bytes()[:2]==b'#!' else [str(esbuild)]
    subprocess.run(cmd+[str(front/'src/gateway.ts'),'--bundle','--platform=browser','--format=esm',
        '--define:import.meta.env.DEV=true','--define:import.meta.env.VITE_GATEWAY_ORIGIN=""','--outfile='+str(bundle)],check=True,creationflags=flag)
    js="""import { Gateway } from '/gateway.mjs';
const done=Promise.withResolvers(), events=Promise.withResolvers(), gw=new Gateway('ws://127.0.0.1:%d/ws','offline-shell-test',
 {onRoundTrip:ms=>done.resolve(ms),onServerEvents:items=>events.resolve(items),onError:()=>done.reject(Error('gateway'))});
const badge=window.__HUIXIANG_CLIENT__??{};
const report=o=>fetch('/result/%s',{method:'POST',body:JSON.stringify(o)});
try {await gw.open();gw.requestServerEvents();
 const [rtt,items]=await Promise.race([Promise.all([done.promise,events.promise]),new Promise((_,rej)=>setTimeout(()=>rej(Error('timeout')),10000))]);
 if (badge.platform!=='windows'||!badge.version||!gw.isReady||!gw.supportsRecovery||!Array.isArray(items)||items.length!==0||!(rtt>=0)) throw Error('assertion');
 await report({status:'PASS',platform:'windows',version:badge.version,ready:true,recoveryPong:true,emptyServerEvents:true,rttMs:rtt});
} catch(e) {await report({status:'FAIL',reason:e.message});}finally {gw.close();}
"""%(gp,ticket)
    class Handler(BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def do_GET(self):
            data={'/':('text/html',b'<!doctype html><meta charset=utf-8><script type=module src="/check.mjs"></script>'),
                  '/check.mjs':('text/javascript',js.encode()),'/gateway.mjs':('text/javascript',bundle.read_bytes())}.get(self.path)
            if not data:self.send_error(404);return
            self.send_response(200);self.send_header('Content-Type',data[0]);self.send_header('Content-Security-Policy',f"default-src 'none'; script-src 'self'; connect-src 'self' ws://127.0.0.1:{gp}; img-src 'none'; frame-src 'none'");self.end_headers();self.wfile.write(data[1])
        def do_POST(self):
            if self.path!='/result/'+ticket:self.send_error(404);return
            n=int(self.headers.get('Content-Length','0'))
            if not 0<n<1024:self.send_error(400);return
            result.update(json.loads(self.rfile.read(n)));self.send_response(204);self.end_headers();finished.set()
    http=ThreadingHTTPServer(('127.0.0.1',0),Handler)
    thread=threading.Thread(target=http.serve_forever,daemon=True);thread.start()
    url='http://127.0.0.1:'+str(http.server_address[1])
    clean={k:v for k,v in os.environ.items() if not k.upper().startswith(('GITHUB_','MAPAY_','LIVEKIT_','VOLC_','AUTH_','ACCOUNT_','LIVE_PROVIDER','WEB_','ALLOWED_','ACCESS_TOKEN','CHAT_HISTORY','BANNER_CACHE','HUIXIANG_','WEBVIEW2_','HTTP_PROXY','HTTPS_PROXY','ALL_PROXY','SSLKEYLOGFILE'))}
    clean.update(HOST='127.0.0.1',PORT=str(gp),WEB_DIST=str(d/'none'),LOG_LEVEL='warn',ACCESS_TOKEN='offline-shell-test',ALLOWED_ORIGINS=url,NO_PROXY='127.0.0.1,localhost',CHAT_HISTORY_DIR=str(d/'history'),BANNER_CACHE_DIR=str(d/'banners'),AUTH_DB_PATH=str(d/'db'))
    children=[]
    try:
        children.append(subprocess.Popen([str(root/'target/release/gateway.exe')],cwd=d,env=clean,creationflags=flag,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
        from http.client import HTTPConnection
        for _ in range(50):
            try:
                c=HTTPConnection('127.0.0.1',gp,timeout=.3)
                if c.request('GET','/healthz') is None and c.getresponse().read()==b'ok': break
            except OSError: time.sleep(.1)
            finally: c.close()
        else:raise RuntimeError('local gateway not ready')
        if children[0].poll() is not None:raise RuntimeError('local process exited')
        e={**clean,'HUIXIANG_URL':url+'/','HUIXIANG_CONFIG_DIR':str(config),'HUIXIANG_WEBVIEW_DATA_DIR':str(wv),
           'WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS':'--disable-background-networking --disable-component-update --disable-sync --proxy-server=127.0.0.1:1 --proxy-bypass-list=localhost;127.0.0.1'}
        children.append(subprocess.Popen([str(exe)],cwd=d,env=e,creationflags=flag,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
        if not finished.wait(22):raise RuntimeError('no local WebView fixture result')
        assert result.get('status')=='PASS',result
    finally:
        for child in reversed(children):
            if child.poll() is None:
                child.terminate()
                try: child.wait(timeout=4)
                except subprocess.TimeoutExpired: child.kill();child.wait(timeout=4)
        http.shutdown();http.server_close();thread.join(timeout=2)
        result.update(clientSha256=hashlib.sha256(exe.read_bytes()).hexdigest(), fullUi=False,externalTrafficRequired=False,productionTs=False)
        (run/'result.json').write_text(json.dumps(result,indent=2),encoding='utf-8')
        print('WINDOWS EVIDENCE',run,result)

# WebView2 can release its synthetic profile slightly after its owning app exits.
# Constrain every cleanup attempt to the unique child allocated by this invocation,
# and neither enumerate nor terminate a normal user process to unlock anything.
assert d.parent.resolve()==run.resolve() and d.name.startswith('offline-client-')
for _ in range(20):
    if not d.exists():break
    try:
        if d.is_symlink() or getattr(d,'is_junction',lambda:False)() or d.resolve().parent!=run.resolve():
            raise RuntimeError('unexpected diagnostic cleanup target')
        shutil.rmtree(d)
    except OSError:
        time.sleep(.25)
if d.exists():print('WebView temporary profile still locked:',d.name)
