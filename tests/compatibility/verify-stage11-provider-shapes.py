"""Field-level contract derived from pinned Kotlin emitter, not a live Kotlin provider call.
Rust account_stage9 separately exercises real WS frames to a local synthetic provider.
"""
from pathlib import Path
from kotlin_baseline import baseline_dir
import re,subprocess
old=baseline_dir()
rev='09e2024e83900512cef22ca5e81367865803335c'
def source(file):
    return subprocess.check_output(['git','-C',str(old),'show',rev+':gateway/src/main/kotlin/web/'+file],encoding='utf-8')
def keys(text):return set(re.findall(r'"(\w+)"\s+to\s+',text))
session=source('WebSession.kt')
remember=re.search(r'sink\.text\(Json\.write\(linkedMapOf\(("[^"\n]+" to "remember"[^)\n]+)\)',session)
assert remember and keys(remember.group(1))=={'t','resume'}
assert re.search(r'val bytes = ByteArray\(24\)\s+random.nextBytes\(bytes\)',source('RememberedAccounts.kt'))
cloud=source('CloudChatSession.kt')
frame=cloud.split('private fun pushMessage(',1)[1].split('private fun pushSend(',1)[0]
assert keys(frame)=={'t','roomId','message'} and '"t" to "cloudMessage"' in frame
msg=cloud.split('private fun messageJson(',1)[1].split('\n    )',1)[0]
assert keys(msg)=={'id','sender','body','time','encrypted'} and '"time" to m.timestamp' in msg
print('PINNED SOURCE ONLY: remember shape plus 24-byte synthetic id length; cloudMessage envelope/message keys. Compare separate local Rust positive account test; not paired network or external login.')
