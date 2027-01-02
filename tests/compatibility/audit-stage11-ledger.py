"""Match all 97 original JUnit testcase names and every named Rust assertion to real passing output.
Usage: python tests/compatibility/audit-stage11-ledger.py path/to/workspace.log [path/to/junit-dir]
"""
import json,re,sys,xml.etree.ElementTree as ET
from pathlib import Path
from kotlin_baseline import baseline_dir
root=Path(__file__).resolve().parents[2]
log=Path(sys.argv[1]).resolve()
junit=Path(sys.argv[2]) if len(sys.argv)>2 else baseline_dir()/'gateway/build/test-results/test'
ledger=json.loads((root/'tests/compatibility/test-ledger.json').read_text(encoding='utf-8'))['tests']
actual={}
for f in junit.glob('TEST-*.xml'):
    suite=ET.parse(f).getroot()
    for t in suite.findall('testcase'):
        key=(t.attrib['classname'],t.attrib['name'])
        assert key not in actual, f'duplicate JUnit testcase: {key}'
        actual[key]=not any(t.find(k) is not None for k in ('failure','error','skipped'))
data=log.read_text(encoding='utf-8',errors='replace')
assert 'test result: FAILED' not in data and not re.search(r': \S+\. \d+ passed; [1-9]\d* failed;',data),'failing Rust suite'
from collections import Counter
passed=Counter(m.rsplit('::',1)[-1] for m in re.findall(r'^test (.+?) \.\.\. ok$',data,re.M))
ids=set();results=[]
for row in ledger:
    key=(row['kotlin_class'],row['kotlin_method'])
    assert key not in ids; ids.add(key)
    names=re.split(r'\s*(?:;|\+)\s*',row['rust_planned_test'])
    missing=[n for n in names if passed[n]!=1]  # absent or ambiguous: neither qualifies as unique evidence
    results.append(dict(kotlin='.'.join(key),originalPassed=actual.get(key,False),rust=names,missingRustTests=missing))
assert len(ids)==97
missing_original=set(actual)-ids
result=dict(originalCases=len(actual),ledgerCases=len(results),additionalKotlin=sorted('.'.join(k) for k in missing_original),items=results)
out=log.with_name('original-97-mapping.json')
out.write_text(json.dumps(result,ensure_ascii=False,indent=2),encoding='utf-8')
failed=[r for r in results if not r['originalPassed'] or r['missingRustTests']]
print(f'{len(results)-len(failed)}/{len(results)} rows matched passing original Kotlin XML and actual named Rust tests; evidence {out}')
for row in failed: print(row)
if failed or missing_original: sys.exit(1)
