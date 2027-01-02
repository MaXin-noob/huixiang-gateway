# Windows local synthetic HTTP/WS process benchmark. 3 independent paired rounds; no TS or external account/RTC connections.
from pathlib import Path
from kotlin_baseline import baseline_dir
import os,sys,subprocess,socket,time,json,struct,base64,hashlib,statistics as st,http.client,ctypes as c,ctypes.wintypes as w,shutil,math
RUST=Path(__file__).resolve().parents[2];ROOT=RUST.parent;OLD=baseline_dir();HERE=RUST/'target'/'stage11-resource';HERE.mkdir(parents=True,exist_ok=True)
assert os.name=='nt'; assert subprocess.check_output(['git','-C',str(OLD),'rev-parse','HEAD'],text=True).strip()=='09e2024e83900512cef22ca5e81367865803335c'
smoke='--smoke' in sys.argv;run=HERE/(('smoke-' if smoke else 'benchmark-')+time.strftime('%Y%m%d-%H%M%S'));run.mkdir();flags=subprocess.CREATE_NO_WINDOW
k=c.WinDLL('kernel32',use_last_error=True);papi=c.WinDLL('psapi',use_last_error=True)
class PMC(c.Structure):_fields_=[('cb',w.DWORD),('faults',w.DWORD)]+[(n,c.c_size_t) for n in ('peak_ws','ws','q_peak_paged','q_paged','q_peak_nonpaged','q_nonpaged','pagefile','peak_pagefile','private')]
class BASIC(c.Structure):_fields_=[('PerProcessUserTimeLimit',c.c_longlong),('PerJobUserTimeLimit',c.c_longlong),('LimitFlags',w.DWORD),('MinimumWorkingSetSize',c.c_size_t),('MaximumWorkingSetSize',c.c_size_t),('ActiveProcessLimit',w.DWORD),('Affinity',c.c_size_t),('PriorityClass',w.DWORD),('SchedulingClass',w.DWORD)]
class IO(c.Structure):_fields_=[(n,c.c_ulonglong) for n in ('ReadOperationCount','WriteOperationCount','OtherOperationCount','ReadTransferCount','WriteTransferCount','OtherTransferCount')]
class EXT(c.Structure):_fields_=[('BasicLimitInformation',BASIC),('IoInfo',IO),('ProcessMemoryLimit',c.c_size_t),('JobMemoryLimit',c.c_size_t),('PeakProcessMemoryUsed',c.c_size_t),('PeakJobMemoryUsed',c.c_size_t)]
k.GetCurrentProcess.restype=w.HANDLE;k.GetProcessAffinityMask.argtypes=[w.HANDLE,c.POINTER(c.c_size_t),c.POINTER(c.c_size_t)];k.SetProcessAffinityMask.argtypes=[w.HANDLE,c.c_size_t]
k.GetProcessTimes.argtypes=[w.HANDLE,c.POINTER(w.FILETIME),c.POINTER(w.FILETIME),c.POINTER(w.FILETIME),c.POINTER(w.FILETIME)];papi.GetProcessMemoryInfo.argtypes=[w.HANDLE,c.POINTER(PMC),w.DWORD]
k.CreateJobObjectW.argtypes=[c.c_void_p,w.LPCWSTR];k.CreateJobObjectW.restype=w.HANDLE;k.SetInformationJobObject.argtypes=[w.HANDLE,c.c_int,c.c_void_p,w.DWORD];k.AssignProcessToJobObject.argtypes=[w.HANDLE,w.HANDLE];k.CloseHandle.argtypes=[w.HANDLE]
parent,sysmask=c.c_size_t(),c.c_size_t();assert k.GetProcessAffinityMask(k.GetCurrentProcess(),c.byref(parent),c.byref(sysmask));bits=[i for i in range(c.sizeof(c.c_size_t)*8) if parent.value>>i&1];chosen=bits[-min(4,len(bits)):];mask=sum(1<<b for b in chosen)
def configure(proc):
 h=w.HANDLE(int(proc._handle));assert k.SetProcessAffinityMask(h,mask),c.get_last_error();j=k.CreateJobObjectW(None,None);assert j;info=EXT();info.BasicLimitInformation.LimitFlags=0x100;info.ProcessMemoryLimit=1024*1024*1024
 if not k.SetInformationJobObject(j,9,c.byref(info),c.sizeof(info)) or not k.AssignProcessToJobObject(j,h):
  err=c.get_last_error();k.CloseHandle(j);return None,err
 return j,None
def snapshot(proc):
 h=w.HANDLE(int(proc._handle));a,b,ker,usr=w.FILETIME(),w.FILETIME(),w.FILETIME(),w.FILETIME();assert k.GetProcessTimes(h,c.byref(a),c.byref(b),c.byref(ker),c.byref(usr));pm=PMC();pm.cb=c.sizeof(pm);assert papi.GetProcessMemoryInfo(h,c.byref(pm),pm.cb);sec=lambda t:(t.dwHighDateTime*2**32+t.dwLowDateTime)/1e7;return {'cpu_seconds':sec(ker)+sec(usr),'rss_mib':pm.ws/1048576,'private_mib':pm.private/1048576,'time':time.perf_counter()}
def measure(a,b,n,samples):
 dt=b['time']-a['time'];cpu=b['cpu_seconds']-a['cpu_seconds'];return {'pongs':n,'wall_seconds':round(dt,4),'cpu_seconds':round(cpu,6),'cpu_core_percent':round(100*cpu/dt,4),'cpu_ms_per_1000_pongs':round(cpu*1e6/n,4) if n else None,'rss_mib_median':round(st.median(x['rss_mib'] for x in samples),3),'rss_mib_peak':round(max(x['rss_mib'] for x in samples),3),'private_mib_median':round(st.median(x['private_mib'] for x in samples),3)}
def health(port):
 h=http.client.HTTPConnection('127.0.0.1',port,timeout=.4)
 try:h.request('GET','/healthz');r=h.getresponse();return r.status==200 and r.read()==b'ok'
 finally:h.close()
class Peer:
 def __init__(self,port,addr,reject=False):
  self.s=socket.create_connection(('127.0.0.1',port),timeout=3);self.s.settimeout(3);self.s.setsockopt(socket.IPPROTO_TCP,socket.TCP_NODELAY,1);self.buf=bytearray();key=base64.b64encode(os.urandom(16)).decode();req=f'GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nX-Forwarded-For: {addr}\r\n\r\n'.encode();self.s.sendall(req)
  while b'\r\n\r\n' not in self.buf:
   x=self.s.recv(4096);assert x;self.buf.extend(x);assert len(self.buf)<16384
  header,rest=self.buf.split(b'\r\n\r\n',1);self.buf=bytearray(rest);assert b' 101 ' in header,header[:100];accept=base64.b64encode(hashlib.sha1((key+'258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest());assert accept in header
  if not reject:
   try:self.send_json({'t':'auth','token':'fixture-only'})
   except OSError:pass
  op,data=self.next();self.ready=op==1 and json.loads(data).get('t')=='ready';self.close_code=struct.unpack('!H',data[:2])[0] if op==8 and len(data)>=2 else None
 def read(self,n):
  while len(self.buf)<n:
   x=self.s.recv(max(4096,n-len(self.buf)));assert x,'unexpected EOF';self.buf.extend(x)
  out=bytes(self.buf[:n]);del self.buf[:n];return out
 def next(self):
  while True:
   b,n=self.read(2);op=b&15;assert b&128;masked=n&128;n&=127;assert not masked
   if n==126:n=struct.unpack('!H',self.read(2))[0]
   elif n==127:n=struct.unpack('!Q',self.read(8))[0]
   assert n<=65536;data=self.read(n)
   if op==9:self.frame(10,data);continue
   if op==10:continue
   return op,data
 def frame(self,op,data):
  mask=os.urandom(4);n=len(data);head=bytes([128|op,128|min(n,126)])+(struct.pack('!H',n) if n>=126 else b'');self.s.sendall(head+mask+bytes(b^mask[i%4] for i,b in enumerate(data)))
 def send_json(self,value):self.frame(1,json.dumps(value,separators=(',',':')).encode())
 def read_pong(self,v):
  op,b=self.next();assert op==1,(op,b[:40]);r=json.loads(b);assert r.get('t')=='pong' and r.get('v')==v,(r.get('t'),r.get('v'),v)
 def close(self):
  try:self.frame(8,struct.pack('!H',1000));self.s.close()
  except OSError:self.s.close()
def idle(proc,seconds):
 a=snapshot(proc);samples=[a];end=time.perf_counter()+seconds
 while time.perf_counter()<end:time.sleep(.2);samples.append(snapshot(proc))
 return measure(a,samples[-1],0,samples)
def pct(values,p):return sorted(values)[math.ceil(len(values)*p)-1]
def perf(label,round_ix):
 d=run/f'{round_ix}-{label}';d.mkdir();static=d/'static';static.mkdir();(static/'index.html').write_text('fixture');
 with socket.socket() as ss:ss.bind(('127.0.0.1',0));port=ss.getsockname()[1]
 env={key:v for key,v in os.environ.items() if not key.upper().startswith(('GITHUB_','MAPAY_','LIVEKIT_','VOLC_RTC_','AUTH_','ACCOUNT_','MYTS_','MYTEAMSPEAK_','MATRIX_','LIVE_PROVIDER','WEB_','ALLOWED_','ACCESS_TOKEN','CHAT_HISTORY_DIR','BANNER_CACHE_DIR','HOST','PORT','LOG_LEVEL','JAVA_TOOL_OPTIONS','JDK_JAVA_OPTIONS','_JAVA_OPTIONS','NODE_USE_ENV_PROXY','HTTP_PROXY','HTTPS_PROXY','ALL_PROXY','TOKIO_WORKER_THREADS'))}
 env.update(HOST='127.0.0.1',PORT=str(port),LOG_LEVEL='WARN',WEB_DIST=str(static),ACCESS_TOKEN='fixture-only',ALLOWED_ORIGINS='',ALLOWED_INTERNAL_HOSTS='127.0.0.1',AUTH_DB_PATH=str(d/'fixture.db'),CHAT_HISTORY_DIR=str(d/'history'),BANNER_CACHE_DIR=str(d/'banner'),NO_PROXY='127.0.0.1,localhost',TOKIO_WORKER_THREADS=str(len(chosen)))
 java=shutil.which('java');assert java;cmd=[java,'-Xms16m','-Xmx256m',f'-XX:ActiveProcessorCount={len(chosen)}','-cp',str(OLD/'gateway'/'build'/'install'/'webgateway'/'lib'/'*'),'web.GatewayKt'] if label=='kotlin' else [str(RUST/'target'/'release'/'gateway.exe')]
 peers=[];job=None
 with (d/'runtime.log').open('wb') as log:
  start=time.perf_counter();proc=subprocess.Popen(cmd,cwd=d,env=env,stdout=log,stderr=subprocess.STDOUT,creationflags=flags)
  try:
   job,err=configure(proc)
   for _ in range(240):
    assert proc.poll() is None,'fixture prematurely exited'
    try:
     if health(port):break
    except OSError:time.sleep(.015)
   else:raise AssertionError('not healthy')
   cold=(time.perf_counter()-start)*1000;res={'round':round_ix,'impl':label,'cold_start_ms':round(cold,2),'affinity_logical_cores':chosen,'job_memory_limit_mib':1024 if job else None,'job_error':err,'idle':idle(proc,1 if smoke else 2),'levels':{}}
   cap=[Peer(port,'192.0.2.200',reject=(i==4)) for i in range(5)];peers+=cap;assert all(p.ready for p in cap[:4]) and cap[-1].close_code==1013;[p.close() for p in cap];peers=[];time.sleep(.1)
   ncycles=5 if smoke else 25;levels=[4,10] if smoke else [10,30,60,90,96]
   for count in levels:
    while len(peers)<count:
     p=Peer(port,f'198.51.100.{len(peers)+1}');peers.append(p);assert p.ready
    assert health(port);start_snap=snapshot(proc);samples=[start_snap];lat=[];pongs=0
    for i in range(ncycles):
     cycle=time.perf_counter();seq=[f'{count}-{i}-{j}' for j in range(count)];times=[]
     for p,v in zip(peers,seq):times.append(time.perf_counter());p.send_json({'t':'ping','v':v})
     for p,v,ts in zip(peers,seq,times):p.read_pong(v);lat.append((time.perf_counter()-ts)*1000);pongs+=1
     if i%5==0:samples.append(snapshot(proc))
     time.sleep(max(0,.16-(time.perf_counter()-cycle)))
    end=snapshot(proc);samples.append(end);m=measure(start_snap,end,pongs,samples);m.update(ping_p95_ms=round(pct(lat,.95),4),ping_p99_ms=round(pct(lat,.99),4),expected_pongs=count*ncycles,failures=0);res['levels'][str(count)]=m;assert pongs==count*ncycles;print(label,round_ix,count,'pongs',pongs,'rss',m['rss_mib_median'],'cpu%',m['cpu_core_percent'],flush=True)
   if not smoke:
    over=Peer(port,'198.51.100.250',reject=True);assert over.close_code==1013;over.close();res['overflow_1013']=True
   [p.close() for p in peers];peers=[];time.sleep(.5);res['after_close']=idle(proc,1 if smoke else 2);assert health(port)
   # Reacquire all slots after closure, proving lease recovery under reuse.
   for i in range(levels[-1]):
    p=Peer(port,f'198.51.100.{i+1}');peers.append(p);assert p.ready
   res['reacquired']=len(peers);[p.close() for p in peers];peers=[];res['health_after_reconnect']=health(port);assert res['health_after_reconnect'];(d/'result.json').write_text(json.dumps(res,indent=2),encoding='utf-8');return res
  finally:
   for p in peers:p.close()
   if proc.poll() is None:
    proc.terminate()
    try:proc.wait(timeout=5)
    except subprocess.TimeoutExpired:proc.kill();proc.wait(timeout=5)
   if job:k.CloseHandle(job)
rows=[]
for j in range(1,2 if smoke else 4):
 for label in (('kotlin','rust') if j%2 else ('rust','kotlin')):rows.append(perf(label,j))
assert len({x['job_memory_limit_mib'] for x in rows})==1,'unequal limits';(run/'rounds.json').write_text(json.dumps(rows,indent=2),encoding='utf-8')
summary={}
for label in ('kotlin','rust'):
 group=[r for r in rows if r['impl']==label];median=lambda v:round(st.median(v),4); summary[label]={'cold_start_ms':median([r['cold_start_ms'] for r in group]),'idle_rss_mib':median([r['idle']['rss_mib_median'] for r in group]),'after_close_rss_mib':median([r['after_close']['rss_mib_median'] for r in group]),'levels':{n:{key:median([r['levels'][n][key] for r in group]) for key in ('rss_mib_median','cpu_core_percent','cpu_ms_per_1000_pongs','ping_p95_ms','ping_p99_ms')} for n in group[0]['levels']},'pongs_total':sum(m['pongs'] for r in group for m in r['levels'].values())}
report={'scope':'Windows local HTTP health + authenticated WS business pings, no TS media or external providers; short sample not soak','rounds_each':1 if smoke else 3,'affinity_logical_cores':chosen,'common_job_memory_limit_mib':rows[0]['job_memory_limit_mib'],'java_heap':'-Xms16m -Xmx256m','summary':summary};(run/'summary.json').write_text(json.dumps(report,indent=2),encoding='utf-8');print('EVIDENCE',run);print(json.dumps(report,indent=2))
