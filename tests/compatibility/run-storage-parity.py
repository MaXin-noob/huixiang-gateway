# Cross-version storage parity, never opens any real database or user history.
from pathlib import Path
from kotlin_baseline import baseline_dir
import os, subprocess, time, json, shutil
r=Path(__file__).resolve().parents[2];old=baseline_dir()
sha=subprocess.check_output(['git','-C',str(old),'rev-parse','HEAD'],text=True).strip()
assert sha=='09e2024e83900512cef22ca5e81367865803335c'
base=r/'target'/'stage7-storage-parity';base.mkdir(parents=True,exist_ok=True);run=base/time.strftime('%Y%m%d-%H%M%S');run.mkdir()
env={k:v for k,v in os.environ.items() if not k.upper().startswith(('GITHUB_','MAPAY_','LIVEKIT_','VOLC_RTC_','AUTH_','CHAT_HISTORY_DIR','BANNER_CACHE_DIR','JAVA_TOOL_OPTIONS','JDK_JAVA_OPTIONS','_JAVA_OPTIONS'))}
env['STAGE7_STORE_FIXTURE']=str(run)
flags=subprocess.CREATE_NO_WINDOW if os.name=='nt' else 0
java=shutil.which('java');javac=shutil.which('javac');assert java and javac
jars=str(old/'gateway'/'build'/'install'/'webgateway'/'lib'/'*')
def command(args,log,marker=None,timeout=90):
 p=subprocess.run(args,cwd=r,env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,encoding='utf-8',errors='replace',creationflags=flags,timeout=timeout)
 (run/log).write_text(p.stdout,encoding='utf-8');print(p.stdout,flush=True)
 assert p.returncode==0 and (marker is None or marker in p.stdout),log
print('evidence',run,flush=True)
command([javac,'-encoding','UTF-8','-cp',jars,'-d',str(run),str(r/'tests'/'fixtures'/'tsproto'/'KotlinStorageFixture.java')],'javac.log')
cp=os.pathsep.join((str(run),jars))
command([java,'-cp',cp,'KotlinStorageFixture','create',str(run)],'kotlin-create.log','KOTLIN_CREATE=PASS')
command(['cargo','test','-p','gateway','--test','storage_compat','--offline','--locked','-j','2','--','--exact','optional_kotlin_storage_roundtrip','--nocapture'],'rust.log','RUST_READ_KOTLIN_WRITE_RUST=PASS',180)
command([java,'-cp',cp,'KotlinStorageFixture','verify',str(run)],'kotlin-verify.log','KOTLIN_READ_RUST=PASS')
(run/'result.json').write_text(json.dumps({'status':'PASS','kotlin_baseline':sha,'formats':['SQLite 3 tables + opaque BLOB','JSONL channel history','HXB1 banner disk cache'],'direction':'Kotlin create -> Rust read/update -> Kotlin read'},indent=2),encoding='utf-8')
