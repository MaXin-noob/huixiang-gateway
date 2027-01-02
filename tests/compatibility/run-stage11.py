"""Stage 11 native, fixed Kotlin and original frontend acceptance; no network install, no production.
Each fixture is bounded, including inherited short file/voice samples. No soak or external account.
Commands are sequential to avoid cross-fixture interference. Rerun named commands after a failure.
"""
from pathlib import Path
import json,os,re,subprocess,sys,time
root=Path(__file__).resolve().parents[2]; runner=Path(__file__).resolve().parent
out=root/'target/stage11-acceptance'/time.strftime('%Y%m%d-%H%M%S')
out.mkdir(parents=True)
env={k:v for k,v in os.environ.items() if not k.upper().startswith(('STAGE','KOTLIN_','MYTS_','MATRIX_','RTC_','GITHUB_CLIENT','MAPAY_','LIVEKIT_','VOLC_','AUTH_','ACCOUNT_','LIVE_PROVIDER','WEB_','ALLOWED_','ACCESS_TOKEN','CHAT_HISTORY','BANNER_CACHE','HUIXIANG_','HTTP_PROXY','HTTPS_PROXY','ALL_PROXY','NODE_USE_ENV_PROXY'))}
if 'HUIXIANG_KOTLIN_BASELINE_DIR' in os.environ:
    env['HUIXIANG_KOTLIN_BASELINE_DIR']=os.environ['HUIXIANG_KOTLIN_BASELINE_DIR']
env.update(PYTHONUTF8='1',CARGO_NET_OFFLINE='true',NO_PROXY='127.0.0.1,localhost')
flag=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0
c=['--offline','--locked','-j','2']
def py(file,*args):return [sys.executable,'-X','utf8',str(runner/file),*args]
plans=[
 ('fmt',['cargo','fmt','--all','--','--check']),
 ('check',['cargo','check','--workspace','--all-targets',*c]),
 ('clippy',['cargo','clippy','--workspace','--all-targets',*c,'--','-D','warnings']),
 ('workspace',['cargo','test','--workspace',*c]),
 ('ledger',py('audit-stage11-ledger.py',str(out/'workspace.log'))),
 ('release',['cargo','build','--release','--workspace',*c]),
 ('fixtures',['node',str(runner/'compare.mjs'),'--fixtures']),('provider-shapes',py('verify-stage11-provider-shapes.py')),
 ('http',py('run-local.py')),('stream',py('run-local.py','--paired-rtc')),('storage',py('run-storage-parity.py')),
 ('session',py('run-session-parity.py','--frontend')),('actions',py('run-session-parity.py','--actions','--frontend')),
 ('chat',py('run-session-parity.py','--chat','--frontend')),('files',py('run-session-parity.py','--files','--frontend')),
 ('account-kotlin',py('run-account-parity.py','kotlin')),('account-rust',py('run-account-parity.py','rust')),
 ('rtc-kotlin',py('run-rtc-parity.py','kotlin')),('rtc-rust',py('run-rtc-parity.py','rust')),
 ('frontend-rtc',py('run-rtc-frontend.py')),
 ('voice1',py('run-voice-parity.py')),('voice2',py('run-voice-parity.py')),('voice3',py('run-voice-parity.py')),
]
if os.name=='nt':plans.append(('windows',py('run-stage11-windows.py')))
if len(sys.argv)>1:
    names=set(sys.argv[1:]);assert names.issubset({n for n,_ in plans});plans=[x for x in plans if x[0] in names]
result={}
print('STAGE11 EVIDENCE',out,flush=True)
for name,cmd in plans:
    started=time.monotonic();log=out/(name+'.log')
    print('START',name,flush=True)
    with log.open('wb') as dst:
        run=subprocess.run(cmd,cwd=root,env=env,stdout=dst,stderr=subprocess.STDOUT,creationflags=flag)
    raw=log.read_text(encoding='utf-8',errors='replace')
    item={'status':'PASS' if not run.returncode else 'FAIL','elapsedSeconds':round(time.monotonic()-started,3),'exitCode':run.returncode}
    if name=='workspace':
        counts=re.findall(r'test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored;',raw)
        item.update({key:sum(int(x[i]) for x in counts) for i,key in enumerate(('passed','failed','ignored'))})
    result[name]=item
    (out/'result.json').write_text(json.dumps(result,indent=2),encoding='utf-8')
    print('END',name,item,flush=True)
    if run.returncode: print(raw[-2000:],flush=True)
sys.exit(int(any(x['exitCode'] for x in result.values())))
