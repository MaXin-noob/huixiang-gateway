// The checked-in baseline is evidence, not a claim that Rust already serves these routes.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';

const read = async (relative) => JSON.parse(await readFile(fileURLToPath(new URL(relative, import.meta.url)), 'utf8'));
const [contract, ledger, http, voice, session] = await Promise.all([
  read('./contracts.json'), read('./test-ledger.json'), read('../fixtures/http/disabled-providers.json'),
  read('../fixtures/websocket/voice.json'), read('../fixtures/websocket/session.json'),
]);
assert.equal(contract.kotlin_baseline, ledger.baseline);
assert.equal(contract.http.length, 30);
assert.equal(new Set(contract.http.map(x => x.method + ' ' + x.path)).size, 30);
assert.equal(ledger.tests.length, 97);
assert.equal(new Set(ledger.tests.map(x => x.kotlin_class + '.' + x.kotlin_method)).size, 97);
assert(ledger.tests.every(x => x.source && x.behavior && x.rust_planned_path && x.rust_planned_test));
assert.equal(new Set(contract.websocket.incoming).size, 18);
assert.equal(new Set(contract.websocket.outgoing).size, 23);
const mapped=await read('./stage11-ws-evidence.json');
assert.equal(mapped.baseline,ledger.baseline);
for(const dir of ['incoming','outgoing']){
  assert.deepEqual(mapped[dir].map(x=>x.type),contract.websocket[dir]);
  assert(mapped[dir].every(x=>mapped.suites[x.suite] && x.scope));
}
assert.deepEqual(http.cases, contract.http);
assert.deepEqual(voice, contract.websocket.binary);
assert.deepEqual(session.limits, contract.websocket.limits);
assert.deepEqual(session.samples, contract.websocket.samples);
for (const sample of voice.up) {
  assert.deepEqual(sample.bytes, [1, sample.codec, ...sample.payload]);
  assert([4, 5].includes(sample.codec));
}
for (const sample of voice.down) {
  assert.deepEqual(sample.bytes, [2, sample.codec, sample.client_id >> 8, sample.client_id & 255, ...sample.payload]);
}
console.log('Baseline verified: 30 HTTP routes, 18 uplink / 23 downlink messages, 97 Kotlin test records; wire fixtures consistent.');
const args = process.argv.slice(2);
if (args[0] === '--runtime' || args[0] === '--signed-out') {
  const parsePort = (value) => {
    assert(/^[0-9]+$/.test(value ?? ''), 'provide loopback test port');
    const n = Number(value);
    assert(n > 0 && n <= 65535);
    return n;
  };
  const kotlinPort = parsePort(args[1]);
  const rustPort = parsePort(args[2]);
  assert.notEqual(kotlinPort, rustPort);
  const { compareRoutes } = await import('./stage11-http.mjs');
  if(args[0] === "--runtime") await compareRoutes(contract,kotlinPort,rustPort);
  const {compareSignedOut}=await import("./stage11-ws.mjs"); await compareSignedOut(kotlinPort,rustPort);
  // Both processes must use isolated fixture directories; the only allowed host is loopback.
  const cases = [
    ['/healthz', 200, 'ok'], ['/auth', 200, '{"required":true}'],
    ['/', 200, 'fixture index'], ['/client/route', 200, 'fixture index'],
    ['/assets/hash.js', 200, 'fixture script'], ['/missing.js', 404, 'Not found'], ['/server-banner/bad', 404, 'no banner'],
  ];
  async function read(port, path) {
    const res = await fetch('http://127.0.0.1:' + port + path, { redirect: 'manual', signal: AbortSignal.timeout(4000) });
    return { status: res.status, body: await res.text(), cache: res.headers.get('cache-control'), mime: res.headers.get('content-type') };
  }
  function normalizedMime(value) {
    // Header attribute whitespace/case and the two standardized JavaScript MIME spellings
    // are semantically equivalent. Raw values remain in the report for audit.
    return value?.toLowerCase().replaceAll(" ", "").replace("application/javascript", "text/javascript") ?? null;
  }
  for (const [path, status, body] of cases) {
    const [k, r] = await Promise.all([read(kotlinPort, path), read(rustPort, path)]);
    assert.equal(k.status, status, 'Kotlin ' + path);
    assert.equal(r.status, status, 'Rust ' + path);
    assert.equal(k.body, body, 'Kotlin body ' + path);
    assert.equal(r.body, body, 'Rust body ' + path);
    assert.equal(k.cache, r.cache, 'cache ' + path);
    assert.equal(normalizedMime(k.mime),normalizedMime(r.mime),'MIME ' + path);
    console.log(JSON.stringify({path,kotlin:k,rust:r,mimeEquivalent:normalizedMime(k.mime)===normalizedMime(r.mime)}));
  }
  async function cachedBanner(port) {
    const url='http://127.0.0.1:'+port+'/server-banner/'+'a'.repeat(32);
    const res=await fetch(url,{signal:AbortSignal.timeout(4000)});
    const bytes=Array.from(new Uint8Array(await res.arrayBuffer()));
    const etag=res.headers.get('etag');
    const cached=await fetch(url,{headers:{'If-None-Match':etag},signal:AbortSignal.timeout(4000)});
    return {status:res.status,bytes,mime:res.headers.get('content-type'),etag,cache:res.headers.get('cache-control'),conditional:cached.status};
  }
  const [kb,rb]=await Promise.all([cachedBanner(kotlinPort),cachedBanner(rustPort)]);
  assert.deepEqual(kb,rb);
  assert.equal(rb.status,200);assert.deepEqual(rb.bytes,[137,80,78,71,13,10,26,10]);assert.equal(rb.conditional,304);
  console.log(JSON.stringify({banner:rb}));
  async function websocket(port, good) {
    return new Promise((resolve,reject)=>{
      const ws=new WebSocket('ws://127.0.0.1:' + port + '/ws');
      const observed=[];
      const timer=setTimeout(()=>{ws.close();reject(Error('local WS timeout'));},6000);
      ws.onopen=()=>ws.send(JSON.stringify({t:'auth',token:good?'stage2-fixture-token':'wrong'}));
      ws.onmessage=event=>{
        try {
          const data=JSON.parse(event.data); observed.push(data);
          if(data.t==='ready') { ws.send('bad json');ws.send(JSON.stringify({t:'unknown'}));ws.send(JSON.stringify({t:'ping',v:'probe'})); }
          if(data.t==='pong') ws.close(1000,'done');
        }catch(e){clearTimeout(timer);ws.close();reject(e);}
      };
      ws.onclose=event=>{clearTimeout(timer);resolve({observed,code:event.code});};
      ws.onerror=()=>{clearTimeout(timer);reject(Error('local WS transport failed'));};
    });
  }
  for (const good of [true,false]) {
    const [k,r]=await Promise.all([websocket(kotlinPort,good),websocket(rustPort,good)]);
    assert.deepEqual(k.observed,r.observed);
    assert.equal(k.code,r.code);
    assert.equal(r.code, good ? 1000 : 1008);
    if(good) assert.deepEqual(r.observed,[{t:'ready'},{t:'pong',v:'probe',recovery:true}]);
    console.log(JSON.stringify({websocket:good?'valid-auth':'invalid-auth',kotlin:k,rust:r}));
  }
} else if (args.join(' ') !== '--fixtures') {
  console.error('Use --fixtures, or --runtime <Kotlin isolated port> <Rust isolated port>. Runtime compares only stage 2 fixtures.');
  process.exitCode=1;
}
