// Local, provider-disabled contract. Nothing follows a redirect. No production input or identifiers.
import assert from 'node:assert/strict';
function mime(value) {return value?.toLowerCase().replaceAll(' ', '').replace('application/javascript','text/javascript')??null;}
function normalizedBody(body, type) {
  if (type?.startsWith('application/json')) return JSON.parse(body);
  return body;
}
async function observe(port, r, extra={}) {
  const res=await fetch('http://127.0.0.1:'+port+r.sample_request,{method:r.method,headers:extra,redirect:'manual',signal:AbortSignal.timeout(3500)});
  const type=mime(res.headers.get('content-type')),raw=await res.text();
  let location=res.headers.get('location');
  if(location) location=location.replace('http://127.0.0.1:'+port+'/', 'http://fixture.local/');
  // Cookie equality is insensitive to attribute ordering/case, but not name/value.
  const cookie=res.headers.getSetCookie().map(s=>{const [nv,...attrs]=s.split(';').map(x=>x.trim());return [nv,...attrs.map(x=>x.toLowerCase()).sort()]});
  return {status:res.status,body:normalizedBody(raw,type),mime:type,cache:res.headers.get('cache-control'),location,cookie};
}
export async function compareRoutes(contract,kotlinPort,rustPort){
  const failures=[];
  const cases=[...contract.http,...contract.http.filter(r=>r.method!=='GET' && !r.sample_request.startsWith('/files')).map(r=>({...r,expected_status:403,headers:{Origin:'https://untrusted.invalid'}}))];
  for (const r of cases){
    const [k,v]=await Promise.all([observe(kotlinPort,r,r.headers),observe(rustPort,r,r.headers)]);
    const label=r.method+' '+r.sample_request;
    try {
      assert.equal(k.status,r.expected_status);
      assert.equal(v.status,r.expected_status);
      assert.deepEqual(v,k);
      if(r.expected_status===204 && r.method==='DELETE' && r.sample_request==='/account/resume') for(const required of ['httponly','samesite=lax','max-age=0']) assert(k.cookie[0].includes(required));
      if(r.sample_request==='/auth/mapay/status') assert(Object.hasOwn(k.body,'bindings'));
      if(r.sample_request==='/auth/github/status') assert.equal(k.body.bound,false);
      console.log('ROUTE PASS',label,k.status);
    }catch(e){failures.push(label);console.error('ROUTE DIFFERENCE',label,JSON.stringify({kotlin:k,rust:v}));}
  }
  // A deliberate compatibility difference: neither unauthenticated request succeeds.
  // No token, path, file body, or real service is provided to either process.
  for (const r of contract.http.filter(x=>x.sample_request.startsWith('/files'))) {
    const extra={Origin:'https://untrusted.invalid'};
    const [k,v]=await Promise.all([observe(kotlinPort,r,extra),observe(rustPort,r,extra)]);
    assert.equal(k.status,401); assert.equal(v.status,403);
    assert.equal(k.body,'会话已结束，刷新页面再连一次'); assert.equal(v.body,'origin not allowed');
    console.log('FILE DENIAL CLASSIFIED',r.method,r.sample_request,'Kotlin 401 / Rust 403; both denied');
  }
  assert.deepEqual(failures,[],'unclassified HTTP route differences');
}
